CARGO ?= cargo
NIX ?= $(or $(shell command -v nix),/nix/var/nix/profiles/default/bin/nix)
RELEASE_TARGET := x86_64-unknown-linux-gnu
# The oldest glibc a release runs on; release/src/smoke/glibc.rs checks the same one.
MIN_GLIBC := 2.35

.PHONY: build release-bins

build:
	@command -v $(CARGO) >/dev/null 2>&1 || { \
	    printf 'make build: cargo not on PATH — install Rust (https://rustup.rs/)\n' >&2; exit 1; }
	$(CARGO) build --release --workspace

# What every release tarball packs. zig carries the older glibc's stubs and headers, so the
# binaries ask nothing newer of a host, whatever glibc built them. zig's linker would drop the
# symbol table `release verify` reads, so cargo strips nothing and strip takes the debug info.
release-bins:
	@env="$$($(NIX) --extra-experimental-features 'nix-command flakes' build --no-link --print-out-paths '.#release-build-env')" && \
	CARGO_PROFILE_RELEASE_STRIP=none CARGO_ZIGBUILD_ZIG_PATH="$$env/bin/zig" PATH="$$env/bin:$$PATH" \
	    $(CARGO) zigbuild --release --workspace --target $(RELEASE_TARGET).$(MIN_GLIBC) && \
	dir="$$($(CARGO) metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')" && \
	find "$$dir/$(RELEASE_TARGET)/release" -maxdepth 1 -type f -executable -exec "$$env/bin/strip" --strip-debug {} +
