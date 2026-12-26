# Hya bundles

> [!IMPORTANT]
> **`chrono-foundry/hya-bundles` is retired and archived.**
>
> All active first-party, extra, and example bundles now live in
> [`chrono-foundry/hya/tree/main/bundle`](https://github.com/chrono-foundry/hya/tree/main/bundle)
> and ship via [`chrono-foundry/hya`](https://github.com/chrono-foundry/hya).
> This repository remains archived read-only so historical GitHub Releases and
> Sigstore proofs continue to verify existing Registry v2 installations.

This repository publishes the first-party, extra, and example bundles indexed
by the official Hya registry. Use `hya bundle search --remote ""` to discover
packages or `hya bundle install hya-extra/jev-model-router -y` to install one.

**Temporarily deprecated: `hya/hashline`.** The host disables this override
and official builds omit its archive while stale-anchor batches can exceed the
turn deadline. Use the built-in file tools and exact-text `edit` (`old`, `new`).
The source and tests remain available for investigation.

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
other `abi_version`. `abi-pin.json` records only the independent SDK version
(`sdk_version`) that supplies the v3 Rust SDK. SDK releases live in
`chrono-foundry/hya` under `sdk-v<version>` tags (`sdk-v1.0.0` for SDK 1.0.0)
with a per-major version line, changelog and `.sigstore.json` proof for every
archive and `SHA256SUMS`. Within one SDK major, bundles stay source-compatible;
new SDK releases only add APIs or deprecate APIs, never remove them.

The pinned SDK release, and the `hya` in its tools package, must come from a
Hya revision that contains both the bus attachments of chrono-foundry/hya#604
and the allow-list resolution of chrono-foundry/hya#631. The built-in agents
with allow lists, such as `hya-goal-verifier`, `hya-loop-verifier` and
`hya-plan`, name `harness:skill/*` and tools that may not be installed. An
older host rejects these allow lists and the agents fail to start. With the
SDK tools package, CI and the release builds run `scripts/test-goal-review.py`,
which starts the Goal verifier, and `scripts/test-bus-drivers.py`, which starts
the Loop verifier; both fail on such a host. Which release targets run each
check is listed under [SDK compatibility](#sdk-compatibility).

Download and verify the SDK release with `setup-abi-sdk.sh`. It checks
`SHA256SUMS` and every downloaded archive against the `release.yml` workflow
identity for the `sdk-v<version>` tag, then unpacks the native SDK into
`.abi-sdk-v3`, the packaging tools (`hya`, `xtask`, and on Linux x86_64 and macOS ARM64 also
`hya-app-tests` plus `examples/libtest_v3_host_peer.so` or `.dylib`) into `.sdk-tools`,
and the TUI SDK (`package.json`, `src/`, `bun.lock`) into
`packages/hya-tui-sdk`:

```sh
export CARGO_TARGET_DIR="$PWD/target"
bash scripts/setup-abi-sdk.sh --target "$(rustc -vV | sed -n 's/^host: //p')" \
  --components native,tools
python3 scripts/prepare-bus-sdk.py --require-release
export HYA_BIN="$PWD/.sdk-tools/hya"
XTASK="$PWD/.sdk-tools/xtask"
python3 scripts/package.py "$XTASK" portable dist
python3 scripts/package.py "$XTASK" native dist .abi-sdk-v3/abi-manifest.json
python3 scripts/check-bus.py dist
python3 scripts/test-process-bundles.py dist
python3 scripts/test-bus-drivers.py .sdk-tools dist "$(mktemp -d)"
python3 scripts/test-goal-review.py "$HYA_BIN" dist
python3 scripts/test-native-v3.py "$HYA_BIN" dist
```

For a local already-downloaded release directory, pass `--release-dir <dir>`
to `setup-abi-sdk.sh`; signature verification still runs. The Cargo workspace
requires `hya-bus` `4`, so an incompatible SDK major is rejected at build
time.

Packaging checks each library's `hya_v3_entry` export and verifies the
archives with `HYA_BIN` when it is set. Native inventory rows record the SDK
`sdk_version`; the SDK archives themselves are published only by the Hya SDK
release, not copied into bundle releases. The real-host suite
uses isolated configuration, a local model, and the same archives it installs.
The pinned SDK's `bundle verify --conformance` exercises its dedicated ABI
fixture, which exports a tool named `conformance`, a service, a diagnostic
stream, and the SessionStore grant. The shipped bundles use package verification
and the real-host suite to exercise their own interfaces.

### SDK compatibility

Production builds require SDK layout 4 (`sdk-v4.0.0+`), the packaged `hya-bus`
crate, and `binary_driver`, `json_driver`, `bus_attachments`, `unified_mounts`,
`invoke_next`, `bus_streams`, and `scoped_bus` in `sdk_features`. All 31 active
bundles declare explicit `mounts.exports` and avoid the
deprecated `ExtensionRegistry` (`interface_id: 7`). CI and the
`x86_64-unknown-linux-gnu` and `aarch64-apple-darwin` release builds check
the actual Loop archive on the host with the driver harness from the SDK tools
package. The SDK ships that harness only for those two targets, so the
`aarch64-unknown-linux-gnu` release build packs its Loop archive without the
driver check; it still runs the Goal review check. The
[packaged driver checks](tests/hya-bus/README.md) exercise Loop with both small
and large messages. Direct binary calls and ordinary driver
invocations must succeed with a grant, return a missing provider or use the
configured default after revocation, then succeed again after
reauthorization. The separate Goal check runs the CLI and session API
against its own reviewer.

The JavaScript check needs 7-Zip and Bun. It extracts each process into its
own directory before exercising the installed `ProcessBus` v2 adapter and
reverse calls.

Because the workspace requires `hya-bus` `4` and `CapabilityDirectory`
`16@2`, historical pre-directory host SDKs (`0.63.1`, `0.66.6`, `0.67.0`) are
no longer built in CI; `scripts/test-bus-gates.py` (run in the standalone
`gates` CI job) verifies that `scripts/prepare-bus-sdk.py --require-release`
rejects older layouts and missing feature flags. Official builds and releases
consume only the signed standalone SDK.

Run `scripts/check-bus.py` after both package builds in a single-target output
directory. It matches package IDs, runtime kinds, source directories and
versions to the manifests, checks native dependencies, process assets, explicit
`mounts` declarations, and absence of deprecated `interface_id: 7`, and
includes all declarative bundles.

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

The bundle TUI tests load `@hya/tui-sdk` from the verified standalone TUI SDK
archive unpacked at `packages/hya-tui-sdk`, not from a host checkout. Unpack it
once, install its locked dependencies and run the tests:

```sh
bash scripts/setup-abi-sdk.sh --target "$(rustc -vV | sed -n 's/^host: //p')" \
  --components tui
bash scripts/link-hya.sh            # HYA_TUI_SDK=/path/to/unpacked/sdk to override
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
The workflow downloads and verifies the signed standalone SDK pinned by
`abi-pin.json` (`scripts/setup-abi-sdk.sh`) instead of checking out the Hya
host. Release assets include portable and target-specific `.hyabundle` files,
detached `.sigstore.json` proofs, package inventories (native rows include
`sdk_version`), and `SHA256SUMS`. The ABI v3 Rust SDK, TUI SDK and SDK tools
are published separately in Hya's signed `sdk-v<version>` release. Install
resolves native assets by target. Use the "Sync SDK pin" workflow to update
`abi-pin.json` from a verified SDK release tag.

Published bundle versions are immutable. CI compares every bundle with the base
revision and rejects a changed bundle directory that keeps the same
`identity.version`, a new version that does not strictly increase, or a removed
bundle. Because Native bundles are rebuilt against the pinned SDK, changing
`abi-pin.json`'s `sdk_version` also requires a version bump for every Native
bundle, even when no bundle source file changed. Run the same check locally:

```sh
python3 scripts/check-immutable-versions.py --base origin/main
```

`scripts/test-bus-gates.py` exercises the release gate itself with synthetic
signed archives: missing and wrong signatures, tampered archives and checksums,
mismatched SDK manifests, wrong targets/layouts/features, malformed tool and TUI
packages, unsafe tar members, legacy SDK shims, immutable versions, and empty
driver-test output. It needs no host checkout and no real signing key.
