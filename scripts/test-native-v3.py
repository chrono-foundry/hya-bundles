"""Run the packaged native bundles in an isolated real Hya server.

The model endpoint scripts tool calls locally, including a single 2,560-read
round. Every read's snapshot is then needed to recover a stale anchor
while applying an edit farther down the same file.
"""
import argparse
import base64
from collections import Counter
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import selectors
import subprocess
import tempfile
import time
from threading import Thread
from urllib.error import HTTPError
from urllib.parse import quote, urlencode
from urllib.request import Request, urlopen


MIGRATED = [
    "hya/hashline", "hya/coding-extras", "hya/network", "hya/plan",
    "hya/workspace-files", "hya/direct-shell", "example/mini-agents",
    "hya/cli-driver-example",
]
READ_COUNT = 2560


def request(url, body=None, method=None):
    args = {} if body is None else {
        "data": json.dumps(body).encode(),
        "headers": {"Content-Type": "application/json"},
    }
    try:
        with urlopen(Request(url, method=method, **args), timeout=330) as response:
            return json.load(response)
    except HTTPError as error:
        raise AssertionError(f"{url}: HTTP {error.code} {error.read().decode()}") from error


def chunk(delta, finish=None):
    return {"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}


def tool_frames(calls, prefix="call"):
    for index, (tool, args) in enumerate(calls):
        yield chunk({"tool_calls": [{
            "index": index, "id": f"{prefix}_{index}", "type": "function",
            "function": {"name": tool, "arguments": json.dumps(args)},
        }]})
    yield chunk({}, "tool_calls")


@contextmanager
def model_server(script, responses=None):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            if self.path == "/network":
                data = b"network service response"
                media = "text/plain"
            elif self.path == "/v1/models":
                data = b'{"object":"list","data":[{"id":"model","object":"model"}]}'
                media = "application/json"
            else:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", media)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            try:
                result = responses(self.path, body) if responses and self.path.startswith("/v1/responses") else script(body)
                if isinstance(result, dict):
                    data = json.dumps(result).encode()
                    media = "application/json"
                else:
                    data = "".join(f"data: {json.dumps(frame)}\n\n" for frame in result)
                    data = (data + "data: [DONE]\n\n").encode()
                    media = "text/event-stream"
            except BaseException as error:
                self.server.errors.append(error)
                self.send_error(400, "model script assertion failed")
                return
            self.send_response(200)
            self.send_header("Content-Type", media)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.errors = []
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", server.errors
        finally:
            server.shutdown()
            thread.join()
            if server.errors:
                raise server.errors[0]


@contextmanager
def host_server(hya, env, workdir, log):
    with log.open("w+") as stderr:
        with subprocess.Popen(
            [hya, "--bundles", "full", "--yolo", "--model", "fake/model", "server", "run", "--bind", "127.0.0.1:0"],
            env=env, cwd=workdir, stdout=subprocess.PIPE, stderr=stderr,
        ) as server:
            try:
                with selectors.DefaultSelector() as selector:
                    selector.register(server.stdout, selectors.EVENT_READ)
                    assert selector.select(30), "Hya server startup timed out"
                    line = server.stdout.readline().decode().strip()
                prefix = "hya server listening on "
                assert line.startswith(prefix), line
                yield line.removeprefix(prefix)
            except BaseException:
                stderr.seek(0)
                print(stderr.read())
                raise
            finally:
                if server.poll() is None:
                    server.terminate()
                    try:
                        server.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        server.kill()
                        server.wait()


def test(hya, dist, count):
    inventory = [
        row for file in dist.glob("inventory-*.json") for row in json.loads(file.read_text())
    ]
    archives = {row["id"]: dist / row["filename"] for row in inventory}
    assert Counter(row["runtime_kind"] == "native" for row in inventory) == {True: 19, False: 12}

    with tempfile.TemporaryDirectory(prefix="hya-native-v3-") as scratch:
        root = Path(scratch)
        workdir = root / "project"
        workdir.mkdir()
        cfg = root / "config" / "hya"
        cfg.mkdir(parents=True)
        (root / "home").mkdir()
        env = os.environ.copy()
        for key in ("HYA_HOME", "HYA_MODEL", "HYA_PROFILE", "HYA_CONFIG", "HYA_BUILTIN_BUNDLES"):
            env.pop(key, None)
        env.update(
            HOME=str(root / "home"),
            XDG_CONFIG_HOME=str(cfg.parent),
            XDG_DATA_HOME=str(root / "data"),
            XDG_STATE_HOME=str(root / "state"),
            XDG_CACHE_HOME=str(root / "cache"),
            HYA_DISABLE_LOCAL_DISCOVERY="1",
            HYA_DISABLE_MODELS_FETCH="1",
        )

        def cli(*args):
            proc = subprocess.run([hya, *args], cwd=workdir, env=env, text=True,
                                  capture_output=True, timeout=90)
            assert proc.returncode == 0, (args, proc.stdout, proc.stderr)
            return proc.stdout

        (cfg / "permissions.toml").write_text(
            f'schema_version = 1\ndefault_mode = "danger"\n[projects.{json.dumps(str(workdir))}]\ntrust = "all"\n'
        )
        for bundle in [*MIGRATED, "hya/provider-openai", "hya/core-agents"]:
            result = cli("bundle", "install", "-y", str(archives[bundle]))
            assert f"installed {bundle} " in result, result
        assert cli("example-echo", "--text", "bound to v3", "--times", "2", "--loud") == "BOUND TO V3\nBOUND TO V3\n"
        assert cli("example-status", "--name", "v3") == "v3: ok\n"
        print("Installed eight v3 bundles. CLI driver and Global CLI endpoint passed.", flush=True)

        def lines_for(index):
            return [f"line-{line}" for line in range(1, 13)] + [f"needle-{index}"]

        def write_lines(index, lines):
            (workdir / f"read-{index}.txt").write_text("\n".join(lines) + "\n")

        for index in range(count):
            write_lines(index, lines_for(index))

        rounds = Counter()
        read_outputs = {}
        cases = {
            "hashline batch", "plan visibility", "plan approval", "network fetch",
            "network disabled", "normalize write", "project changes", "mini task", "mini child",
        }

        def script(body):
            messages = body["messages"]
            prompts = [message.get("content") for message in messages if message["role"] == "user"]
            case = next((prompt for prompt in prompts if isinstance(prompt, str) and prompt in cases), None)
            if case is None:
                return [chunk({"role": "assistant", "content": "test title"}, "stop")]
            names = {tool["function"]["name"] for tool in body.get("tools", [])}
            rounds[case] += 1
            step = rounds[case]
            def done(text):
                return [chunk({"role": "assistant", "content": text}, "stop")]

            if case == "plan visibility":
                assert "read" in names and "plan_exit" not in names, names
                return done("plan visibility passed")
            if case == "network disabled":
                assert "read" in names and names.isdisjoint({"webfetch", "websearch"}), names
                return done("network disabled")
            if case == "mini child":
                return done("mini child ran")
            if case != "hashline batch":
                calls = {
                    "plan approval": ("plan_exit", {}),
                    "network fetch": ("webfetch", {"url": f"{model}/network", "format": "text"}),
                    "normalize write": ("write", {"path": "normalize.fmt", "content": "original\n"}),
                    "project changes": ("project_activity", {"limit": 1}),
                    "mini task": ("task", {"agent": "hya-plan", "description": "Test child", "prompt": "mini child"}),
                }
                name, args = calls[case]
                assert name in names, (case, names)
                if step == 1:
                    system = json.dumps([message["content"] for message in messages if message["role"] == "system"])
                    assert "<available_references>" in system and "Reference API" in system, system
                    return tool_frames([(name, args)])
                text = [message["content"] for message in messages if message["role"] == "tool"][-1]
                result = json.loads(text) if isinstance(text, str) and text.startswith("{") else {"output": text}
                if case == "plan approval":
                    assert "User approved switching to build agent" in result["output"], result
                elif case == "network fetch":
                    assert result["output"] == "network service response", result
                elif case == "normalize write":
                    assert (workdir / "normalize.fmt").read_text() == "formatted\n"
                elif case == "project changes":
                    assert len(result.get("files", [])) == 1, result
                    assert result["files"][0]["path"].endswith("/normalize.fmt"), result
                elif case == "mini task":
                    assert result["output_text"] == "mini child ran" and result["child_session_id"], result
                return done(f"{case} passed")
            assert {"read", "write", "edit", "grep", "bash", "skill"} <= names, names
            if step == 1:
                return tool_frames([("read", {"path": f"read-{i}.txt"}) for i in range(count)])
            outputs = [message for message in messages if message["role"] == "tool"]
            if step == 2:
                assert len(outputs) == count, (len(outputs), count)
                edits = []
                for output in outputs:
                    text = output["content"]
                    if isinstance(text, str) and text.startswith("{"):
                        text = json.loads(text).get("output", text)
                    stale = re.search(r"(?m)^\s*(3#[A-Z0-9]{2}):line-3$", text)
                    fresh = re.search(r"(?m)^\s*(13#[A-Z0-9]{2}):needle-(\d+)$", text)
                    assert stale and fresh, text[:500]
                    index = int(fresh[2])
                    read_outputs[index] = stale[1]
                    lines = lines_for(index)
                    lines[1] = "outside change"
                    write_lines(index, lines)
                    edits.append(("edit", {
                        "path": f"read-{index}.txt",
                        "edits": [
                            {"op": "replace", "pos": stale[1], "lines": ["line-3"]},
                            {"op": "replace", "pos": fresh[1], "lines": [f"changed-{index}"]},
                        ],
                    }))
                assert len(read_outputs) == count, len(read_outputs)
                return tool_frames(edits, prefix="edit")
            edit_outputs = [row for row in outputs if row["tool_call_id"].startswith("edit_")]
            assert len(edit_outputs) == count, len(edit_outputs)
            for index, row in enumerate(edit_outputs):
                assert "Recovered stale anchors" in row["content"], row
                expected = lines_for(index)
                expected[1] = "outside change"
                expected[-1] = f"changed-{index}"
                assert (workdir / f"read-{index}.txt").read_text() == "\n".join(expected) + "\n", row
            return [chunk({"role": "assistant", "content": "hashline batch passed"}, "stop")]

        bundle_cfg = cfg / "bundles" / "hya"
        bundle_cfg.mkdir(parents=True)
        formatter = root / "formatter.sh"
        formatter.write_text("printf 'formatted\\n' > \"$1\"\n")
        command = json.dumps(["sh", str(formatter), "$FILE"])
        (bundle_cfg / "coding-extras.toml").write_text(
            f'lsp = false\n[formatter.testfmt]\nextensions = [".fmt"]\ncommand = {command}\n'
        )
        (bundle_cfg / "network.toml").write_text('[webfetch]\nallow_private_networks = true\n')
        references = root / "references"
        references.mkdir()
        (bundle_cfg / "workspace-files.toml").write_text(
            f'[references.doc]\npath = {json.dumps(str(references))}\ndescription = "Reference API"\n'
        )

        with model_server(script) as (model, errors):
            (cfg / "config.toml").write_text(
                'schema_version = 3\ndefault_model = "fake/model"\n[tools.code]\nmode = "with_tools"\n'
            )
            (cfg / "models.toml").write_text(
                'schema_version = 1\n[providers.fake]\nkind = "openai-compatible"\n'
                f'base_url = "{model}/v1"\napi_key = "local-test-key"\n'
                '[[providers.fake.models]]\nid = "model"\nlimit = { context = 4000000, output = 64000 }\n'
            )
            (root / "data" / "hya" / "auth.json").write_text(
                '{"fake":{"type":"api","token":"local-test-key"}}\n'
            )
            with host_server(hya, env, workdir, root / "server.log") as base:
                project = request(f"{base}/v2/projects", {"name": "ABI acceptance", "roots": [str(workdir)]})["id"]

                def session(agent=""):
                    body = {"agent": agent, "model": "fake/model", "workdir": str(workdir), "projectId": project}
                    return request(f"{base}/v2/sessions", body)["session"]["id"]

                def run_turn(session_id, payload):
                    turn = request(f"{base}/v2/sessions/{session_id}/turns", payload)["turn"]
                    return wait_turn(session_id, turn)

                def wait_turn(session_id, turn):
                    result = request(f"{base}/v2/sessions/{session_id}/turns/{turn['id']}/wait",
                                     {"timeoutMs": "300000"})
                    assert result["state"] == "TURN_STATE_FINISHED", result
                    return result

                sid = session("")
                run_turn(sid, {"shell": {"command": "printf direct-shell > shell.txt"}})
                assert (workdir / "shell.txt").read_text() == "direct-shell"
                encoded = quote("hya/workspace-files", safe="")
                query = urlencode({"directory": str(workdir), "path": "shell.txt"})
                row = request(f"{base}/v2/bundles/{encoded}/api/fs/read?{query}")
                assert base64.b64decode(row["content"]) == b"direct-shell", row
                print("Direct shell and workspace-files API passed.", flush=True)
                run_turn(session(""), {"prompt": {"text": "hashline batch"}})
                assert rounds["hashline batch"] == 3, rounds
                assert len(read_outputs) == count
                print(f"{count:,} reads in one turn, and {count:,} edits recovering those exact snapshots.", flush=True)

                for case in ["network fetch", "normalize write", "project changes", "mini task"]:
                    sid = session()
                    run_turn(sid, {"prompt": {"text": case}})
                    assert rounds[case] == 2, rounds
                    if case == "normalize write":
                        replay = request(f"{base}/v2/sessions/{sid}/events?includeRaw=true")
                        events = [json.loads(line)["event"] for line in replay["rawEnvelopes"]]
                        outputs = [event["output"] for event in events if event["type"] == "tool_result"]
                        # The coding envelope drops internal metadata. Only a
                        # normalization before Write assembles its output can
                        # put the new bytes into its divergence preview.
                        assert len(outputs) == 1, outputs
                        preview = outputs[0]["output"]
                        assert "differs from the content you sent" in preview and "formatted" in preview, outputs
                    print(f"Passed {case}.", flush=True)

                coding = quote("hya/coding-extras", safe="")
                query = urlencode({"directory": str(workdir), "query": "unused"})
                assert request(f"{base}/v2/bundles/{coding}/api/lsp/symbols?{query}") == {"symbols": []}

                sid = session("hya-plan")
                turn = request(f"{base}/v2/sessions/{sid}/turns", {"prompt": {"text": "plan approval"}})["turn"]
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline:
                    pending = request(f"{base}/v2/interactions?session={sid}").get("interactions", [])
                    if pending:
                        break
                    time.sleep(0.025)
                assert len(pending) == 1 and pending[0]["options"] == ["Yes", "No"], pending
                interaction = pending[0]["id"]
                assert request(f"{base}/v2/interactions/{interaction}/respond", {"question": {"answer": "Yes"}})["applied"]
                wait_turn(sid, turn)
                assert rounds["plan approval"] == 2, rounds
                print("Plan approval and LSP Global API passed.", flush=True)
                # A headless entry point has no interactive question handler.
                cli("exec", "--bundles", "full", "--ephemeral", "--yolo", "plan visibility")
                assert rounds["plan visibility"] == 1, rounds
                print("Headless plan visibility passed.", flush=True)
                cli("exec", "--bundles", "full,-network", "--ephemeral", "--yolo", "network disabled")
                assert rounds["network disabled"] == 1, rounds
                assert not errors
                print("Disabling the network bundle removes its tools.", flush=True)

STATEFUL = ["hya/goal", "hya/loop", "hya/workflow", "hya/compaction",
            "hya/session-title", "hya/agent-channels"]


def test_stateful(hya, dist):
    inventory = [
        row for file in dist.glob("inventory-*.json") for row in json.loads(file.read_text())
    ]
    archives = {row["id"]: dist / row["filename"] for row in inventory}
    assert Counter(row["runtime_kind"] == "native" for row in inventory) == {True: 19, False: 12}
    assert all(row["version"] == "0.2.0" for row in inventory if row["id"] in STATEFUL)

    with tempfile.TemporaryDirectory(prefix="hya-stateful-v3-") as scratch:
        root = Path(scratch)
        workdir = root / "project"
        workdir.mkdir()
        cfg = root / "config" / "hya"
        cfg.mkdir(parents=True)
        (root / "home").mkdir()
        env = {key: value for key, value in os.environ.items() if not key.startswith("HYA_")}
        env.update(
            HOME=str(root / "home"),
            XDG_CONFIG_HOME=str(cfg.parent),
            XDG_DATA_HOME=str(root / "data"),
            XDG_STATE_HOME=str(root / "state"),
            XDG_CACHE_HOME=str(root / "cache"),
            HYA_DISABLE_LOCAL_DISCOVERY="1",
            HYA_DISABLE_MODELS_FETCH="1",
            HYA_COMPACTION_KEEP_RECENT="0",
        )

        def cli(*args):
            proc = subprocess.run([hya, *args], cwd=workdir, env=env, text=True,
                                  capture_output=True, timeout=90)
            assert proc.returncode == 0, (args, proc.stdout, proc.stderr)
            return proc.stdout

        (cfg / "permissions.toml").write_text(
            f'schema_version = 1\ndefault_mode = "danger"\n[projects.{json.dumps(str(workdir))}]\ntrust = "all"\n'
        )
        for bundle in [*STATEFUL, "hya/provider-openai", "hya/core-agents", "hya/hashline", "hya/multi-agent"]:
            output = cli("bundle", "install", "-y", str(archives[bundle]))
            assert f"installed {bundle} " in output, output

        (cfg / "config.toml").write_text(
            'schema_version = 3\ndefault_model = "fake/model"\n[tools.code]\nmode = "normal"\n'
        )
        workflows = workdir / ".hya" / "workflows"
        workflows.mkdir(parents=True)
        (workflows / "stateful-check.hya.md").write_text(
            "---\nkind: Workflow\nname: stateful-check\ndescription: Run one worker.\nnodes:\n"
            "  check:\n    agent: hya-task\n    directive: Workflow worker marker\n"
            "---\nflowchart TD\n  check\n"
        )
        mail_footer = "--- [NEW MAIL · answer or acknowledge via dm] --- [mail from scout] keep this result"
        lines = [f"{i:04d}: alpha beta gamma delta {i * 28377}\n" for i in range(2000)]
        lines[499] = mail_footer + "\n"
        (workdir / "large.txt").write_text("".join(lines))
        rounds = Counter()
        revived = {}
        compact_item = {"role": "system", "content": "native compacted context"}

        def responses(path, body):
            assert body["input"], body
            seen_marker = compact_item in body["input"]
            if path == "/v1/responses/compact":
                rounds["native compact"] += 1
                assert "native compaction test prompt" in json.dumps(body["input"])
                return {"output": [compact_item]}
            assert path == "/v1/responses", path
            rounds["native replay"] += int(seen_marker)
            return [
                {"type": "response.output_text.delta", "delta": "Native route turn complete"},
                {"type": "response.completed", "response": {"status": "completed"}},
            ]

        def script(body):
            messages = body["messages"]
            joined = json.dumps(messages)
            def done(text):
                return [chunk({"role": "assistant", "content": text}, "stop")]

            if "## CONDITION" in joined:
                rounds["judge"] += 1
                assert "goal worker complete" in joined, joined
                return done('{"met":true,"reason":"goal evidence"}')
            if "## TRANSCRIPT" in joined and "loop worker" in joined:
                rounds["loop judge"] += 1
                return done('{"score":100,"satisfied":true,"evidence_quality":"verified","critical_gaps":[],"iteration_summary":"loop","reason":"loop evidence"}')
            prompts = [message.get("content", "") for message in messages if message["role"] == "user"]
            if not body.get("tools"):
                if "title test prompt" in prompts:
                    rounds["title"] += 1
                    return done("Stateful title")
                return done("Interactive session")
            if "compaction test prompt" in prompts:
                rounds["compaction"] += 1
                if rounds["compaction"] == 1:
                    return tool_frames([("read", {"path": "large.txt", "offset": 1 + n * 500, "limit": 500}) for n in range(4)])
                overrides = [message["content"] for message in messages if message["role"] == "tool"]
                rounds["overrides"] += int(any("[tool output moved to artifact://" in str(output) and mail_footer in str(output)
                                                for output in overrides))
                return done("spill handled")
            if "send to the archived child" in prompts and not any(message["role"] == "tool" for message in messages):
                return tool_frames([("send", {"channel": revived["handle"], "body": "wake from the v3 mailbox"})])
            if "wake from the v3 mailbox" in joined:
                rounds["revived mail"] += 1
                return done("Archived member received mail")
            if "goal test prompt" in prompts:
                rounds["goal worker"] += 1
                return done("goal worker complete")
            if any(isinstance(prompt, str) and "loop test target" in prompt for prompt in prompts):
                rounds["loop worker"] += 1
                return done("loop worker complete")
            if "Workflow worker marker" in joined:
                rounds["workflow"] += 1
                if not any(message["role"] == "tool" for message in messages):
                    return tool_frames([("send", {"channel": "^parent", "body": "mail from workflow worker"})])
                return done("Workflow worker complete")
            return done("interactive turn complete")

        with model_server(script, responses) as (model, errors):
            (cfg / "models.toml").write_text(
                'schema_version = 1\n[providers.fake]\nkind = "openai-compatible"\n'
                f'base_url = "{model}/v1"\napi_key = "local-test-key"\n'
                '[[providers.fake.models]]\nid = "model"\nlimit = { context = 12000, output = 1024 }\n'
                '[providers.responses]\nkind = "openai-response"\n'
                f'base_url = "{model}/v1"\napi_key = "local-test-key"\n'
                '[[providers.responses.models]]\nid = "model"\nlimit = { context = 12000, output = 1024 }\n'
            )
            (root / "data" / "hya" / "auth.json").write_text(
                json.dumps({key: {"type": "api", "token": "local-test-key"} for key in ("fake", "responses")})
            )

            output = cli("--bundles", "full", "--yolo", "goal", "goal test prompt")
            assert "Achieved" in output and "goal evidence" in output, output
            assert rounds["goal worker"] == rounds["judge"] == 1, rounds
            print("Goal driver reached a verified result through hya goal.", flush=True)

            output = cli("--bundles", "full", "--yolo", "loop", "--target", "loop test target", "--until", "true")
            assert "Achieved" in output and rounds["loop worker"] == 1, (output, rounds)
            print("Loop driver ran a child session and reached its deterministic condition.", flush=True)

            output = cli("--bundles", "full", "--yolo", "workflow", "run", "stateful-check")
            assert "completed" in output and rounds["workflow"] == 2, (output, rounds)
            print("Workflow CLI completed a v2 multi-agent member with v3 mail delivery.", flush=True)

            with host_server(hya, env, workdir, root / "server.log") as base:
                project = request(f"{base}/v2/projects", {"name": "Stateful acceptance", "roots": [str(workdir)]})["id"]

                def session(model="fake/model"):
                    body = {"agent": "hya-main", "model": model, "workdir": str(workdir), "projectId": project}
                    return request(f"{base}/v2/sessions", body)["session"]["id"]

                def turn(sid, prompt):
                    started = request(f"{base}/v2/sessions/{sid}/turns", {"prompt": {"text": prompt}})["turn"]
                    reply = request(f"{base}/v2/sessions/{sid}/turns/{started['id']}/wait", {"timeoutMs": "30000"})
                    assert reply["state"] == "TURN_STATE_FINISHED", reply

                def events(sid):
                    reply = request(f"{base}/v2/sessions/{sid}/events?includeRaw=true")
                    return [json.loads(line)["event"] for line in reply["rawEnvelopes"]]

                def bundle_api(sid, bundle, path, body=None, method=None):
                    return request(f"{base}/v2/sessions/{sid}/bundles/{quote(bundle, safe='')}{path}", body, method)

                titled = session()
                turn(titled, "title test prompt")
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    info = request(f"{base}/v2/sessions/{titled}")
                    if info.get("title") == "Stateful title":
                        break
                    time.sleep(0.05)
                assert info.get("title") == "Stateful title", (info, rounds)
                assert rounds["title"] == 1, rounds
                print("Session-title observed, titled, and persisted an interactive root turn.", flush=True)

                compacted = session()
                turn(compacted, "compaction test prompt")
                log = events(compacted)
                eviction = next((row for row in log if row.get("kind") == "context_evicted"), None)
                assert eviction, (rounds, [(row.get("kind", row["type"])) for row in log])
                notice = next(part["notice"] for part in eviction["payload"]["parts"]
                              if mail_footer in part["notice"])
                artifact = re.search(r"artifact://([^ ]+)", notice)[1]
                assert mail_footer in (workdir / ".hya" / "tool-output" / artifact).read_text(), artifact
                assert rounds["overrides"] == 1, (notice, rounds)
                assert any(row.get("kind") == "context_status" for row in log), log
                print("Compaction spilled the output and preserved its mail footer in the next model request.", flush=True)

                native = session("responses/model")
                turn(native, "native compaction test prompt\n" + "alpha beta gamma delta " * 4000)
                assert rounds["native compact"] == rounds["native replay"] == 1, rounds
                assert any(row["type"] == "context_compacted" and row["strategy"] == "native"
                           for row in events(native)), events(native)
                print("Compaction called the active route's native compact endpoint and replayed the result.", flush=True)

                root_session = session()
                supervisor = "hya/multi-agent"
                activity = bundle_api(root_session, supervisor, "/members/root-activity", {})["id"]
                revived.update(bundle_api(root_session, supervisor, "/members/spawn", {"agent": "hya-task", "label": "revival"}))
                child, handle = revived["session"], revived["handle"]
                bundle_api(root_session, supervisor, f"/members/{child}/activate", {"directive": "Revival setup"})
                assert bundle_api(child, supervisor, "/archive", {})["handle"] == handle
                turn(root_session, "send to the archived child")
                roster = bundle_api(root_session, supervisor, "/members")
                assert handle in {row["handle"] for row in roster["roster"]}, roster
                assert handle not in {row["handle"] for row in roster["archived"]}, roster
                log = events(root_session)
                restart = next(i for i, row in enumerate(log) if row.get("kind") == "agent_restarted")
                mail = [i for i, row in enumerate(log) if row.get("kind") == "mail_sent"
                        and row["payload"]["body"] == "wake from the v3 mailbox"]
                assert len(mail) == 1 and restart < mail[0], log
                inbox = bundle_api(child, "hya/agent-channels", "/inbox")
                assert inbox["handle"] == handle and inbox["total"] == 2, inbox
                bundle_api(root_session, supervisor, f"/members/root-activity/{activity}", method="DELETE")
                print("V3 mail revived a v2 member and the v2 transaction committed the v3 prepared mail.", flush=True)

            assert not errors


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hya", type=Path)
    parser.add_argument("dist", type=Path)
    parser.add_argument("--reads", type=int, default=READ_COUNT)
    parser.add_argument("--stateful", action="store_true")
    args = parser.parse_args()
    if args.stateful:
        test_stateful(str(args.hya.resolve()), args.dist.resolve())
    else:
        test(str(args.hya.resolve()), args.dist.resolve(), args.reads)
