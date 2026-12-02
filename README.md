# Hya bundles

This repository publishes the first-party, extra, and example bundles indexed
by the official Hya registry. Use `hya bundle search --remote ""` to discover
packages or `hya bundle install hya-extra/jev-model-router -y` to install one.

## Building the ABI v2 and v3 workspace

`abi-pin.json` records the lockstep v2 release and digest and the host revision
that supplies the v3 SDK. The sync workflow updates the v2 pin independently
of the v3 host revision.

Build `xtask` and `hya` from the pinned host revision, then run:

```sh
export CARGO_TARGET_DIR="$PWD/target"
export HYA_BIN=/path/to/hya/target/debug/hya
XTASK=/path/to/hya/target/debug/xtask
bash scripts/fetch-abi-sdk.sh --target "$(rustc -vV | sed -n 's/^host: //p')" \
  --out sdk --xtask "$XTASK" --allow-build-fallback
bash scripts/setup-abi-sdk.sh sdk/hya-abi-sdk-*.tar.gz sdk/v3/hya-abi-v3-sdk-*.tar.gz
python3 scripts/package.py "$XTASK" portable dist
python3 scripts/package.py "$XTASK" native dist sdk/abi-manifest.json
python3 scripts/test-native-v3.py "$HYA_BIN" dist
```

Packaging checks the v2 export's digest and the v3 entry symbol, and verifies
installability of the v3 archives when `HYA_BIN` is set. The real-host suite
uses isolated configuration, a local model, and the same archives it installs.
The pinned host's `bundle verify --conformance` exercises its dedicated ABI
fixture, which exports a tool named `conformance`, a service, a diagnostic
stream, and the SessionStore grant. The shipped bundles use package verification
and the real-host suite to exercise their own interfaces.

## Releasing official bundles

Push a `v*` tag to pack and attest the release on GitHub-hosted runners via
[`.github/workflows/release-official-bundle.yml`](.github/workflows/release-official-bundle.yml).
Release assets include portable and target-specific `.hyabundle` files,
detached `.sigstore.json` proofs, per-target ABI manifests and SDKs, package
inventories, and `SHA256SUMS`. Install resolves native assets by target and
ABI digest.
