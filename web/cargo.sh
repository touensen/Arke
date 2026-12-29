#!/usr/bin/env bash
# Runs cargo for browsers after web/prepare.sh: bash web/cargo.sh <its folder> check -p arke-app --lib
set -euo pipefail

crates=$(cd "$1" && pwd)
shift
cd "$(dirname "${BASH_SOURCE[0]}")/.."

RUSTUP_TOOLCHAIN=$(cat web/toolchain)
# Threads on the web need shared memory and a standard library that is built along. Warnings are for
# the other systems' builds: here, whatever only they use is unused.
RUSTFLAGS='-A warnings --cfg getrandom_backend="wasm_js"
  -C target-feature=+atomics,+bulk-memory,+mutable-globals
  -C link-arg=--allow-undefined -C link-arg=--shared-memory -C link-arg=--max-memory=2147483648
  -C link-arg=--import-memory -C link-arg=--export=__wasm_init_tls -C link-arg=--export=__tls_size
  -C link-arg=--export=__tls_align -C link-arg=--export=__tls_base'
RUSTFLAGS=${RUSTFLAGS//$'\n'/ }
export RUSTUP_TOOLCHAIN RUSTFLAGS ARKE_UNPORTED=1

command=$1
shift
# Without --locked: the changed crates have no checksum in Cargo.lock. The versions stay as there.
exec cargo "$command" --config "$crates/cargo.toml" -Z build-std=std,panic_abort \
  --target wasm32-unknown-unknown "$@"
