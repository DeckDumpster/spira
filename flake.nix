{
  # spira-env — the third-party tools the harness runs, pinned through one nixpkgs revision.
  #
  # Design: brain wiki/projects/spira/designs/locked-system-deps-v3-2026-10-12.md (approved by
  # Ryan 2026-10-12). nixpkgs packages tagged upstream releases with content hashes, so every
  # tool here is an official release (law-third-party-tools-are-official-releases); flake.lock
  # holds the revision (the channel above moves only when `nix flake update` runs), so the host, the round VM, the CI template and the spill AMI resolve the
  # same versions. Upgrades are the weekly `nix flake update` job: a reviewed change to flake.lock (or a named override below).
  #
  # The host keeps only what nix cannot supply: claude (its vendor installs and updates it),
  # systemd's own tools (they must match the running systemd), the rustup toolchain
  # rust-toolchain.toml pins, nix itself (it builds this env), podman and bwrap (only binaries an
  # AppArmor profile names may create user namespaces, and a /nix/store copy has no profile), and
  # /bin/bash and /usr/bin/env (reached by absolute path), and a static busybox (round-vm's
  # rootless-Docker probe and tests make throwaway container images of the host's own).
  description = "spira-env: pinned third-party tools for the Spira harness";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs = { self, nixpkgs }:
    let
      packagesFor = system: let
      pkgs = import nixpkgs { inherit system; };
      # readelf alone: the rest of binutils would shadow the host's ld and as on PATH.
      readelf = pkgs.runCommand "readelf" { } ''
        mkdir -p $out/bin
        ln -s ${pkgs.binutils-unwrapped}/bin/readelf $out/bin/readelf
      '';
      # For `make release-bins`: zig's linker takes --strip-debug to mean strip everything.
      strip = pkgs.runCommand "strip" { } ''
        mkdir -p $out/bin
        ln -s ${pkgs.binutils-unwrapped}/bin/strip $out/bin/strip
      '';
      terraformVersion = "1.16.6";
      terraformRelease = {
        x86_64-linux = { platform = "linux_amd64"; hash = "sha256-OANLONAwljmaehJkoUVhqAKbK0lv0fFpRSZW5Tlo8bc="; };
        aarch64-linux = { platform = "linux_arm64"; hash = "sha256-p1C1oRA48WWEayZYxAyIzXBwqmemG6tDGhS6J5KOqeo="; };
        aarch64-darwin = { platform = "darwin_arm64"; hash = "sha256:85e1bc78ab45bdc5f82a7bac3929e37d072834a584d22583a2498dc67bb624cd"; };
      }.${system};
      # nixpkgs' terraform is source-built under the BSL; this is HashiCorp's own release zip,
      # pinned by version and checksum (hashes from terraform_<version>_SHA256SUMS).
      terraform = pkgs.stdenv.mkDerivation {
        pname = "terraform";
        version = terraformVersion;
        src = pkgs.fetchurl {
          url = "https://releases.hashicorp.com/terraform/${terraformVersion}/terraform_${terraformVersion}_${terraformRelease.platform}.zip";
          hash = terraformRelease.hash;
        };
        nativeBuildInputs = [ pkgs.unzip ];
        sourceRoot = ".";
        dontConfigure = true;
        dontBuild = true;
        dontFixup = true;
        installPhase = "install -Dm755 terraform $out/bin/terraform";
      };
      linuxOnly = with pkgs; [
        hostname-debian   # hostname
        inotify-tools
        psmisc              # fuser, naming who holds a git index lock
        mold                # the linker for workspace builds (sp-mgmjhy)
        elfutils            # eu-stack, the userspace backtrace spira-config's stall-capture wrapper takes of a test killed at its slow timeout
      ];
      # macOS ships BSD tools and bash 3.2 where the harness's scripts are written for these.
      macOnly = with pkgs; [
        bash
        findutils
        gawk
        gnugrep
        gnused
        lima            # the Linux VM landing rounds run in (round-lima)
      ];
      envPaths = with pkgs; [
            git           # every repository operation
            python3       # the harness's scripts parse JSON with it
            tmux          # the cockpit panes
            util-linux    # flock, ionice
            gnutar        # tar
            gzip          # gunzip
            coreutils     # timeout, nice, stty
            dolt          # 2.4.2 — the SQL server under the bead store
            duckdb        # the query layer over run/tsd
            gh
            docker-client # the client testenv runs tiers through when SPIRA_CONTAINER_BACKEND is docker; the daemon is the host's
            mosquitto     # 2.1.2 — the harness's MQTT broker (systemd/spira-broker.service)
            jq
            uv                # builder sessions on Python repositories run their documented tests with it
            zstd
            sccache
            cargo-nextest     # the gate's unit tier runs one process per test (round-vm/ami-setup.sh pins the round image's)
            awscli2
            nodejs
            openssl
            rust-code-analysis  # 0.0.25 — rust-code-analysis-cli, the habit hooks' per-function complexity
            shellcheck          # the habit hooks' shell lint
            dash                # the strict POSIX sh the tests run the cockpit's laptop half under
            actionlint          # the gate's workflow-syntax fence: GitHub's rules for workflow files (rhysd/actionlint)
            cmake            # aws-lc-sys (rustls's aws-lc-rs provider) builds with it
            llvmPackages.clang-unwrapped  # proc-starts/bpf/regen.sh: `clang -target bpf`; the wrapped clang's hardening flags break that target
      ] ++ [ terraform readelf ]
        ++ (if pkgs.stdenv.hostPlatform.isDarwin then macOnly else linuxOnly);
      in {
        spira-env = pkgs.buildEnv {
          name = "spira-env";
          paths = envPaths;
        };
        # Where spira.tailscale is true: spira-install links this one in place of spira-env.
        spira-env-tailscale = pkgs.buildEnv {
          name = "spira-env-tailscale";
          paths = envPaths ++ (with pkgs; [
            tailscale
          ]);
        };
        # What `make release-bins` adds to cargo to link against an older glibc. zig 0.15: 0.16
        # writes C objects (bundled SQLite) that do not link.
        release-build-env = pkgs.buildEnv {
          name = "release-build-env";
          paths = [ pkgs.zig_0_15 pkgs.cargo-zigbuild strip ];
        };
        # Test fixtures only: install builds spira-env, which carries no bd.
        spira-dev-env = pkgs.buildEnv {
          name = "spira-dev-env";
          paths = [ pkgs.beads ];   # 1.3.1 — bd, from gastownhall/beads (the official upstream)
        };
        default = self.packages.${system}.spira-env;
      };
    in {
      packages = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" "aarch64-darwin" ] packagesFor;
    };
}
