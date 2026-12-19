#!/usr/bin/env bash
# Build the Native ABI v3 Rust SDK from the pinned host checkout, check it
# against `abi-pin.json`, and unpack it into `.abi-sdk-v3` for the workspace.
# `HYA_ABI_SKIP_PIN_CHECK=1` skips the version checks for a host ref override.
set -euo pipefail
usage="usage: setup-abi-sdk.sh --host <hya checkout> --xtask <path> --target <triple> --out <dir>"
host="" xtask="" target="" out=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --host) host=${2:?$usage}; shift 2 ;;
    --xtask) xtask=${2:?$usage}; shift 2 ;;
    --target) target=${2:?$usage}; shift 2 ;;
    --out) out=${2:?$usage}; shift 2 ;;
    *) echo "$usage" >&2; exit 2 ;;
  esac
done
[[ -n "$host" && -n "$xtask" && -n "$target" && -n "$out" ]] || { echo "$usage" >&2; exit 2; }
mkdir -p "$out"
host=$(realpath "$host")
xtask=$(realpath "$xtask")
out=$(realpath "$out")
cd "$(dirname "$0")/.."

"$xtask" package-abi-v3-sdk --out "$out"
archives=("$out"/hya-abi-v3-sdk-*-"$target".tar.gz)
[[ "${#archives[@]}" == 1 && -f "${archives[0]}" ]] || {
  echo "setup-abi-sdk: expected one v3 SDK for $target in $out" >&2
  exit 1
}

rm -rf .abi-sdk-v3
mkdir -p .abi-sdk-v3
# SDK revisions may keep the same crate versions and archive timestamps.
# Use fresh mtimes so Cargo rechecks path dependencies after a host change.
tar -xmzf "${archives[0]}" -C .abi-sdk-v3
python3 - abi-pin.json .abi-sdk-v3/abi-manifest.json "$host/versions.toml" "$target" "${HYA_ABI_SKIP_PIN_CHECK:-0}" <<'PY'
import json, re, sys
pin_path, manifest_path, versions_path, target, skip_pin = sys.argv[1:]
pin = json.load(open(pin_path))
manifest = json.load(open(manifest_path))
abi_semver = re.search(r'^abi_version = "([^"]+)"$', open(versions_path).read(), re.M)[1]
assert manifest["abi_major"] == 3 and abi_semver.split(".")[0] == "3", (manifest, abi_semver)
assert manifest["target"] == target, f"SDK target {manifest['target']} != {target}"
if skip_pin != "1":
    assert abi_semver == pin["abi_semver"], f"host ABI {abi_semver} != pinned {pin['abi_semver']}"
    assert manifest["sdk_version"] == pin["sdk_version"], (
        f"SDK {manifest['sdk_version']} != pinned {pin['sdk_version']}"
    )
print(f"ABI v3 SDK ready: abi_semver={abi_semver} sdk_version={manifest['sdk_version']} target={target}")
PY
python3 scripts/prepare-bus-sdk.py
cp .abi-sdk-v3/Cargo.lock.abi .abi-sdk-v3/Cargo.lock
# Seed the workspace lockfile with the host-tested SDK dependency versions.
cp .abi-sdk-v3/Cargo.lock.abi Cargo.lock
