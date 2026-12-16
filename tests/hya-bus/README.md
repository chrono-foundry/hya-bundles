# Goal evaluator on hya-bus

The first migrating consumer is `hya/goal`. The user command is still `hya goal`. Each iteration can delegate the independent verdict to one authorized native evaluator. Existing evaluators remain usable through `hya/goal:evaluate`.

## How a request reaches a provider

The versioned [contract](../../bundles/shared/goal-evaluation/v1.json) covers both directions. Its identity is `goal/evaluation`, `evaluate`, major 1, revision 1. Hash the exact UTF-8 file, including the final newline. The [Rust constants](../../bundles/shared/goal-evaluation/src/lib.rs) have no SDK dependency. The caller and provider need no dependency on each other's implementation.

For a driver session, build the consumer with a layout 3 SDK, install a trusted evaluator, and pass an absolute `HYA_BUS_DRIVER_POLICY` to the command. A [sample policy](policy.json) grants access to the test fixture only. Replace the provider with the ID of a reviewed evaluator before using real data. The provider receives the complete goal condition and transcript, including tool names and phases. Native bundles share the process. Only grant this route to code trusted to read the session.

1. The host negotiates optional `CapabilityDirectory` 16@1. A session with that grant discovers the exact schema on each evaluation. A tie is an error. Authorize just one matching provider.
2. A selected provider receives one UTF-8 JSON object with string fields `condition` and `transcript`. It returns an object with boolean `met` and an optional string `reason`. Requests and replies each have a 24 KiB encoded payload limit. There is no transcript truncation.
3. An older SDK, missing session or directory, or an empty discovery preserves the original hook and model behavior. The fallback model comes from the CLI, bundle configuration or worker model. A legacy hook may still decline or fail according to its original contract.
4. After selection, a failed invocation, cancellation, incorrect provider, oversized payload or malformed verdict terminates that evaluation. No second provider, hook or model receives a replay. `discover_only` also rejects execution. For a clean fallback, remove the rule.

The formal [pin](../../abi-pin.json) stays in place. The packaged SDK manifest identifies layout 3 even when two SDKs carry version `0.1.0`. Building with the existing pin produces a legacy-path consumer. Building with layout 3 compiles in the bus path. Both declare the optional interface so the manifest and Describe agree. Consumer builds continue using the SDK's `bus` module. New providers use `hya-bus` directly.

## Reproduce the test

The [fixture](goal-evaluator/native/src/lib.rs) recognizes only a fixed goal and assistant response. It cannot evaluate general completion. It lives outside the release inventory. Use an isolated checkout with an installed layout 3 SDK from the host under test. Follow the SDK setup in the [repository guide](../../README.md). From the root of this checkout, run the following commands on macOS or Linux.

```sh
export HOST=/absolute/path/to/hya
export HYA_BIN="$HOST/target/debug/hya"
export PACKAGES="$PWD/target/goal-bus-test"
bash tests/hya-bus/build.sh "$HOST/target/debug/xtask" "$PACKAGES"
python3 scripts/test-goal-bus.py "$HYA_BIN" "$PACKAGES"
```

The test starts a local scripted model, uses a temporary home and database, and checks worker and judge request counts on each launch. Add `--parent /path/to/previous/hya --pinned-goal /path/to/legacy-sdk-goal.hyabundle` to reopen the same store with both hosts and both SDK builds. It removes the new provider before downgrading.

For a single-session test, use a host checkout containing the external driver harness. Build the host peer and run the ignored test explicitly. Use only local packages you trust.

```sh
cd "$HOST"
cargo build --locked -p hya-backend --example test_v3_host_peer
HYA_BUS_CONSUMER="$PACKAGES/goal.hyabundle" \
HYA_BUS_PROVIDER="$PACKAGES/evaluator.hyabundle" \
HYA_BUS_SCENARIO="$PACKAGES/scenario.json" \
cargo test --locked -p hya-backend --lib hya_bus_external_driver -- --ignored --nocapture
```

The same driver and session must report the provider verdict, then the fallback verdict after policy withdrawal, then the provider verdict after restoration. No installed package is replaced in this test.
