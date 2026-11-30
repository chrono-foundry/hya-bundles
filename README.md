# Hya bundles

This repository publishes the first-party, extra, and example bundles indexed
by the official Hya registry. Use `hya bundle search --remote ""` to discover
packages or `hya bundle install hya-extra/jev-model-router -y` to install one.

## Decoupled Native ABI pin (`abi-pin.json`)

Native bundles target the independently versioned Native Runtime ABI pinned in
[`abi-pin.json`](abi-pin.json) (`abi_semver`, `abi_contract_digest`,
`abi_release_tag`, and `rust_toolchain`), rather than rebuilding on every `hya`
host release:

- **Automatic sync:** When `chrono-foundry/hya` publishes a changed ABI
  (`abi-v<semver>` or a `v<hya>` release whose ABI changed) and dispatches
  `hya-abi-changed`, [`.github/workflows/sync-abi.yml`](.github/workflows/sync-abi.yml)
  reads `abi-contract.lock` from that tag, updates `abi-pin.json` (and
  `rust-toolchain.toml` if needed), and opens a PR for CI verification.
- **Local native build:** Fetch or build the matching ABI SDK, patch Cargo, and
  build:
  ```sh
  bash scripts/fetch-abi-sdk.sh --target "$(rustc -vV | sed -n 's/^host: //p')" --out sdk
  bash scripts/setup-abi-sdk.sh sdk/hya-abi-sdk-*.tar.gz
  cargo build --release --lib
  ```
  When testing against an unreleased local `hya` checkout, pass
  `--xtask /path/to/hya/target/debug/xtask --allow-build-fallback` to
  `scripts/fetch-abi-sdk.sh` (or run `xtask package-abi-sdk --out sdk` directly).

## Releasing official bundles

Push a `v*` tag to pack and attest the release on GitHub-hosted runners via
[`.github/workflows/release-official-bundle.yml`](.github/workflows/release-official-bundle.yml).
Release assets include portable and target-specific `.hyabundle` files,
detached `.sigstore.json` proofs, per-target ABI manifests and SDKs, package
inventories, and `SHA256SUMS`. Install resolves native assets by target and
ABI digest.
