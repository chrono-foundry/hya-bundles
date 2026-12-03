#!/usr/bin/env bash
# Acquire the pinned v2 and v3 native SDKs for one target.
#
# Prefers the published release asset from `abi-pin.json` (`abi_release_tag`)
# and verifies its SHA-256 against `ABI-SDK-SHA256SUMS` as well as `abi_semver`
# and `abi_contract_digest`. When `--allow-build-fallback --xtask <path>` is
# passed and the tag is not published yet (e.g. during pre-release CI), falls
# back to building the v2 SDK via `xtask package-abi-sdk`. The v3 archive
# always comes from the pinned host checkout via `xtask package-abi-v3-sdk`.
set -euo pipefail

repo_root=$(cd "$(dirname "$0")/.." && pwd)
pin_file="$repo_root/abi-pin.json"
target=""
out_dir=""
xtask=""
allow_fallback=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target)
      target=${2:?missing value for --target}
      shift 2
      ;;
    --out)
      out_dir=${2:?missing value for --out}
      shift 2
      ;;
    --xtask)
      xtask=${2:?missing value for --xtask}
      shift 2
      ;;
    --allow-build-fallback)
      allow_fallback=1
      shift
      ;;
    *)
      echo "usage: fetch-abi-sdk.sh --target <triple> --out <dir> --xtask <path> [--allow-build-fallback]" >&2
      exit 2
      ;;
  esac
done

[[ -n "$target" && -n "$out_dir" && -n "$xtask" ]] || {
  echo "fetch-abi-sdk: --target, --out, and --xtask are required" >&2
  exit 2
}

read -r hya_repo abi_release_tag expected_semver expected_contract < <(
  python3 - "$pin_file" <<'PY'
import json, sys
pin = json.load(open(sys.argv[1]))
print(pin["hya_repo"], pin["abi_release_tag"], pin["abi_semver"], pin["abi_contract_digest"])
PY
)

mkdir -p "$out_dir"
base_url="https://github.com/${hya_repo}/releases/download/${abi_release_tag}"
manifest_tmp=$(mktemp)
sums_tmp=$(mktemp)
trap 'rm -f "$manifest_tmp" "$sums_tmp"' EXIT

fetched=0
if curl -fsSL "${base_url}/abi-manifest-${target}.json" -o "$manifest_tmp" 2>/dev/null \
  && { curl -fsSL "${base_url}/ABI-SDK-SHA256SUMS-${target}" -o "$sums_tmp" 2>/dev/null \
    || curl -fsSL "${base_url}/ABI-SDK-SHA256SUMS" -o "$sums_tmp" 2>/dev/null; }; then
  abi_id=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["abi_id"])' "$manifest_tmp")
  remote_sdk="hya-abi-sdk-${abi_id}-${target}.tar.gz"
  curl -fsSL "${base_url}/${remote_sdk}" -o "${out_dir}/${remote_sdk}"
  cp "$manifest_tmp" "${out_dir}/abi-manifest-${target}.json"
  python3 - "$sums_tmp" "$out_dir" "$remote_sdk" "abi-manifest-${target}.json" <<'PY'
import hashlib, pathlib, sys
sums_file, out_dir, sdk_name, manifest_name = sys.argv[1:5]
expected = {}
for line in pathlib.Path(sums_file).read_text().splitlines():
    parts = line.strip().split()
    if len(parts) >= 2:
        expected[parts[1].lstrip("*").removeprefix("./")] = parts[0]
for name in (sdk_name, manifest_name):
    assert name in expected, f"{name} missing from ABI-SDK-SHA256SUMS"
    actual = hashlib.sha256((pathlib.Path(out_dir) / name).read_bytes()).hexdigest()
    assert actual == expected[name], f"SHA-256 mismatch for {name}: expected {expected[name]}, got {actual}"
print(f"Verified downloaded ABI SDK {sdk_name} against ABI-SDK-SHA256SUMS")
PY
  mv "${out_dir}/${remote_sdk}" "${out_dir}/hya-abi-sdk-${abi_id}.tar.gz"
  mv "${out_dir}/abi-manifest-${target}.json" "${out_dir}/abi-manifest.json"
  fetched=1
elif [[ "$allow_fallback" -eq 1 ]]; then
  echo "fetch-abi-sdk: ${abi_release_tag} assets unavailable; falling back to local xtask package-abi-sdk" >&2
  "$xtask" package-abi-sdk --out "$out_dir"
  fetched=1
fi

if [[ "$fetched" -ne 1 ]]; then
  echo "fetch-abi-sdk: failed to download ABI SDK from ${base_url} for ${target}" >&2
  exit 1
fi

python3 - "${out_dir}/abi-manifest.json" "$target" "$expected_semver" "$expected_contract" "${HYA_ABI_SKIP_PIN_CHECK:-0}" <<'PY'
import json, sys
manifest_path, target, expected_semver, expected_contract, skip_pin = sys.argv[1:6]
manifest = json.load(open(manifest_path))
assert manifest.get("target") == target, f"target mismatch: {manifest.get('target')} != {target}"
assert "hya_version" not in manifest, f"decoupled ABI SDK manifest must not embed hya_version: {manifest}"
if skip_pin != "1":
    assert manifest.get("abi_semver") == expected_semver, (
        f"abi_semver mismatch: got {manifest.get('abi_semver')}, pinned {expected_semver}"
    )
    assert manifest.get("abi_contract_digest") == expected_contract, (
        f"abi_contract_digest mismatch: got {manifest.get('abi_contract_digest')}, pinned {expected_contract}"
    )
print(
    f"ABI SDK ready: abi_semver={manifest.get('abi_semver')} "
    f"abi_id={manifest.get('abi_id')} target={target}"
)
PY

# The v3 source archive is built from the pinned host checkout. Its SDK release
# version is independent of the v2 lockstep version.
mkdir -p "$out_dir/v3"
"$xtask" package-abi-v3-sdk --out "$out_dir/v3"
sdk_version=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["v3_sdk_version"])' "$pin_file")
archives=("$out_dir"/v3/hya-abi-v3-sdk-*-"$target".tar.gz)
[[ "${#archives[@]}" == 1 ]] || {
  echo "fetch-abi-sdk: expected one v3 SDK for $target in $out_dir/v3" >&2
  exit 1
}
sdk_archive=${archives[0]}
tar -xOzf "$sdk_archive" abi-manifest.json | python3 -c '
import json, sys
manifest = json.load(sys.stdin)
target, version, skip_pin = sys.argv[1:]
assert manifest["abi_major"] == 3 and manifest["target"] == target, manifest
assert skip_pin == "1" or manifest["sdk_version"] == version, manifest
' "$target" "$sdk_version" "${HYA_ABI_SKIP_PIN_CHECK:-0}"
