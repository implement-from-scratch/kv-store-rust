# Build for the Rust port. The targets match the C repositories where they
# make sense; cargo does the work.

.PHONY: all build test integration-test check docs-check fmt fmt-check lint run clean docker-check help

all: build

build:
	cargo build --release
	cp target/release/kv_server ./kv_server

test:
	cargo test

# The integration tests of kv-store-c, run unchanged against this
# server: the same requests must get the same answers.
integration-test: build
	./tests/integration.sh ./kv_server

check: fmt-check lint docs-check test integration-test

fmt:
	cargo fmt

fmt-check:
	cargo fmt --check

lint:
	cargo clippy --all-targets -- -D warnings

# Code quoted in docs/ must match the source (see the script for the rules).
docs-check:
	python3 scripts/check_doc_snippets.py

run:
	cargo run --release

clean:
	cargo clean
	$(RM) kv_server

DOCKER_IMAGE := ifs-kv-store-rust-dev
docker-check:
	docker build -t $(DOCKER_IMAGE) .
	docker run --rm -u "$$(id -u):$$(id -g)" -e CARGO_HOME=/tmp/cargo -v "$(CURDIR)":/work \
		$(DOCKER_IMAGE) make check

help:
	@echo "build             Build ./kv_server (release)"
	@echo "run               Run the server on port 8080"
	@echo "test              Unit tests (cargo test)"
	@echo "integration-test  kv-store-c's integration tests against ./kv_server"
	@echo "check             fmt-check + clippy + docs-check + test"
	@echo "docs-check        Code quoted in docs/ matches the source"
	@echo "docker-check      check inside the Dockerfile's environment"
