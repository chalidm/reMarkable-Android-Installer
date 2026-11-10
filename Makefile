.PHONY: build test verify clean

build:
	cargo build --locked --workspace --release

test:
	cargo test --locked --workspace

verify:
	./scripts/verify.sh

clean:
	cargo clean
	cargo clean --manifest-path src-tauri/Cargo.toml
