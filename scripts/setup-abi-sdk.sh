#!/usr/bin/env bash
set -euo pipefail
v2=$(realpath "${1:?usage: setup-abi-sdk.sh <v2-sdk.tar.gz> <v3-sdk.tar.gz>}")
v3=$(realpath "${2:?usage: setup-abi-sdk.sh <v2-sdk.tar.gz> <v3-sdk.tar.gz>}")
cd "$(dirname "$0")/.."
mkdir -p .abi-sdk .abi-sdk-v3 .cargo
tar -xzf "$v2" -C .abi-sdk
tar -xzf "$v3" -C .abi-sdk-v3
cp .abi-sdk/Cargo.lock.abi .abi-sdk/Cargo.lock
cp .abi-sdk-v3/Cargo.lock.abi .abi-sdk-v3/Cargo.lock
cp .abi-sdk/Cargo.lock.abi Cargo.lock
{
  echo '[patch.crates-io]'
  for crate in hya-runtime-abi hya-proto hya-tool hya-provider; do
    printf '%s = { path = ".abi-sdk/crates/%s" }\n' "$crate" "$crate"
  done
} > .cargo/config.toml
