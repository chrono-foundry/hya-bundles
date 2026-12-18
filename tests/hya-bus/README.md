# Packaged driver tests

[Loop](loop-evaluator/README.md) exercises the capability directory with an
independent native provider. The test runs the packaged consumer archive
from the build under test. The fixture provider stays outside the inventory.
It verifies an ordinary worker loop and an independent binary request through
grant, revocation and reauthorization. The harness repeats both paths with
large requests and replies, including the complete worker evidence.

From the repository root, install the verified standalone SDK and its tools
package (see the [repository guide](../../README.md)); no host checkout is
needed. Build the native and portable archives as described there. Run the
following checks against them.

```sh
export HYA_BIN="$PWD/.sdk-tools/hya"
export PACKAGES="$PWD/target/driver-test"
python3 scripts/test-bus-drivers.py .sdk-tools dist "$PACKAGES"
python3 scripts/test-goal-review.py "$HYA_BIN" dist
```

The [driver harness](../../scripts/test-bus-drivers.py) calls
[build.sh](build.sh) with the SDK's `xtask` and a scratch directory, then
runs the prebuilt `hya-app-tests` with `examples/libtest_v3_host_peer` from
the tools package. It requires an SDK that advertises `binary_driver`,
`json_driver` and `bus_attachments`. The directory holds the test provider, two scenarios and
separate engine logs. Use the [Loop fixture instructions](loop-evaluator/README.md)
to run the small scenario alone on older directory-capable SDKs.

Goal has a separate [review test](../../scripts/test-goal-review.py).
The worker reports completion with `goal_complete`. The bundle asks its own
reviewer agent to judge the goal and the worker's report. The test uses the
packaged Goal, core agents and OpenAI provider with a local scripted model,
an isolated home and a temporary database. It checks the CLI and the session
API used by `/goal`.
