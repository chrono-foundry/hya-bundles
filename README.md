# Hya bundles

This repository publishes the first-party, extra, and example bundles indexed
by the official Hya registry. Use `hya bundle search --remote ""` to discover
packages or `hya bundle install hya-extra/jev-model-router -y` to install one.

For a native build, generate the SDK with the matching Hya host's
`cargo run --locked -p xtask -- package-abi-sdk --out sdk`, then run
`bash scripts/setup-abi-sdk.sh <sdk.tar.gz>` and `cargo build --release --lib`
here. The SDK supplies the four ABI crates and the initial dependency lock.
The workflow bundle also uses the host's prepared catalog implementation.
The corresponding host crate sources are retained at the pinned host revision.

Push a `v*` tag to pack and attest the release on GitHub-hosted runners.
Release assets include portable or target-specific `.hyabundle` files, detached
`.sigstore.json` proofs, per-target ABI manifests and SDKs, package inventories,
and `SHA256SUMS`. Install resolves native assets by target and ABI digest.
