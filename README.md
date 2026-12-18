# Hya bundles

This repository publishes the first-party, extra, and example bundles indexed
by the official Hya registry. Use `hya bundle search --remote ""` to discover
packages or `hya bundle install hya-extra/jev-model-router -y` to install one.

## Authoring with hya-bus

Choose the interface that corresponds to the bundle manifest.

- Native bundles import `hya_bus` for registration, host calls and routing.
  Keep Native ABI v3 as the library boundary. Only
  [hya-bus-transport](crates/hya-bus-transport/src/lib.rs) depends directly
  on the wire crate for media constants, decoding and the service model stream.
  Ordinary host calls and broadcast hooks do not need a capability directory.
- JavaScript processes use [ProcessBus](bundles/shared/hya-bus-process/README.md)
  over the host's process v1 JSON-RPC protocol. Source packages carry a copy
  of the adapter as an asset. The Anthropic build inlines it.
- Resource, agent, command, TUI and MCP-only bundles use the declarative
  manifest. These have no backend entry to register or extra process to start.

The [Loop driver](tests/hya-bus/loop-evaluator/README.md) optionally discovers
providers through interface 16. Authorize the caller, provider, operation,
revision and schema digest explicitly. Only grant a provider access to
transcripts it is allowed to read. An absent route preserves the existing
hook or model path. After dispatch, a failed invocation cannot trigger a
second delivery. Loop keeps its fail-open stop check.

The [Goal driver](bundles/builtin/goal/bundle.yaml) has its own reviewer agent.
The worker reports completion with `goal_complete`. The reviewer receives the
goal and the worker's report and checks the available evidence. The complete
session transcript stays out of the review request.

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
python3 scripts/prepare-bus-sdk.py --require-release
python3 scripts/package.py "$XTASK" portable dist
python3 scripts/package.py "$XTASK" native dist .abi-sdk-v3/abi-manifest.json
python3 scripts/check-bus.py dist
python3 scripts/test-process-bundles.py dist
python3 scripts/test-bus-drivers.py /path/to/hya dist "$(mktemp -d)"
python3 scripts/test-goal-review.py "$HYA_BIN" dist
python3 scripts/test-native-v3.py "$HYA_BIN" dist
```

Packaging checks each library's `hya_v3_entry` export and verifies the
archives with `HYA_BIN` when it is set. The real-host suite
uses isolated configuration, a local model, and the same archives it installs.
The pinned host's `bundle verify --conformance` exercises its dedicated ABI
fixture, which exports a tool named `conformance`, a service, a diagnostic
stream, and the SessionStore grant. The shipped bundles use package verification
and the real-host suite to exercise their own interfaces.

### SDK compatibility

Production builds require SDK layout 4, the packaged `hya-bus` crate and
both `binary_driver` and `bus_attachments` in `sdk_features`. `json_driver` is
optional. The [packaged driver checks](tests/hya-bus/README.md) exercise
Loop with both small and large messages. Direct binary calls and ordinary
driver invocations must succeed with a grant, return a missing provider or
use the configured default after revocation, then succeed again after
reauthorization. The separate Goal check runs the CLI and session API
against its own reviewer.

The JavaScript check needs 7-Zip and Bun. It extracts each process into its
own directory before exercising the installed adapter and reverse calls.

The compatibility job tests older SDKs separately. The released 0.67.0 SDK
uses layout 3 without the directory. Some experimental layout 3 archives
already include the facade. For SDKs without it the setup script generates
a local re-export of the original SDK inside the unpacked build directory.
The import path stays the same and directory calls remain disabled.
Use the original archive via `HYA_ABI_SDK_ARCHIVE` for host source builds.
The prepared legacy build directory contains an extra crate and cannot be
used as a pristine `HYA_ABI_SDK_DIR`. Keep separate Cargo target directories
when comparing SDKs that share package versions.

Run `scripts/check-bus.py` after both package builds in a single-target output
directory. It matches package IDs, runtime kinds, source directories and
versions to the manifests, checks native dependencies and process assets,
and includes all declarative bundles.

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
