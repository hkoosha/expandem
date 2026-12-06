set shell := ["bash", "-e", "-u", "-o", "pipefail", "-c"]

export RUST_BACKTRACE := 'full'

[private]
@def:
  just -l

clean:
  cargo clean

fmt:
  rumdl fmt --deny-config-warnings --no-cache *.md
  cargo fmt

test:
  cargo test --offline --frozen

clippy: fmt
  cargo clippy --offline --frozen

build:
  cargo build
alias b := build

build-release: fmt clippy test
  cargo build --release
alias l := build-release

run *args:
  cargo run -- {{ args }}
alias r := run

install: build-release
  cargo install --path .

quick-install:
  cargo build --release
  cargo install --path .
