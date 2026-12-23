# SorobanAnchor Gate Monorepo Makefile

.PHONY: all install dev build build-contracts build-client build-web build-relay test test-contracts test-client test-web test-relay lint clean help optimize-contracts verify-contracts reproducible-contracts-build

all: build

# Install dependencies across all packages and services
install:
	./install.sh

# Start web frontend and Go relay daemon concurrently
dev:
	npm run dev

# Build all components
build: build-contracts build-client build-web build-relay

build-contracts:
	cd contracts && $(MAKE) build

# Build the contract with `stellar contract optimize` to strip debug symbols
optimize-contracts:
	cd contracts && $(MAKE) build-optimized

# Assert the release and optimized WASM artifacts respect Stellar's 64 KB code ceiling
WASM_MAX_BYTES ?= 65536
WASM_OUT_DIR := contracts/target/wasm32-unknown-unknown/release
WASM_BASE := soroban_anchor_escrow

define sha256_file
( command -v sha256sum >/dev/null 2>&1 && sha256sum "$(1)" | cut -d' ' -f1 ) || \
( command -v shasum >/dev/null 2>&1 && shasum -a 256 "$(1)" | cut -d' ' -f1 ) || \
openssl dgst -sha256 "$(1)" | awk '{print $$NF}'
endef

verify-contracts:
	@for file in $(WASM_OUT_DIR)/$(WASM_BASE).wasm $(WASM_OUT_DIR)/$(WASM_BASE).optimized.wasm; do \
		if [ ! -f "$$file" ]; then echo "Missing WASM artifact: $$file"; exit 1; fi; \
		size=$$(wc -c < "$$file" | tr -d ' '); \
		echo "$$(basename "$$file"): $${size} bytes"; \
		if [ "$$size" -gt "$(WASM_MAX_BYTES)" ]; then \
			echo "ERROR: $$file exceeds the $(WASM_MAX_BYTES) byte limit"; exit 1; \
		fi; \
	done
	@cd $(WASM_OUT_DIR) && { \
		echo "$$($(call sha256_file,$(WASM_BASE).wasm))  $(WASM_BASE).wasm"; \
		echo "$$($(call sha256_file,$(WASM_BASE).optimized.wasm))  $(WASM_BASE).optimized.wasm"; \
	} | tee SHA256SUMS.txt

# Rebuild the release WASM from scratch and prove the SHA-256 digest is stable
reproducible-contracts-build:
	@cd contracts && \
	cargo build --target wasm32-unknown-unknown --release >/dev/null && \
	first=$$($(call sha256_file,target/wasm32-unknown-unknown/release/$(WASM_BASE).wasm)) && \
	cargo clean >/dev/null && \
	cargo build --target wasm32-unknown-unknown --release >/dev/null && \
	second=$$($(call sha256_file,target/wasm32-unknown-unknown/release/$(WASM_BASE).wasm)) && \
	echo "First build:  $$first" && \
	echo "Second build: $$second" && \
	if [ "$$first" != "$$second" ]; then echo "ERROR: WASM build is not reproducible"; exit 1; fi && \
	echo "Reproducible build hash verified."

build-client:
	cd packages/contract-client && npm run build

build-web:
	cd apps/web && npm run build

build-relay:
	cd services/relay && go build -o relay cmd/relay/main.go

# Run all test suites
test: test-contracts test-client test-web test-relay

test-contracts:
	cd contracts && cargo test

test-client:
	cd packages/contract-client && npm test

test-web:
	cd apps/web && npm test

test-relay:
	cd services/relay && go test -v -race ./...

# Run formatters and linters
lint:
	cd contracts && cargo fmt --check
	cd packages/contract-client && npm run typecheck
	cd apps/web && npm run lint && npm run typecheck
	cd services/relay && go vet ./...

# Clean build artifacts
clean:
	npm run clean

help:
	@echo "Available commands:"
	@echo "  make install         - Run install.sh and install all dependencies"
	@echo "  make dev             - Start Next.js web interface and Go relay"
	@echo "  make build           - Build contracts WASM, SDK, web, and relay"
	@echo "  make optimize-contracts          - Optimize contract WASM with stellar contract optimize"
	@echo "  make verify-contracts            - Check WASM size limits and write SHA-256 checksums"
	@echo "  make reproducible-contracts-build - Verify the release WASM build hash is reproducible"
	@echo "  make test            - Run all automated test suites"
	@echo "  make test-contracts  - Run Soroban smart contract tests"
	@echo "  make test-web        - Run Next.js web application tests"
	@echo "  make test-relay      - Run Go relay service race tests"
	@echo "  make test-client     - Run TypeScript contract client tests"
	@echo "  make lint            - Run linters across all codebases"
	@echo "  make clean           - Remove build artifacts and node_modules"
