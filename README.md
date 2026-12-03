# Hya bundles

This repository publishes the first-party, extra, and example bundles indexed
by the official Hya registry. Use `hya bundle search --remote ""` to discover
packages or `hya bundle install hya-extra/jev-model-router -y` to install one.

## Building the Native ABI v3 workspace

Every official native bundle targets Native ABI v3 only; packaging rejects any
other `abi_version`. `abi-pin.json` records the host revision that supplies the
v3 Rust SDK, together with the ABI and SDK versions it must carry. Run the
"Sync Native ABI pin" workflow with a host tag to move the pin.

Build `xtask` and `hya` from the pinned host revision, then run:

```sh
export CARGO_TARGET_DIR="$PWD/target"
export HYA_BIN=/path/to/hya/target/debug/hya
XTASK=/path/to/hya/target/debug/xtask
bash scripts/setup-abi-sdk.sh --host /path/to/hya --xtask "$XTASK" \
  --target "$(rustc -vV | sed -n 's/^host: //p')" --out sdk
python3 scripts/package.py "$XTASK" portable dist
python3 scripts/package.py "$XTASK" native dist .abi-sdk-v3/abi-manifest.json
python3 scripts/test-native-v3.py "$HYA_BIN" dist
```

Packaging checks each library's `hya_v3_entry` export and verifies the
archives with `HYA_BIN` when it is set. The real-host suite
uses isolated configuration, a local model, and the same archives it installs.
The pinned host's `bundle verify --conformance` exercises its dedicated ABI
fixture, which exports a tool named `conformance`, a service, a diagnostic
stream, and the SessionStore grant. The shipped bundles use package verification
and the real-host suite to exercise their own interfaces.

## Releasing official bundles

Push a `v*` tag to pack and attest the release on GitHub-hosted runners via
[`.github/workflows/release-official-bundle.yml`](.github/workflows/release-official-bundle.yml).
Release assets include portable and target-specific `.hyabundle` files,
detached `.sigstore.json` proofs, the per-target ABI v3 Rust SDKs, package
inventories, and `SHA256SUMS`. Install resolves native assets by target.
