CARGO ?= cargo

.PHONY: build

build:
	@command -v $(CARGO) >/dev/null 2>&1 || { \
	    printf 'make build: cargo not on PATH — install Rust (https://rustup.rs/)\n' >&2; exit 1; }
	$(CARGO) build --release --workspace
