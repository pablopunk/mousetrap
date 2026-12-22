.PHONY: build run build-release release appcast generate-keys

build:
	bash ./scripts/build-app.sh

run:
	bash ./scripts/run-app.sh

build-release:
	CONFIGURATION=release INSTALL_APP=0 bash ./scripts/build-release.sh

release:
	bash ./scripts/release.sh $(VERSION)

appcast:
	bash ./scripts/generate-appcast.sh

generate-keys:
	bash ./scripts/generate-keys.sh

# Linux (Wayland) build — see packages/linux/README.md
LINUX_MANIFEST := packages/linux/Cargo.toml

.PHONY: build-linux test-linux install-linux

build-linux:
	cargo build --release --manifest-path $(LINUX_MANIFEST)

test-linux:
	cargo test --manifest-path $(LINUX_MANIFEST)

install-linux: build-linux
	bash ./packages/linux/packaging/install.sh
