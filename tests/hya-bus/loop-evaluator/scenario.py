"""Produce test runs and independent byte vectors for the generic host harness."""
import hashlib
import json
from pathlib import Path
import struct
import sys


def text(value):
    data = value.encode()
    return struct.pack("<H", len(data)) + data


def scenario(manifest, target="finish the loop", suffix=""):
    enabled = {
        "provider": True,
        "replies": ["draft" + suffix, "checked" + suffix],
        "expected_stdout": 'Achieved { iterations: 2, reason: "hya/loop:should_stop: verified plan" }',
    }
    disabled = {
        "provider": False,
        "replies": [
            "done",
            '{"score":94,"satisfied":true,"evidence_quality":"verified"}',
        ],
        "expected_stdout": 'Achieved { iterations: 1, reason: "satisfied: score 94" }',
    }
    case = {
        "driver": "hya/loop:loop",
        "args": {"target": target, "budget": 2},
        "runs": [enabled, disabled, enabled],
    }
    if "binary_driver" in manifest.get("sdk_features", []):
        schema = Path("bundles/shared/loop-contract/verifier.json").read_bytes()
        request = text(target) + text("[Assistant] draft" + suffix)
        # Score, satisfied, quality, gap count, one gap, summary and reason.
        response = (
            struct.pack("<BBBH", 45, 0, 1, 1)
            + text("verification") + text("draft received") + text("draft only" + suffix)
        )
        case["binary"] = {
            "schema_sha256": hashlib.sha256(schema).hexdigest(),
            "provider": "test/loop-evaluator",
            "revision": json.loads(schema)["revision"],
            "request_hex": request.hex(),
            "response_hex": response.hex(),
        }
    return case


if __name__ == "__main__":
    manifest = json.loads(Path(".abi-sdk-v3/abi-manifest.json").read_bytes())
    if manifest.get("sdk_layout", 1) < 3 or not Path(".abi-sdk-v3/crates/hya-bus/src/lib.rs").is_file():
        raise SystemExit("Install an SDK with the hya-bus directory before running this test")
    print(json.dumps(scenario(manifest), indent=2))
    # Keep the original vectors runnable against SDKs with inline-only transport.
    if len(sys.argv) == 2:
        path = Path(sys.argv[1])
        if "bus_attachments" in manifest.get("sdk_features", []):
            suffix = ":begin-" + "0123456789abcdef" * 1600 + "-end"
            large = scenario(manifest, "verify the complete loop evidence", suffix)
            path.write_text(json.dumps(large, indent=2) + "\n")
        else:
            path.unlink(missing_ok=True)
