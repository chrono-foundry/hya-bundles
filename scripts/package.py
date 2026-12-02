"""Build an artifact inventory alongside the portable or native packages."""
import ctypes
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import sys

import yaml


def run(*args):
    subprocess.run(args, check=True)


def verify_abi_pin(snapshot):
    pin_path = Path("abi-pin.json")
    if not pin_path.is_file() or os.environ.get("HYA_ABI_SKIP_PIN_CHECK") == "1":
        return
    pin = json.loads(pin_path.read_text())
    if snapshot.get("abi_semver") != pin["abi_semver"]:
        raise ValueError(
            f"SDK abi_semver {snapshot.get('abi_semver')!r} != pinned {pin['abi_semver']!r}"
        )
    if snapshot.get("abi_contract_digest") != pin["abi_contract_digest"]:
        raise ValueError(
            f"SDK abi_contract_digest {snapshot.get('abi_contract_digest')!r} "
            f"!= pinned {pin['abi_contract_digest']!r}"
        )


def verify_v2_digest(lib, snapshot, bundle_id):
    symbol = lib.hya_native_abi_v2
    # The ABI export fills caller-owned storage with the 32 byte digest.
    digest = (ctypes.c_ubyte * 32)()
    symbol.argtypes = [ctypes.POINTER(ctypes.c_ubyte)]
    symbol.restype = None
    symbol(digest)
    if bytes(digest).hex() != snapshot["abi_digest"]:
        raise ValueError(f"{bundle_id}: ABI digest differs from the SDK")


def main():
    xtask, mode, dist, *sdk_args = sys.argv[1:]
    dist = Path(dist)
    dist.mkdir(exist_ok=True)
    native = mode == "native"
    snapshot = json.loads(Path(sdk_args[0]).read_text()) if native else None
    if native:
        verify_abi_pin(snapshot)
    target = snapshot["target"] if snapshot else "any"
    libraries = {}
    if native:
        command = ["cargo", "build", "--release", "--lib", "--message-format=json-render-diagnostics"]
        with subprocess.Popen(command, stdout=subprocess.PIPE, text=True) as process:
            for line in process.stdout:
                message = json.loads(line)
                if message["reason"] != "compiler-artifact":
                    continue
                for filename in message["filenames"]:
                    if Path(filename).suffix in (".so", ".dylib"):
                        libraries[Path(message["manifest_path"]).resolve()] = Path(filename)
            if process.wait():
                raise SystemExit(process.returncode)

    records = []
    for manifest in sorted(Path("bundles").glob("*/*/bundle.yaml")):
        bundle = yaml.safe_load(manifest.read_text())
        runtime = bundle.get("runtime", {})
        kind = runtime.get("kind", "static")
        if (kind == "native") != native:
            continue
        identity = bundle["identity"]
        bundle_id = identity["id"]
        filename = f"{bundle_id.replace('/', '--')}-{target}.hyabundle"
        artifact = dist / filename
        if native:
            library = libraries[(manifest.parent / runtime["crate_dir"] / "Cargo.toml").resolve()]
            lib = ctypes.CDLL(str(library))
            abi = runtime["abi_version"]
            if abi == 2:
                verify_v2_digest(lib, snapshot, bundle_id)
            elif abi == 3:
                getattr(lib, "hya_v3_entry")
            else:
                raise ValueError(f"{bundle_id}: unsupported native ABI {abi}")
            run(xtask, "package-native-tool-library", manifest.parent, library, artifact)
        else:
            if hya := os.environ.get("HYA_BIN"):
                run(hya, "bundle", "pack", manifest.parent, artifact)
            else:
                run(xtask, "package-bundle", manifest.parent, artifact)
        if native and abi == 3 and (hya := os.environ.get("HYA_BIN")):
            run(hya, "bundle", "verify", artifact)
        if not native and "abi_version" in runtime:
            raise ValueError(f"{bundle_id}: portable bundles cannot declare a native ABI")
        record = dict(
            id=bundle_id, version=identity["version"],
            summary=bundle.get("description", identity.get("description", "")),
            capabilities=runtime.get("capabilities", []), runtime_kind=kind,
            has_tui="tui" in bundle, requires=bundle.get("requires", []),
            subdir=str(manifest.parent), crate_dir=runtime.get("crate_dir"), filename=filename,
        )
        if native:
            record["abi_version"] = abi
            if abi == 3:
                record.update({key: runtime[key] for key in
                               ("encoding", "required_interfaces", "optional_interfaces")
                               if key in runtime})
        records.append(record)
    expected = 19 if native else 12
    if len(records) != expected:
        raise ValueError(f"expected {expected} {mode} bundles, got {len(records)}")
    (dist / f"inventory-{target}.json").write_text(json.dumps(records, indent=2) + "\n")
    paths = sorted(dist.glob("*.hyabundle")) + sorted(dist.glob("inventory-*.json"))
    with (dist / "SHA256SUMS").open("w") as checksums:
        for path in paths:
            digest = sha256()
            with path.open("rb") as stream:
                for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(chunk)
            checksums.write(f"{digest.hexdigest()}  {path.name}\n")


if __name__ == "__main__":
    main()
