#!/usr/bin/env bash
# Gets this computer ready to build Arke for browsers: bash web/prepare.sh <an empty folder>
# Installs the toolchain of web/toolchain with the standard library of web/std, puts the changed
# crates into the folder, and writes cargo.toml there, which `cargo --config` takes. Nothing in the
# repository changes, so the other builds stay as they are.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
out=${1:?where do the crates go?}
mkdir -p "$out"
out=$(cd "$out" && pwd)
cd "$root"

RUSTUP_TOOLCHAIN=$(cat web/toolchain)
export RUSTUP_TOOLCHAIN
rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal --component rust-src --target wasm32-unknown-unknown
cp -r web/std/. "$(rustc --print sysroot)/lib/rustlib/src/rust/library/std/src/"

# The crates as Cargo.lock has them, so a new version of one needs no change here if its patch fits.
cargo fetch --locked --target wasm32-unknown-unknown
version_of() {
  awk -v name="$1" -F '"' '$1 == "name = " { found = $2 == name } found && $1 == "version = " { print $2; exit }' Cargo.lock
}

echo '[patch.crates-io]' > "$out/cargo.toml"
for patch in web/patches/*.patch; do
  name=$(basename "$patch" .patch)
  # Those that Arke changes for all systems have both changes.
  from=third_party/$name
  [ -d "$from" ] || from=$(echo "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/"$name-$(version_of "$name")")
  rm -rf "${out:?}/$name"
  cp -r "$from" "$out/$name"
  # Fails if a part of the patch does not fit.
  (cd "$out/$name" && GIT_DIR=/dev/null git apply --whitespace=nowarn "$root/$patch")
  echo "$name = { path = \"$out/$name\" }" >> "$out/cargo.toml"
done
for crate in web/crates/*/; do
  name=$(basename "$crate")
  echo "$name = { path = \"$root/web/crates/$name\" }" >> "$out/cargo.toml"
done
