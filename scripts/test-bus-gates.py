"""Negative and positive fixtures for the release SDK and driver checks."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest


prepare = runpy.run_path("scripts/prepare-bus-sdk.py")["prepare"]
drivers = runpy.run_path("scripts/test-bus-drivers.py")
check_runs = drivers["check_runs"]
check_case = drivers["check_case"]
release = runpy.run_path("scripts/sdk-release.py")
immutable = runpy.run_path("scripts/check-immutable-versions.py")["check"]
check_bus = runpy.run_path("scripts/check-bus.py")
validate_mount_point = check_bus["validate_mount_point"]
check_mounts = check_bus["check_mounts"]
TARGET = "x86_64-unknown-linux-gnu"
VERSION = "1.0.0"


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def add_bytes(tar, name, data, mode=0o644):
    info = tarfile.TarInfo(name)
    payload = data if isinstance(data, bytes) else data.encode()
    info.size = len(payload)
    info.mode = mode
    import io
    tar.addfile(info, io.BytesIO(payload))


def write_tar(path, files):
    with tarfile.open(path, "w:gz") as tar:
        for name, value in files.items():
            if isinstance(value, tuple):
                data, mode = value
            else:
                data, mode = value, 0o644
            add_bytes(tar, name, data, mode)


def native_files(version=VERSION, target=TARGET, layout=4,
                 features=("binary_driver", "json_driver")):
    return {
        "abi-manifest.json": json.dumps({
            "abi_major": 3, "sdk_layout": layout, "sdk_features": list(features),
            "sdk_version": version, "target": target,
        }),
        "Cargo.lock.abi": f'version = 3\n\n[[package]]\nname = "hya-bus"\nversion = "{version}"\n',
        "crates/hya-bus/Cargo.toml": f'[package]\nname = "hya-bus"\nversion = "{version}"\n',
        "crates/hya-bus/src/lib.rs": "pub fn hya_v3_entry() {}\n",
        "crates/hya-bundle-sdk/Cargo.toml":
            f'[package]\nname = "hya-bundle-sdk"\nversion = "{version}"\n',
    }


def tools_files(target=TARGET):
    files = {
        "hya": ("#!/bin/sh\necho hya\n", 0o755),
        "xtask": ("#!/bin/sh\necho xtask\n", 0o755),
    }
    if target == "x86_64-unknown-linux-gnu":
        files["hya-app-tests"] = ("#!/bin/sh\necho hya-app-tests\n", 0o755)
        files["examples/libtest_v3_host_peer.so"] = b"\x7fELF-fixture"
    return files


def tui_files(version=VERSION, manifest=True):
    files = {
        "package.json": '{"name": "@hya/tui-sdk"}\n',
        "bun.lock": "{}\n",
        "src/index.ts": "export {};\n",
    }
    if manifest:
        files["sdk-manifest.json"] = json.dumps({"sdk_version": version, "component": "tui"})
    return files


class SdkGate(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.root = Path(root.name)
        self.sdk = self.root / "sdk"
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
        self.assertIn('version = "4.0.0"', (self.facade / "Cargo.toml").read_text())
        # Compatibility shim is idempotent and never satisfies release.
        before = (self.facade / "Cargo.toml").read_text()
        prepare(self.sdk)
        self.assertEqual((self.facade / "Cargo.toml").read_text(), before)
        with self.assertRaises(ValueError):
            prepare(self.sdk, require_release=True)

    def test_experimental_layout_three_with_facade_stays_out_of_releases(self):
        self.write_manifest(3, ["binary_driver", "json_driver"])
        (self.facade / "src").mkdir(parents=True)
        (self.facade / "src/lib.rs").touch()
        (self.facade / "Cargo.toml").touch()
        prepare(self.sdk)
        self.assertFalse((self.facade / "legacy.rs").exists())
        with self.assertRaises(ValueError):
            prepare(self.sdk, require_release=True)

    def test_release_needs_the_real_facade_and_feature_list(self):
        needed = [
            "binary_driver",
            "json_driver",
            "bus_attachments",
            "unified_mounts",
            "invoke_next",
            "bus_streams",
            "scoped_bus",
        ]
        self.write_manifest(4, needed)
        with self.assertRaises(ValueError):
            prepare(self.sdk, require_release=True)
        (self.facade / "src").mkdir(parents=True)
        (self.facade / "src/lib.rs").touch()
        (self.facade / "Cargo.toml").touch()
        prepare(self.sdk, require_release=True)
        for layout, features in [(3, needed), (4, []), (4, ["binary_driver", "json_driver"]),
                                 (4, ["binary_driver", "json_driver", "bus_attachments"]),
                                 (4, [f for f in needed if f != "unified_mounts"]),
                                 (4, [f for f in needed if f != "scoped_bus"]),
                                 (4, " ".join(needed)),
                                 (4, [*needed, {}])]:
            with self.subTest(layout=layout, features=features):
                self.write_manifest(layout, features)
                prepare(self.sdk)
                with self.assertRaises(ValueError):
                    prepare(self.sdk, require_release=True)


class ReleaseFixture(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.root = Path(root.name)
        self.dist = self.root / "release"
        self.dist.mkdir()
        self.cosign = self.root / "cosign"
        self.cosign.write_text(
            "#!/usr/bin/env python3\n"
            "import hashlib, json, sys\n"
            "args = sys.argv[1:]\n"
            "assert args and args[0] == 'verify-blob', args\n"
            "opts, paths, i = {}, [], 1\n"
            "while i < len(args):\n"
            "    if args[i].startswith('--'):\n"
            "        opts[args[i]] = args[i + 1]; i += 2\n"
            "    else:\n"
            "        paths.append(args[i]); i += 1\n"
            "try:\n"
            "    data = json.load(open(opts['--bundle']))\n"
            "    digest = hashlib.sha256(open(paths[0], 'rb').read()).hexdigest()\n"
            "    ok = (data.get('identity') == opts['--certificate-identity']\n"
            "          and data.get('issuer') == opts['--certificate-oidc-issuer']\n"
            "          and data.get('sha256') == digest)\n"
            "except Exception as error:\n"
            "    print(f'bad bundle: {error}', file=sys.stderr); sys.exit(1)\n"
            "if not ok:\n"
            "    print('signature verification failed', file=sys.stderr); sys.exit(1)\n"
        )
        self.cosign.chmod(0o755)
        self.build()

    def sign(self, path, version=VERSION):
        Path(f"{path}.sigstore.json").write_text(json.dumps({
            "identity": release["identity"](version),
            "issuer": "https://token.actions.githubusercontent.com",
            "sha256": sha256(path),
        }))

    def build(self, version=VERSION, target=TARGET, layout=4, extra_assets=()):
        dist = self.dist
        for old in dist.iterdir():
            old.unlink()
        archives = {
            "native": f"hya-abi-v3-sdk-{version}-{target}.tar.gz",
            "tools": f"hya-sdk-tools-{version}-{target}.tar.gz",
            "tui": f"hya-tui-sdk-{version}.tar.gz",
        }
        rows = []
        write_tar(dist / archives["native"], native_files(version, target, layout))
        write_tar(dist / archives["tools"], tools_files(target))
        write_tar(dist / archives["tui"], tui_files(version))
        for component, filename in archives.items():
            asset_target = "any" if component == "tui" else target
            rows.append({
                "component": component, "target": asset_target,
                "filename": filename, "sha256": sha256(dist / filename),
            })
        rows.extend(extra_assets)
        manifest = {"sdk_version": version, "assets": rows}
        (dist / "sdk-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
        lines = [f"{row['sha256']}  {row['filename']}" for row in rows]
        lines.append(f"{sha256(dist / 'sdk-manifest.json')}  sdk-manifest.json")
        (dist / "SHA256SUMS").write_text("\n".join(lines) + "\n")
        for path in [dist / "SHA256SUMS", dist / "sdk-manifest.json",
                     *(dist / name for name in archives.values())]:
            self.sign(path, version)
        return archives

    def verify(self, target=TARGET, components=("native", "tools", "tui")):
        return release["verify_release"](self.dist, VERSION, target, list(components), str(self.cosign))

    def test_release_asset_names_and_identity(self):
        self.assertEqual(
            release["archive_name"]("native", "1.0.0", TARGET),
            f"hya-abi-v3-sdk-1.0.0-{TARGET}.tar.gz",
        )
        self.assertEqual(
            release["archive_name"]("tools", "1.0.0", TARGET),
            f"hya-sdk-tools-1.0.0-{TARGET}.tar.gz",
        )
        self.assertEqual(release["archive_name"]("tui", "1.0.0", "any"),
                         "hya-tui-sdk-1.0.0.tar.gz")
        self.assertEqual(
            release["identity"]("1.0.0"),
            "https://github.com/chrono-foundry/hya/.github/workflows/release.yml@refs/tags/sdk-v1.0.0",
        )

    def test_checksums_require_exact_sdk_format(self):
        path = self.root / "SHA256SUMS"
        digest = "a" * 64
        path.write_text(f"{digest}  hya-tui-sdk-1.0.0.tar.gz\n")
        self.assertEqual(release["parse_checksums"](path),
                         {"hya-tui-sdk-1.0.0.tar.gz": digest})
        for bad in (f"{digest} hya.tar.gz\n", f"{digest}  dir/hya.tar.gz\n",
                    f"{digest}  a\n{digest}  a\n", "not-a-sum  a\n"):
            with self.subTest(bad=bad):
                path.write_text(bad)
                with self.assertRaises(ValueError):
                    release["parse_checksums"](path)

    def test_verifies_and_installs_signed_release(self):
        self.verify()
        sdk = self.root / "out/sdk"
        tools = self.root / "out/tools"
        tui = self.root / "out/tui"
        assets = {name: self.dist / name for _, _, name in
                  release["requested_assets"](VERSION, TARGET, ["native", "tools", "tui"])}
        release["install_native"](assets[f"hya-abi-v3-sdk-{VERSION}-{TARGET}.tar.gz"],
                                  sdk, VERSION, TARGET)
        release["install_tools"](assets[f"hya-sdk-tools-{VERSION}-{TARGET}.tar.gz"],
                                 tools, VERSION, TARGET)
        release["install_tui"](assets[f"hya-tui-sdk-{VERSION}.tar.gz"], tui, VERSION)
        self.assertEqual((sdk / "Cargo.lock").read_text(), (sdk / "Cargo.lock.abi").read_text())
        self.assertEqual((sdk / "abi-manifest.json").is_file(), True)
        self.assertEqual((tools / "hya").stat().st_mode & 0o111, 0o111)
        self.assertTrue((tools / "hya-app-tests").is_file())
        self.assertTrue((tui / "src/index.ts").is_file())

    def test_missing_signature_is_rejected(self):
        (self.dist / f"hya-abi-v3-sdk-{VERSION}-{TARGET}.tar.gz.sigstore.json").unlink()
        with self.assertRaises(FileNotFoundError):
            self.verify()

    def test_wrong_signature_is_rejected(self):
        path = self.dist / f"hya-tui-sdk-{VERSION}.tar.gz.sigstore.json"
        data = json.loads(path.read_text())
        data["identity"] = release["identity"]("9.9.9")
        path.write_text(json.dumps(data))
        with self.assertRaises(ValueError):
            self.verify()

    def test_tampered_archive_is_rejected(self):
        archive = self.dist / f"hya-sdk-tools-{VERSION}-{TARGET}.tar.gz"
        archive.write_bytes(archive.read_bytes() + b"tamper")
        with self.assertRaises(ValueError):
            self.verify()

    def test_resigned_tamper_disagrees_with_checksums(self):
        archive = self.dist / f"hya-sdk-tools-{VERSION}-{TARGET}.tar.gz"
        archive.write_bytes(archive.read_bytes() + b"tamper")
        self.sign(archive)
        with self.assertRaises(ValueError):
            self.verify()

    def test_manifest_disagreements_are_rejected(self):
        manifest_path = self.dist / "sdk-manifest.json"
        original = json.loads(manifest_path.read_text())
        checksums = self.dist / "SHA256SUMS"

        def resign(manifest):
            previous = sha256(manifest_path)
            manifest_path.write_text(json.dumps(manifest))
            checksums.write_text(checksums.read_text().replace(previous, sha256(manifest_path)))
            self.sign(manifest_path)
            self.sign(checksums)

        for mutate in (
            lambda m: m.update(sdk_version="2.0.0"),
            lambda m: m["assets"][0].update(target="aarch64-apple-darwin"),
            lambda m: m["assets"][0].update(component="tui"),
            lambda m: m["assets"][0].update(sha256="0" * 64),
            lambda m: m.update(assets=m["assets"] + [m["assets"][0]]),
            lambda m: m.update(assets=[m["assets"][0]]),
            lambda m: m["assets"][0].update(filename="../escape.tar.gz"),
        ):
            with self.subTest():
                manifest = json.loads(json.dumps(original))
                mutate(manifest)
                resign(manifest)
                with self.assertRaisesRegex(ValueError, "sdk-manifest.json"):
                    self.verify()

        resign([])
        with self.assertRaisesRegex(ValueError, "must be an object"):
            self.verify()

    def test_native_layout_target_and_crate_identity_are_checked(self):
        bad_cases = {
            "layout": native_files(layout=3),
            "features": native_files(features=("binary_driver",)),
            "target": native_files(target="aarch64-apple-darwin"),
            "version": native_files(version="0.9.0"),
            "crate version": dict(native_files(), **{
                "crates/hya-bundle-sdk/Cargo.toml":
                    '[package]\nname = "hya-bundle-sdk"\nversion = "0.9.0"\n',
            }),
            "missing lock": {k: v for k, v in native_files().items() if k != "Cargo.lock.abi"},
            "missing facade": {k: v for k, v in native_files().items()
                               if k != "crates/hya-bus/src/lib.rs"},
        }
        for label, files in bad_cases.items():
            with self.subTest(label):
                archive = self.root / f"bad-{label.replace(' ', '-')}.tar.gz"
                write_tar(archive, files)
                with self.assertRaises(ValueError):
                    release["install_native"](archive, self.root / f"sdk-{label}", VERSION, TARGET)

    def test_tools_archive_requires_executables_and_host_peer(self):
        apple = 'aarch64-apple-darwin'
        archive = self.root / 'apple-tools.tar.gz'
        files = tools_files()
        write_tar(archive, files)
        with self.assertRaisesRegex(ValueError, 'libtest_v3_host_peer.dylib'):
            release['install_tools'](archive, self.root / 'apple', VERSION, apple)
        files['examples/libtest_v3_host_peer.dylib'] = files.pop('examples/libtest_v3_host_peer.so')
        write_tar(archive, files)
        release['install_tools'](archive, self.root / 'apple', VERSION, apple)
        cases = {
            "missing-xtask": {k: v for k, v in tools_files().items() if k != "xtask"},
            "empty-hya": dict(tools_files(), hya=("", 0o755)),
            "non-executable": dict(tools_files(), xtask=("#!/bin/sh\n", 0o644)),
            "missing-peer": {k: v for k, v in tools_files().items()
                             if k != "examples/libtest_v3_host_peer.so"},
        }
        for label, files in cases.items():
            with self.subTest(label):
                archive = self.root / f"bad-tools-{label}.tar.gz"
                write_tar(archive, files)
                with self.assertRaises(ValueError):
                    release["install_tools"](archive, self.root / f"tools-{label}", VERSION, TARGET)

    def test_tui_requires_its_manifest(self):
        archive = self.root / "bad-tui.tar.gz"
        write_tar(archive, tui_files(manifest=False))
        with self.assertRaises(ValueError):
            release["install_tui"](archive, self.root / "tui-bad", VERSION)

    def test_legacy_packages_link_is_preserved_until_tui_is_ready(self):
        legacy = self.root / "host-packages"
        legacy.mkdir()
        packages = self.root / "packages"
        packages.symlink_to(legacy)
        destination = packages / "hya-tui-sdk"
        archive = self.root / "tui.tar.gz"
        install = release["install_tui"]
        from unittest.mock import patch
        with patch.dict(install.__globals__, ROOT=self.root):
            write_tar(archive, tui_files(manifest=False))
            with self.assertRaisesRegex(ValueError, "missing sdk-manifest"):
                install(archive, destination, VERSION)
            self.assertEqual(packages.readlink(), legacy)
            write_tar(archive, tui_files())
            install(archive, destination, VERSION)
        self.assertFalse(packages.is_symlink())
        self.assertTrue((destination / "src/index.ts").is_file())
        self.assertEqual(list(legacy.iterdir()), [])

    def test_link_tui_overrides_an_installed_sdk_without_nesting(self):
        scripts = self.root / "scripts"
        scripts.mkdir()
        for name in ("link-hya.sh", "sdk-release.py"):
            shutil.copy(Path("scripts", name), scripts)
        installed = self.root / "packages/hya-tui-sdk"
        installed.mkdir(parents=True)
        (installed / "original").touch()
        override = self.root / "override"
        (override / "node_modules").mkdir(parents=True)
        (override / "package.json").write_text("{}")
        for _ in range(2):
            subprocess.run(["bash", scripts / "link-hya.sh"], check=True,
                           env=dict(os.environ, HYA_TUI_SDK=str(override)))
        self.assertTrue(installed.samefile(override))
        self.assertEqual(len(list(installed.parent.glob("*.previous/original"))), 1)

    def test_link_tui_rejects_the_legacy_packages_link_by_default(self):
        scripts = self.root / "scripts"
        scripts.mkdir()
        for name in ("link-hya.sh", "sdk-release.py"):
            shutil.copy(Path("scripts", name), scripts)
        host = self.root / "host/packages"
        (host / "hya-tui-sdk/node_modules").mkdir(parents=True)
        (host / "hya-tui-sdk/package.json").write_text("{}")
        (self.root / "packages").symlink_to(host)
        env = {k: v for k, v in os.environ.items() if k != "HYA_TUI_SDK"}
        result = subprocess.run(["bash", scripts / "link-hya.sh"], env=env,
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("migrate the legacy packages link", result.stderr)

    def test_custom_tui_path_leaves_parent_link_untouched(self):
        custom = self.root / "custom"
        custom.symlink_to(self.root)
        with self.assertRaisesRegex(ValueError, "symlink"):
            release["install_tui"](self.dist / f"hya-tui-sdk-{VERSION}.tar.gz",
                                   custom / "tui", VERSION)
        self.assertTrue(custom.is_symlink())

    def test_unsafe_archives_are_rejected(self):
        for label, files in {
            "traversal": {"../escape": "x"},
            "absolute": {"/absolute": "x"},
        }.items():
            with self.subTest(label):
                archive = self.root / f"unsafe-{label}.tar.gz"
                write_tar(archive, files)
                with self.assertRaises(ValueError):
                    release["safe_extract"](archive, self.root / f"unsafe-{label}")
        archive = self.root / "unsafe-link.tar.gz"
        with tarfile.open(archive, "w:gz") as tar:
            info = tarfile.TarInfo("link")
            info.type = tarfile.SYMTYPE
            info.linkname = "/etc/passwd"
            tar.addfile(info)
        with self.assertRaises(ValueError):
            release["safe_extract"](archive, self.root / "unsafe-link")


class ImmutableVersionGate(unittest.TestCase):
    def git(self, *args):
        env = dict(os.environ, GIT_AUTHOR_NAME="test", GIT_AUTHOR_EMAIL="test@example.com",
                   GIT_COMMITTER_NAME="test", GIT_COMMITTER_EMAIL="test@example.com")
        subprocess.run(["git", *args], cwd=self.repo, env=env, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def write(self, bundle_id, version, kind, content="x"):
        subdir = self.repo / "bundles" / "builtin" / bundle_id
        subdir.mkdir(parents=True, exist_ok=True)
        (subdir / "bundle.yaml").write_text(
            "kind: Bundle\nschema_version: 2\nidentity:\n"
            f"  id: hya/{bundle_id}\n  version: \"{version}\"\n  publisher: hya\n"
            f"runtime:\n  kind: {kind}\n  abi_version: 3\n"
        )
        (subdir / "source.txt").write_text(content)

    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.repo = Path(root.name)
        self.git("init", "-q", "-b", "main")
        (self.repo / "abi-pin.json").write_text('{"sdk_version": "1.0.0"}\n')
        self.write("native", "1.0.0", "native")
        self.write("static", "1.0.0", "static")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "base")

    def test_unchanged_version_with_changed_file_is_rejected(self):
        self.write("native", "1.0.0", "native", content="changed")
        with self.assertRaises(ValueError):
            immutable(self.repo, "main")

    def test_version_bump_allows_changes_and_must_increase(self):
        self.write("native", "1.0.1", "native", content="changed")
        immutable(self.repo, "main")
        self.write("native", "0.9.0", "native", content="changed")
        with self.assertRaises(ValueError):
            immutable(self.repo, "main")

    def test_sdk_pin_change_requires_native_bump(self):
        (self.repo / "abi-pin.json").write_text('{"sdk_version": "1.1.0"}\n')
        with self.assertRaises(ValueError):
            immutable(self.repo, "main")
        self.write("native", "1.0.1", "native")
        immutable(self.repo, "main")
        self.write("static", "1.0.1", "static")
        immutable(self.repo, "main")

    def test_new_bundle_is_allowed_but_removal_is_rejected(self):
        self.write("fresh", "1.0.0", "static")
        immutable(self.repo, "main")
        (self.repo / "bundles/builtin/static/bundle.yaml").unlink()
        with self.assertRaises(ValueError):
            immutable(self.repo, "main")


class DriverGate(unittest.TestCase):
    def scenario(self, size):
        return {
            "driver": "hya/loop:loop",
            "binary": {"revision": 1, "request_hex": "00" * size, "response_hex": "ff" * size},
            "runs": [{"provider": provider, "expected_stdout": "out", "replies": ["x" * size] * 2}
                     for provider in (True, False, True)],
        }

    def test_requires_distinct_vector_sizes_and_all_provider_transitions(self):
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
        scenario["runs"][1]["provider"] = True
        with self.assertRaises(ValueError):
            check_case(scenario, large=False)
        with self.assertRaises(ValueError):
            check_case({**self.scenario(4), "policy": {"rules": []}}, large=False)
        for binary in ({}, {"revision": 2}):
            with self.assertRaises(ValueError):
                check_case({**self.scenario(4), "binary": binary}, large=False)

    def test_requires_both_routes_in_order(self):
        scenario = self.scenario(4)
        lines = [
            "running 1 test",
            "binary provider=true revision=1 verified",
            "provider=true loop outcome: out",
            "binary provider=false revision=1 verified",
            "provider=false loop outcome: out",
            "binary provider=true revision=1 verified",
            "provider=true loop outcome: out",
            "test result: ok. 1 passed; 0 failed;",
        ]
        check_runs(scenario, "\n".join(lines))
        for index in range(len(lines)):
            with self.subTest(omitted=index), self.assertRaises(ValueError):
                check_runs(scenario, "\n".join(lines[:index] + lines[index + 1:]))
        with self.assertRaises(ValueError):
            check_runs(scenario, "\n".join(lines).replace("revision=1", "revision=2"))
        with self.assertRaises(ValueError):
            check_runs(scenario, "\n".join(lines).replace("false", "true"))

    def test_sigstore_fixture_runs_without_a_host_checkout(self):
        self.assertTrue(Path("tests/fixtures/sigstore.rs").is_file())
        text = Path("scripts/test-native-v3.py").read_text()
        self.assertIn('local = Path(__file__).resolve().parents[1] / "tests/fixtures/sigstore.rs"', text)


class MountGate(unittest.TestCase):
    def test_valid_mount_points_match_domain_rules(self):
        for point in (
            "hya.tool/read",
            "hya.hook/tool.execute.after",
            "hya.api/token-summary",
            "hya.driver/hya/loop:loop",
            "acme/op",
            "acme/sub.v1/run-task_2",
            "a/" + "b" * 254,
        ):
            with self.subTest(point=point):
                validate_mount_point("test/bundle", point)

    def test_invalid_mount_points_are_rejected(self):
        for point in (
            "",
            "a/" + "b" * 255,
            "noslash",
            "acme/../op",
            "acme//op",
            "acme/./op",
            "acme/a..b/op",
            "acme/.hidden",
            "acme/op:1",
            "acme/op\n",
            "acme/op\x00",
            "acme/op\t",
            "acme/café",
            "hya/op",
            "host/op",
            "host.tool/op",
            "hya.unknown/read",
            "hya.tool",
            "hya.tool/",
            "hya.tool/.",
            "hya.tool/..",
            "hya.tool/../read",
            "hya.tool/a..b",
            "hya.tool//read",
            "hya.tool/read/",
            "hya.tool/op name",
            "hya.tool/op\n",
            123,
        ):
            with self.subTest(point=point):
                with self.assertRaises(ValueError):
                    validate_mount_point("test/bundle", point)

    def test_canonical_api_mount_uses_identity_id_basename(self):
        base_bundle = {
            "identity": {"id": "acme/foo", "version": "1.0.0", "publisher": "acme"},
            "namespace": "bar",
            "apis": [
                {
                    "id": "status",
                    "method": "GET",
                    "scope": "global",
                    "path": "/status",
                }
            ],
        }
        wrong_bundle = {
            **base_bundle,
            "mounts": {
                "exports": [
                    {"point": "hya.api/bar", "topology": "exclusive", "mode": "scoped"},
                ]
            },
        }
        with self.assertRaisesRegex(ValueError, r"hya\.api/foo"):
            check_mounts("acme/foo", wrong_bundle, {})

        right_bundle = {
            **base_bundle,
            "mounts": {
                "exports": [
                    {"point": "hya.api/foo", "topology": "exclusive", "mode": "scoped"},
                ]
            },
        }
        check_mounts("acme/foo", right_bundle, {})

        cap_bundle = {
            "identity": {"id": "acme/foo", "version": "1.0.0", "publisher": "acme"},
            "namespace": "bar",
            "mounts": {
                "exports": [
                    {"point": "hya.api/bar", "topology": "exclusive", "mode": "scoped"},
                ]
            },
        }
        with self.assertRaisesRegex(ValueError, r"hya\.api/foo"):
            check_mounts("acme/foo", cap_bundle, {"capabilities": ["apis"]})
        cap_bundle["mounts"]["exports"] = [
            {"point": "hya.api/foo", "topology": "exclusive", "mode": "scoped"},
        ]
        check_mounts("acme/foo", cap_bundle, {"capabilities": ["apis"]})


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__])
    if suite.countTestCases() < 15:
        raise SystemExit(f"expected at least 15 release gate tests, found {suite.countTestCases()}")
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(not result.wasSuccessful())
