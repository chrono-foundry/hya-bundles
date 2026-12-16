"""Exercise the public Goal command with an isolated HOME and local scripted model.

The four trusted packages must be built by tests/hya-bus/build.sh. With
--parent and --pinned-goal, also reopen the same database on an older host.
"""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile

support = runpy.run_path(str(Path(__file__).with_name("test-native-v3.py")))
fixture = Path(__file__).resolve().parents[1] / "tests" / "hya-bus"


def exercise(args, root):
    project = root / "project"
    cfg = root / "config" / "hya"
    project.mkdir()
    cfg.mkdir(parents=True)
    (root / "home").mkdir()
    env = {k: v for k, v in os.environ.items() if not k.startswith("HYA_")}
    env.update(
        HOME=str(root / "home"),
        XDG_CONFIG_HOME=str(cfg.parent),
        XDG_DATA_HOME=str(root / "data"),
        XDG_STATE_HOME=str(root / "state"),
        XDG_CACHE_HOME=str(root / "cache"),
        HYA_DISABLE_LOCAL_DISCOVERY="1",
        HYA_DISABLE_MODELS_FETCH="1",
    )
    hya = args.host.resolve()
    packages = args.packages.resolve()
    counts = Counter()

    def cli(*command, fails=False):
        result = subprocess.run(
            [hya, *command], cwd=project, env=env, text=True, capture_output=True, timeout=90
        )
        if (result.returncode != 0) != fails:
            raise AssertionError((command, result.returncode, result.stdout, result.stderr))
        return result.stdout + result.stderr

    def install(path):
        output = cli("bundle", "install", "-y", str(path))
        assert "installed " in output, output

    def model(body):
        text = json.dumps(body["messages"])
        if "## CONDITION" in text:
            assert "verified-42" in text, text
            counts["judge"] += 1
            answer = '{"met":true,"reason":"fallback model"}'
        else:
            counts["worker"] += 1
            answer = "verified-42"
        return [support["chunk"]({"role": "assistant", "content": answer}, "stop")]

    def check(name, route, prompt="Return the release marker"):
        counts.clear()
        output = cli("--bundles", "full", "--yolo", "goal", prompt, "--max-iterations", "1",
                     fails=route == "reject")
        expected = Counter(worker=1, judge=int(route == "fallback model"))
        assert counts == expected, (name, counts, output)
        if route == "reject":
            assert "Achieved" not in output, output
        else:
            assert "Achieved" in output and route in output, (name, output)
        print(f"{name} -> {route}, worker={counts['worker']} judge={counts['judge']}", flush=True)

    (cfg / "permissions.toml").write_text(
        f'schema_version = 1\ndefault_mode = "danger"\n[projects.{json.dumps(str(project))}]\ntrust = "all"\n'
    )
    for package in ("agents", "openai", "goal"):
        install(packages / f"{package}.hyabundle")
    (cfg / "config.toml").write_text('schema_version = 3\ndefault_model = "fake/model"\n')
    policy = root / "driver-policy.json"
    rules = (fixture / "policy.json").read_text()
    policy.write_text(rules)
    bus = "independent bus verdict"
    legacy = "fallback model"
    with support["model_server"](model) as (url, errors):
        (cfg / "models.toml").write_text(
            'schema_version = 1\n[providers.fake]\nkind = "openai-compatible"\n'
            f'base_url = "{url}/v1"\napi_key = "local-test-key"\n'
            '[[providers.fake.models]]\nid = "model"\nlimit = { context = 12000, output = 1024 }\n'
        )
        (root / "data" / "hya" / "auth.json").write_text(
            json.dumps({"fake": {"type": "api", "token": "local-test-key"}})
        )
        env["HYA_BUS_DRIVER_POLICY"] = str(policy)
        check("provider absent", legacy)
        install(packages / "evaluator.hyabundle")
        check("provider installed", bus)
        check("provider refused input", "reject", "Unsupported condition")
        policy.write_text(json.dumps({**json.loads(rules), "discover_only": True}))
        check("discovery only", "reject")
        policy.write_text('{"rules":[]}')
        check("policy revoked", legacy)
        policy.write_text(rules)
        env["HYA_BUS_POLICY"] = env.pop("HYA_BUS_DRIVER_POLICY")
        check("server policy alone", legacy)
        env["HYA_BUS_DRIVER_POLICY"] = env.pop("HYA_BUS_POLICY")
        cli("bundle", "disable", "test/goal-evaluator")
        check("provider disabled", legacy)
        cli("bundle", "enable", "test/goal-evaluator")
        check("provider enabled", bus)
        cli("bundle", "remove", "-y", "test/goal-evaluator")
        check("provider removed", legacy)
        if args.parent:
            del env["HYA_BUS_DRIVER_POLICY"]
            hya = args.parent.resolve()
            check("parent host and migrated consumer", legacy)
            if args.pinned_goal:
                cli("bundle", "remove", "-y", "hya/goal")
                install(args.pinned_goal.resolve())
                check("parent host and pinned SDK", legacy)
                hya = args.host.resolve()
                install(packages / "evaluator.hyabundle")
                env["HYA_BUS_DRIVER_POLICY"] = str(policy)
                check("candidate host and pinned SDK", legacy)
                cli("bundle", "remove", "-y", "hya/goal")
                install(packages / "goal.hyabundle")
                check("candidate restored", bus)
        assert not errors, errors


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("host", type=Path)
    parser.add_argument("packages", type=Path)
    parser.add_argument("--parent", type=Path)
    parser.add_argument("--pinned-goal", type=Path)
    opts = parser.parse_args()
    if opts.pinned_goal and not opts.parent:
        parser.error("--pinned-goal requires --parent")
    with tempfile.TemporaryDirectory(prefix="goal-bus-") as directory:
        exercise(opts, Path(directory))
