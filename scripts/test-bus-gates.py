"""Negative and positive fixtures for the release SDK and driver checks."""
import json
from pathlib import Path
import runpy
import tempfile
import unittest


prepare = runpy.run_path("scripts/prepare-bus-sdk.py")["prepare"]
drivers = runpy.run_path("scripts/test-bus-drivers.py")
check_grants = drivers["check_grants"]
check_case = drivers["check_case"]


class SdkGate(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.sdk = Path(root.name)
        self.facade = self.sdk / "crates/hya-bus"
        author = self.sdk / "crates/hya-bundle-sdk"
        author.mkdir(parents=True)
        (author / "Cargo.toml").touch()

    def write_manifest(self, layout, features):
        (self.sdk / "abi-manifest.json").write_text(json.dumps({
            "abi_major": 3, "sdk_layout": layout, "sdk_features": features,
        }))

    def test_published_layout_three_stays_legacy(self):
        self.write_manifest(3, ["binary_driver"])
        prepare(self.sdk)
        self.assertTrue((self.facade / "legacy.rs").exists())
        with self.assertRaises(ValueError):
            prepare(self.sdk, require_release=True)

    def test_release_needs_the_real_facade_and_feature_list(self):
        needed = ["binary_driver", "bus_attachments"]
        self.write_manifest(4, needed)
        with self.assertRaises(ValueError):
            prepare(self.sdk, require_release=True)
        (self.facade / "src").mkdir(parents=True)
        (self.facade / "src/lib.rs").touch()
        (self.facade / "Cargo.toml").touch()
        prepare(self.sdk, require_release=True)
        self.write_manifest(4, [*needed, "json_driver"])
        prepare(self.sdk, require_release=True)
        for layout, features in [(3, needed), (4, []), (4, ["binary_driver", "json_driver"]),
                                 (4, ["bus_attachments"]), (4, "binary_driver bus_attachments"),
                                 (4, [*needed, {}])]:
            with self.subTest(layout=layout, features=features):
                self.write_manifest(layout, features)
                prepare(self.sdk)
                with self.assertRaises(ValueError):
                    prepare(self.sdk, require_release=True)


class DriverGate(unittest.TestCase):
    def scenario(self, size):
        return {
            "driver": "hya/loop:loop",
            "binary": {"revision": 1, "request_hex": "00" * size, "response_hex": "ff" * size},
            "runs": [{"grant": grant, "expected_stdout": "out", "replies": ["x" * size] * 2}
                     for grant in (True, False, True)],
        }

    def test_requires_distinct_vector_sizes_and_all_grant_transitions(self):
        for large, size in [(False, 4), (True, 25600)]:
            with self.subTest(large=large):
                scenario = self.scenario(size)
                check_case(scenario, large=large)
                with self.assertRaises(ValueError):
                    check_case(scenario, large=not large)
                for key in ("request_hex", "response_hex"):
                    bad = self.scenario(size)
                    bad["binary"][key] = "ff" if large else "ff" * 25600
                    with self.assertRaises(ValueError):
                        check_case(bad, large=large)
                scenario["runs"][2]["replies"][0] = ""
                with self.assertRaises(ValueError):
                    check_case(scenario, large=large)
        scenario = self.scenario(4)
        scenario["runs"][1]["grant"] = True
        with self.assertRaises(ValueError):
            check_case(scenario, large=False)
        for binary in ({}, {"revision": 2}):
            with self.assertRaises(ValueError):
                check_case({**self.scenario(4), "binary": binary}, large=False)

    def test_requires_both_routes_in_order(self):
        scenario = self.scenario(4)
        lines = [
            "running 1 test",
            "binary grant=true revision=1 verified",
            "grant=true loop outcome: out",
            "binary grant=false revision=1 verified",
            "grant=false loop outcome: out",
            "binary grant=true revision=1 verified",
            "grant=true loop outcome: out",
            "test result: ok. 1 passed; 0 failed;",
        ]
        check_grants(scenario, "\n".join(lines))
        for index in range(len(lines)):
            with self.subTest(omitted=index), self.assertRaises(ValueError):
                check_grants(scenario, "\n".join(lines[:index] + lines[index + 1:]))
        with self.assertRaises(ValueError):
            check_grants(scenario, "\n".join(lines).replace("revision=1", "revision=2"))
        with self.assertRaises(ValueError):
            check_grants(scenario, "\n".join(lines).replace("false", "true"))


if __name__ == "__main__":
    unittest.main()
