"""Check packaged Goal and Loop drivers against the pinned SDK tools package."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys


def check_grants(driver, scenario, log):
    revision = {"goal": 2, "loop": 1}[driver]
    runs = scenario["runs"]
    if (scenario.get("binary", {}).get("revision") != revision
            or [r["grant"] for r in runs] != [True, False, True]):
        raise ValueError(f"{driver}: missing binary case or grant/revoke/regrant scenario")
    expected = []
    for run in runs:
        grant = json.dumps(run["grant"])
        expected.extend([
            f"binary grant={grant} revision={revision} verified",
            f"grant={grant} {driver} outcome: {run['expected_stdout']}",
        ])
    # Cargo's serial harness may emit the test name before the first diagnostic.
    markers = re.findall(r"(?:binary )?grant=.*", log)
    if (markers != expected
            or "running 1 test" not in log
            or "test result: ok. 1 passed; 0 failed;" not in log):
        raise ValueError(f"{driver}: incomplete binary or ordinary driver evidence: {markers!r}")


def verify(tools: Path, dist: Path, out: Path) -> None:
    tools = Path(tools).resolve()
    out = Path(out).resolve()
    subprocess.run([sys.executable, "scripts/prepare-bus-sdk.py", "--require-release"], check=True)
    sdk = json.loads(Path(".abi-sdk-v3/abi-manifest.json").read_bytes())
    xtask = tools / "xtask"
    test_binary = tools / "hya-app-tests"
    suffix = "dylib" if sdk["target"].endswith("-apple-darwin") else "so"
    peer = tools / f"examples/libtest_v3_host_peer.{suffix}"
    for path in (xtask, test_binary, peer):
        if not path.is_file():
            raise FileNotFoundError(f"SDK tools package is missing {path.relative_to(tools)}")
    for script in ("tests/hya-bus/build.sh", "tests/hya-bus/loop-evaluator/build.sh"):
        subprocess.run(["bash", script, str(xtask), str(out)], check=True)
    env = dict(os.environ)
    for driver, prefix in (("goal", ""), ("loop", "loop-")):
        scenario = out / f"{prefix}scenario.json"
        env.update(
            HYA_BUS_CONSUMER=str(dist / f"hya--{driver}-{sdk['target']}.hyabundle"),
            HYA_BUS_PROVIDER=str(out / f"{prefix}evaluator.hyabundle"),
            HYA_BUS_SCENARIO=str(scenario),
        )
        # The grant markers are emitted on stderr. Preserve diagnostics even on failure.
        result = subprocess.run(
            [str(test_binary), "hya_bus_external_driver", "--ignored", "--nocapture"],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        print(result.stdout)
        (out / f"{driver}-engine.log").write_text(result.stdout)
        result.check_returncode()
        check_grants(driver, json.loads(scenario.read_bytes()), result.stdout)


if __name__ == "__main__":
    verify(*(Path(path).resolve() for path in sys.argv[1:]))
