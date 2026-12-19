# Loop evaluator integration

The built-in `hya/loop` requests the optional directory 16@1. Each worker
iteration consults the three operations separately under `loop/evaluation`,
major 1, revision 1. The [shared Rust codec](../../../bundles/shared/loop-contract/src/lib.rs)
checks field lengths, UTF-8, score and evidence ranges, booleans and trailing bytes.

The bus enforces its payload budget for each request and response. Larger
messages require a host and both peers that support them. Revision 1 encodes
each UTF-8 field length and each list count as a
little-endian unsigned 16-bit integer. A single field can contain up to 65,535
bytes. A complete message can be larger. Encoding rejects a field or list that
cannot fit its prefix without truncating the input or trying another provider.

| Operation | Input | Result |
|---|---|---|
| [verifier](../../../bundles/shared/loop-contract/verifier.json) | Target, full transcript | Score, satisfaction, quality, gaps, summary and reason |
| [planner](../../../bundles/shared/loop-contract/planner.json) | Target, history, last verdict and notes | Directive, continuity brief, notes and strategy change |
| [should_stop](../../../bundles/shared/loop-contract/should_stop.json) | Target, full transcript | Stop flag and reason |

### Updating preview grants

The draft schemas no longer embed the original 24 KiB transport limit.
Their SHA-256 digests changed before release. Rebuild the Loop consumer and
provider from matching schemas, then replace each preview rule's
`schema_sha256` with the SHA-256 of the corresponding JSON file linked above,
including its final newline. Keep the operation, major version and revision
matched to that file. The generated `loop-scenario.json` contains the new test rules.
Old and new digests do not interoperate. Restore the matching pair of packages
and their policy together when rolling back.

Grant each exact digest separately and only to a trusted provider allowed to
read that input. Without a directory grant or when discovery returns NotFound
or Unavailable (a retired caller generation), the existing Hook and model
path remains available. A selected operation never replays through a
fallback, including when its provider disappears. The verifier and planner
propagate errors. A stop consult still fails open and the
iteration continues to verification. The driver owns the decision to stop.

For a prepared transcript, a host can call `hya/loop:loop` via
`NativeDriver::run_binary` with the verifier digest and
`Input::encode_parts(target, transcript)`. Decode a successful reply with
`Verdict::decode`. This direct operation performs one exact verification and
never starts the worker or planner. It requires the SDK's `binary_driver`
feature and a live grant.

## Local verification

This provider accepts only scripted test data and remains outside the inventory.
Use a disposable checkout with a layout 4 SDK. From the bundles repository root
on macOS or Linux, run the following with the matching host build.

```sh
export HOST=/absolute/path/to/hya
export PACKAGES="$PWD/target/loop-bus-test"
bash tests/hya-bus/loop-evaluator/build.sh "$HOST/target/debug/xtask" "$PACKAGES"
cd "$HOST"
cargo build --locked -p hya-app --example test_v3_host_peer
HYA_BUS_CONSUMER="$PACKAGES/loop.hyabundle" \
HYA_BUS_PROVIDER="$PACKAGES/loop-evaluator.hyabundle" \
HYA_BUS_SCENARIO="$PACKAGES/loop-scenario.json" \
cargo test --locked -p hya-app --lib hya_bus_external_driver -- --ignored --nocapture
```

The first worker yields a draft. The planner checks the verifier's exact
verdict and the history. A stop decision on iteration two requires both parts
of the planned directive in the new worker's transcript. With the rule
withdrawn, the fallback model supplies a distinct result. Restoring it must
restore the two-step result in the same session. SDKs that advertise the
direct binary driver also run independent byte vectors on each policy transition.

The build writes an independent large-message scenario when the SDK
advertises `bus_attachments`. On the matching host, repeat the test with
`HYA_BUS_SCENARIO="$PACKAGES/loop-large-scenario.json"`. Both workers supply
25,600 bytes of patterned evidence between markers. The verifier and stop
check require the exact pattern. The verifier includes it in the reply and
the planner validates the entire verdict. The direct binary case checks both
directions byte for byte. The small scenario remains usable with older SDKs.
