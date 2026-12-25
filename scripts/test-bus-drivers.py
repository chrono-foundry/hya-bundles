"""Check both Loop driver entry points with ordinary and large packaged messages
against the pinned SDK tools package."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys


def check_case(scenario, *, large):
    """Reject duplicate small fixtures and partial provider sequences before the run."""
    binary = scenario.get("binary", {})
    runs = scenario["runs"]
    if (scenario.get("driver") != "hya/loop:loop" or binary.get("revision") != 1
            or [r["provider"] for r in runs] != [True, False, True]):
        raise ValueError("Loop needs a binary case and an enable/disable/enable sequence")
    if "policy" in scenario:
        raise ValueError("Loop scenario must not include deprecated policy rules")
    # The historical inline boundary is used only to distinguish the test vectors.
    sizes = [len(bytes.fromhex(binary[key])) for key in ("request_hex", "response_hex")]
    for run in (runs[0], runs[2]):
        if len(run["replies"]) != 2:
            raise ValueError("expected two enabled Loop worker turns")
        sizes.extend(len(text.encode()) for text in run["replies"])
    if not all((size > 24 * 1024) == large and size > 0 for size in sizes):
        raise ValueError(f"wrong Loop fixture sizes for large={large}: {sizes}")


def check_runs(scenario, log):
    expected = []
    for run in scenario["runs"]:
        provider = json.dumps(run["provider"])
        expected.extend([
            f"binary provider={provider} revision=1 verified",
            f"provider={provider} loop outcome: {run['expected_stdout']}",
        ])
    # Cargo's serial harness may emit the test name before the first diagnostic.
    markers = re.findall(r"(?:binary )?provider=.*", log)
    if (markers != expected
            or "running 1 test" not in log
            or "test result: ok. 1 passed; 0 failed;" not in log):
        raise ValueError(f"incomplete binary or ordinary Loop driver evidence: {markers!r}")


def verify(tools: Path, dist: Path, out: Path) -> None:
    sdk = json.loads(Path(".abi-sdk-v3/abi-manifest.json").read_bytes())
    xtask = tools / "xtask"
    test_binary = tools / "hya-app-tests"
    suffix = "dylib" if sdk["target"].endswith("-apple-darwin") else "so"
    peer = tools / f"examples/libtest_v3_host_peer.{suffix}"
    for path in (xtask, test_binary, peer):
        if not path.is_file():
            raise FileNotFoundError(f"SDK tools package is missing {path.relative_to(tools)}")
    subprocess.run(["bash", "tests/hya-bus/build.sh", xtask, out], check=True)
    env = dict(os.environ,
               HYA_BUS_CONSUMER=str(dist / f"hya--loop-{sdk['target']}.hyabundle"),
               HYA_BUS_PROVIDER=str(out / "loop-evaluator.hyabundle"))
    for name, large in (("loop", False), ("loop-large", True)):
        path = out / f"{name}-scenario.json"
        scenario = json.loads(path.read_bytes())
        check_case(scenario, large=large)
        env["HYA_BUS_SCENARIO"] = str(path)
        # The run markers are emitted on stderr. Preserve diagnostics even on failure.
        result = subprocess.run(
            [test_binary, "hya_bus_external_driver", "--ignored", "--nocapture"],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        print(f"{name} driver checks\n{result.stdout}")
        (out / f"{name}-engine.log").write_text(result.stdout)
        result.check_returncode()
        check_runs(scenario, result.stdout)


if __name__ == "__main__":
    verify(*(Path(arg).resolve() for arg in sys.argv[1:]))
