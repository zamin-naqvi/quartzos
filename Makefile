# Convenience wrapper around the scripts. Run inside WSL (Ubuntu).
.PHONY: all build run run-kvm run-gui test-boot screenshot clean fmt clippy

all: build

build:
	./scripts/build.sh

run:
	TIMEOUT=0 ./scripts/run.sh

run-kvm:
	KVM=1 TIMEOUT=0 ./scripts/run.sh

run-gui:
	DISPLAY_ON=1 TIMEOUT=0 ./scripts/run.sh

test-boot:
	./scripts/test-boot.sh

screenshot:
	./scripts/screenshot.sh

fmt:
	cd boot && cargo fmt
	cd kernel && cargo fmt
	cd boot_protocol && cargo fmt

clippy:
	cd kernel && cargo clippy --release
	cd boot && cargo clippy --release

clean:
	cargo clean
	rm -rf build
