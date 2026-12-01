{
  # spira-env — the third-party tools the harness runs, pinned through one nixpkgs revision.
  #
  # Design: brain wiki/projects/spira/designs/locked-system-deps-v3-2026-10-12.md (approved by
  # Ryan 2026-10-12). nixpkgs packages tagged upstream releases with content hashes, so every
  # tool here is an official release (law-third-party-tools-are-official-releases); flake.lock
  # pins the revision, so the host, the round VM, the CI template and the spill AMI resolve the
  # same versions. Upgrades are reviewed changes to flake.lock (or a named override below).
  #
  # The host keeps only what nix cannot supply: claude (its vendor installs and updates it),
  # journalctl and systemd-analyze (they must match the running systemd), the rustup toolchain
  # rust-toolchain.toml pins, nix itself (it builds this env), podman and bwrap (only binaries an
  # AppArmor profile names may create user namespaces, and a /nix/store copy has no profile), and
  # /bin/bash and /usr/bin/env (reached by absolute path). spira/deps.toml says why, row by row.
  description = "spira-env: pinned third-party tools for the Spira harness";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/7fd4004d0511991fff3a0524856a9be09e28c5f0";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      terraformVersion = "1.16.6";
      # nixpkgs' terraform is source-built under the BSL; this is HashiCorp's own release zip,
      # pinned by version and checksum (hashes from terraform_<version>_SHA256SUMS).
      terraform = pkgs.stdenv.mkDerivation {
        pname = "terraform";
        version = terraformVersion;
        src = pkgs.fetchurl {
          url = "https://releases.hashicorp.com/terraform/${terraformVersion}/terraform_${terraformVersion}_linux_amd64.zip";
          hash = "sha256-OANLONAwljmaehJkoUVhqAKbK0lv0fFpRSZW5Tlo8bc=";
        };
        nativeBuildInputs = [ pkgs.unzip ];
        sourceRoot = ".";
        dontConfigure = true;
        dontBuild = true;
        dontFixup = true;
        installPhase = "install -Dm755 terraform $out/bin/terraform";
      };
      # nixpkgs' aerc is a wrapProgram script over a dynamically linked ELF whose interpreter and
      # libraries live in /nix/store, so it cannot run on a machine without that store. The release
      # ships this CGO-off build instead: one static binary, without notmuch.
      aerc-static = pkgs.aerc.overrideAttrs (old: {
        buildInputs = [ ];
        installPhase = ''
          runHook preInstall
          make $makeFlags CGO_ENABLED=0 GOFLAGS="$GOFLAGS" install
          runHook postInstall
        '';
        postFixup = "";
        doCheck = false;
        doInstallCheck = false;
      });
    in {
      packages.${system} = {
        inherit aerc-static;
        spira-env = pkgs.buildEnv {
          name = "spira-env";
          paths = with pkgs; [
            git           # every repository operation
            python3       # the harness's scripts parse JSON with it
            tmux          # the cockpit panes
            util-linux    # flock, ionice
            gnutar        # tar
            gzip          # gunzip
            coreutils     # timeout, nice, stty
            hostname-debian   # hostname
            dolt          # 2.4.2 — the SQL server under the bead store
            duckdb        # the query layer over run/tsd
            gh
            mosquitto     # 2.1.2 — the harness's MQTT broker (systemd/spira-broker.service)
            jq
            zstd
            sccache
            cargo-nextest     # the gate's unit tier runs one process per test (round-vm/ami-setup.sh pins the round image's)
            awscli2
            inotify-tools
            aerc
            hunk
            go
            tailscale
            nodejs
            openssl
            rust-code-analysis  # 0.0.25 — rust-code-analysis-cli, the habit hooks' per-function complexity
            shellcheck          # the habit hooks' shell lint
            mold                # the linker for workspace builds (sp-mgmjhy)
            llvmPackages.clang-unwrapped  # proc-starts/bpf/regen.sh: `clang -target bpf`; the wrapped clang's hardening flags break that target
          ] ++ [ terraform ];
        };
        # Test fixtures only: install builds spira-env, which carries no bd.
        spira-dev-env = pkgs.buildEnv {
          name = "spira-dev-env";
          paths = [ pkgs.beads ];   # 1.3.1 — bd, from gastownhall/beads (the official upstream)
        };
        default = self.packages.${system}.spira-env;
      };
    };
}
