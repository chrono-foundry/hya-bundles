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

### Goal on hya-bus

An optional [Goal evaluator](tests/hya-bus/README.md) can judge each iteration
through hya-bus. The linked guide covers SDK compatibility, binary and JSON
contracts, scoped authorization and a real command-line test. The fixture
stays outside the published bundle inventory.

### Multi-agent stream governor defaults

When `hya/multi-agent` starts without an explicit host `[admission].streams`
override, it configures three reserved host stream tiers aligned with the
host's CPU-scaled `StreamGovernorPolicy`:

- **Depth 0 (foreground root sessions):** `64` concurrent provider streams.
- **Depth 1 (child subagents):** `(cpus * 8).clamp(16, 256)`.
- **Depth 2+ (nested subagents):** `(cpus * 6).clamp(12, 128)`.

Any explicit `[admission].streams` configuration in the host `config.toml`
takes precedence over these defaults. On older hosts whose default depth-0 step
limit is lower than `64` (e.g. `steps = [56, ...]`), effective depth-0
concurrency remains bounded by the host's step limit unless `[admission].steps`
is also raised.

## Testing and previewing bundle TUIs

The bundle TUI tests load `@hya/tui-sdk` from a hya checkout through a
`packages` link at the repository root, as CI does. Create the link once, then
run the tests:

```sh
bash scripts/link-hya.sh            # HYA_SRC=/path/to/hya when it is not ../hya
bun test bundles/extra/ bundles/examples/mini-agents/tui/ bundles/builtin/
```

To see a bundle TUI while you edit it, run `bun run dev` in the hya
checkout's `packages/hya-tui`. It loads every bundle here, reloads a bundle
when you save one of its files, and offers each bundle's
`tui/*.scenario.ts` scenarios on its page. See hya's
`docs/contributing/tui-dev.md`.

## Releasing official bundles

Push a `v*` tag to pack and attest the release on GitHub-hosted runners via
[`.github/workflows/release-official-bundle.yml`](.github/workflows/release-official-bundle.yml).
Release assets include portable and target-specific `.hyabundle` files,
detached `.sigstore.json` proofs, the per-target ABI v3 Rust SDKs, package
inventories, and `SHA256SUMS`. Install resolves native assets by target.
