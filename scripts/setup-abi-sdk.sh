#!/usr/bin/env bash
set -euo pipefail
archive=$(realpath "${1:?usage: setup-abi-sdk.sh <sdk.tar.gz>}")
cd "$(dirname "$0")/.."
mkdir -p .abi-sdk .cargo
tar -xzf "$archive" -C .abi-sdk
cp .abi-sdk/Cargo.lock.abi .abi-sdk/Cargo.lock
cp .abi-sdk/Cargo.lock.abi Cargo.lock
{
  echo '[patch.crates-io]'
  for crate in hya-runtime-abi hya-proto hya-tool hya-provider; do
    printf '%s = { path = ".abi-sdk/crates/%s" }\n' "$crate" "$crate"
  done
} > .cargo/config.toml
