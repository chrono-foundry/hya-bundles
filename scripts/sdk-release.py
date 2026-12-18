#!/usr/bin/env python3
"""Download, verify and unpack the independently released Hya SDK."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.parse
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
REPO = "chrono-foundry/hya"
WORKFLOW = ".github/workflows/release.yml"
ISSUER = "https://token.actions.githubusercontent.com"
CANONICAL = re.compile(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)")


def canonical_version(text):
    if not isinstance(text, str) or not CANONICAL.fullmatch(text):
        raise ValueError(f"expected canonical SDK X.Y.Z, got {text!r}")
    return text


def pin_version(root=ROOT):
    pin = json.loads((root / "abi-pin.json").read_text())
    if set(pin) != {"sdk_version"}:
        raise ValueError("abi-pin.json must contain only sdk_version")
    return canonical_version(pin["sdk_version"])


def identity(version):
    return f"https://github.com/{REPO}/{WORKFLOW}@refs/tags/sdk-v{version}"


def archive_name(component, version, target):
    if component == "native":
        return f"hya-abi-v3-sdk-{version}-{target}.tar.gz"
    if component == "tools":
        return f"hya-sdk-tools-{version}-{target}.tar.gz"
    if component == "tui":
        return f"hya-tui-sdk-{version}.tar.gz"
    raise ValueError(f"unsupported SDK component {component!r}")


def requested_assets(version, target, components):
    assets = []
    for component in components:
        if component in ("native", "tools"):
            if not target:
                raise ValueError(f"{component} SDK requires a target")
            assets.append((component, target, archive_name(component, version, target)))
        elif component == "tui":
            assets.append((component, "any", archive_name(component, version, "any")))
        else:
            raise ValueError(f"unsupported SDK component {component!r}")
    return assets


def parse_checksums(path):
    entries = {}
    for number, line in enumerate(Path(path).read_text().splitlines(), 1):
        if not line:
            continue
        match = re.fullmatch(r"([0-9a-f]{64})  ([^\s/\\]+)", line)
        if not match:
            raise ValueError(f"{path}:{number}: expected '<sha256>  <name>'")
        digest, name = match.groups()
        if name in entries:
            raise ValueError(f"{path}:{number}: duplicate checksum for {name}")
        entries[name] = digest
    return entries


def sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def verify_signature(path, version, cosign):
    path = Path(path)
    bundle = Path(f"{path}.sigstore.json")
    if not bundle.is_file():
        raise FileNotFoundError(f"missing signature bundle {bundle}")
    command = [
        cosign, "verify-blob", "--bundle", str(bundle),
        "--certificate-identity", identity(version),
        "--certificate-oidc-issuer", ISSUER, str(path),
    ]
    result = subprocess.run(command, capture_output=True, text=True)
    if result.returncode:
        detail = result.stderr.strip() or result.stdout.strip()
        raise ValueError(f"sigstore verification failed for {path.name}: {detail}")


def verify_release(directory, version, target, components, cosign):
    directory = Path(directory)
    assets = requested_assets(version, target, components)
    names = [name for _, _, name in assets]
    metadata = [directory / "SHA256SUMS", directory / "sdk-manifest.json"]
    for path in [*metadata, *(directory / name for name in names)]:
        verify_signature(path, version, cosign)
    sums = parse_checksums(directory / "SHA256SUMS")
    for path in [metadata[1], *(directory / name for name in names)]:
        expected = sums.get(path.name)
        if expected is None:
            raise ValueError(f"SHA256SUMS is missing {path.name}")
        if sha256_file(path) != expected:
            raise ValueError(f"SHA256SUMS digest mismatch for {path.name}")
    manifest = json.loads(metadata[1].read_text())
    if not isinstance(manifest, dict):
        raise ValueError("sdk-manifest.json must be an object")
    if manifest.get("sdk_version") != version:
        raise ValueError(f"sdk-manifest.json is for SDK {manifest.get('sdk_version')!r}, not {version}")
    raw_rows = manifest.get("assets")
    if not isinstance(raw_rows, list):
        raise ValueError("sdk-manifest.json is missing its assets list")
    rows = {}
    for row in raw_rows:
        if not isinstance(row, dict):
            raise ValueError("sdk-manifest.json has a malformed asset row")
        filename = row.get("filename")
        if (not isinstance(filename, str) or not filename or "/" in filename or "\\" in filename
                or filename in (".", "..") or filename in rows):
            raise ValueError(f"sdk-manifest.json has an invalid or duplicate filename {filename!r}")
        if row.get("component") not in ("native", "tools", "client", "tui"):
            raise ValueError(f"sdk-manifest.json has an unknown component for {filename}")
        if not isinstance(row.get("target"), str) or not isinstance(row.get("sha256"), str):
            raise ValueError(f"sdk-manifest.json has an incomplete row for {filename}")
        if not re.fullmatch(r"[0-9a-f]{64}", row["sha256"]):
            raise ValueError(f"sdk-manifest.json has an invalid digest for {filename}")
        rows[filename] = row
    for component, asset_target, name in assets:
        row = rows.get(name)
        if row is None:
            raise ValueError(f"sdk-manifest.json is missing {name}")
        if (row.get("component") != component or row.get("target") != asset_target
                or row.get("sha256") != sums[name]):
            raise ValueError(f"sdk-manifest.json disagrees with {name}")
    return assets


def download_asset(repo, tag, name, directory):
    destination = Path(directory) / name
    url = f"https://github.com/{repo}/releases/download/{urllib.parse.quote(tag)}/{urllib.parse.quote(name)}"
    request = urllib.request.Request(url, headers={"User-Agent": "hya-bundles-bus-sdk"})
    with urllib.request.urlopen(request, timeout=120) as response, destination.open("wb") as stream:
        shutil.copyfileobj(response, stream)


def download_release(version, target, components, directory, repo=REPO):
    directory = Path(directory)
    directory.mkdir(parents=True, exist_ok=True)
    tag = f"sdk-v{version}"
    names = ["SHA256SUMS", "sdk-manifest.json"]
    names.extend(name for _, _, name in requested_assets(version, target, components))
    for name in names:
        for item in (name, f"{name}.sigstore.json"):
            download_asset(repo, tag, item, directory)


def safe_extract(archive, destination):
    destination = Path(destination)
    destination.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive, "r:gz") as tar:
        for member in tar.getmembers():
            relative = Path(member.name)
            if relative.is_absolute() or ".." in relative.parts:
                raise ValueError(f"{archive}: unsafe member {member.name!r}")
            path = destination / relative
            if member.isdir():
                path.mkdir(parents=True, exist_ok=True)
            elif member.isfile():
                path.parent.mkdir(parents=True, exist_ok=True)
                with tar.extractfile(member) as source, path.open("wb") as stream:
                    shutil.copyfileobj(source, stream)
                os.chmod(path, member.mode & 0o777)
            else:
                raise ValueError(f"{archive}: unsupported member {member.name!r}")


def replace_directory(staged, destination):
    destination = Path(destination)
    destination.parent.mkdir(parents=True, exist_ok=True)
    # Preserve the previous installation (including a developer's symlink)
    # until the new one has been fully staged. Never recursively delete --out.
    previous = staged.with_suffix('.previous')
    if destination.is_symlink() or destination.exists():
        destination.rename(previous)
    try:
        staged.rename(destination)
    except OSError:
        if previous.is_symlink() or previous.exists():
            previous.rename(destination)
        raise
    if previous.is_symlink() or previous.exists():
        print(f'Previous SDK preserved at {previous}', file=sys.stderr)


def stage_archive(archive, destination):
    destination = Path(destination)
    if destination.parent.is_symlink():
        raise ValueError(f'{destination.parent}: unlink legacy host checkout symlink before installing SDK')
    destination.parent.mkdir(parents=True, exist_ok=True)
    staged = Path(tempfile.mkdtemp(prefix=".sdk-stage-", dir=destination.parent))
    try:
        safe_extract(archive, staged)
    except BaseException:
        shutil.rmtree(staged, ignore_errors=True)
        raise
    return staged


def crate_version(path):
    text = Path(path).read_text()
    match = re.search(r'^version = "([^"]+)"$', text, re.M)
    if not match:
        raise ValueError(f"{path}: missing package version")
    return match.group(1)


def install_native(archive, destination, version, target):
    staged = stage_archive(archive, destination)
    try:
        manifest = json.loads((staged / "abi-manifest.json").read_text())
        features = manifest.get("sdk_features")
        if (manifest.get("abi_major") != 3 or manifest.get("sdk_layout") != 4
                or manifest.get("sdk_version") != version or manifest.get("target") != target
                or not isinstance(features, list)
                or not {"binary_driver", "json_driver"} <= set(features)):
            raise ValueError(f"{archive}: unexpected native SDK manifest {manifest!r}")
        facade = staged / "crates/hya-bus"
        if not ((facade / "Cargo.toml").is_file() and (facade / "src/lib.rs").is_file()
                and not (facade / "legacy.rs").exists()):
            raise ValueError(f"{archive}: missing packaged hya-bus crate")
        for crate in ("hya-bus", "hya-bundle-sdk"):
            if crate_version(staged / f"crates/{crate}/Cargo.toml") != version:
                raise ValueError(f"{archive}: {crate} version differs from SDK {version}")
        lock = staged / "Cargo.lock.abi"
        if not lock.is_file():
            raise ValueError(f"{archive}: missing Cargo.lock.abi")
        shutil.copyfile(lock, staged / "Cargo.lock")
        destination = Path(destination)
        replace_directory(staged, destination)
    except BaseException:
        shutil.rmtree(staged, ignore_errors=True)
        raise
    if destination.resolve() == (ROOT / ".abi-sdk-v3").resolve():
        shutil.copyfile(destination / "Cargo.lock.abi", ROOT / "Cargo.lock")
    return destination


def install_tools(archive, destination, version, target):
    staged = stage_archive(archive, destination)
    try:
        required = ["hya", "xtask"]
        if target in ("x86_64-unknown-linux-gnu", "aarch64-apple-darwin"):
            suffix = "dylib" if target.endswith("-apple-darwin") else "so"
            required += ["hya-app-tests", f"examples/libtest_v3_host_peer.{suffix}"]
        for name in required:
            path = staged / name
            if not path.is_file() or path.stat().st_size == 0:
                raise ValueError(f"{archive}: missing {name}")
            if not name.startswith("examples/") and not path.stat().st_mode & 0o111:
                raise ValueError(f"{archive}: {name} is not executable")
        replace_directory(staged, destination)
    except BaseException:
        shutil.rmtree(staged, ignore_errors=True)
        raise
    return Path(destination)


def install_tui(archive, destination, version):
    destination = Path(destination)
    # Older checkouts linked the entire packages directory to the host.
    # Stage a replacement next to that link, never in the host checkout.
    migrate = destination == ROOT / "packages/hya-tui-sdk" and destination.parent.is_symlink()
    staged = stage_archive(archive, destination.parent if migrate else destination)
    try:
        if not ((staged / "package.json").is_file() and (staged / "src").is_dir()
                and (staged / "bun.lock").is_file()):
            raise ValueError(f"{archive}: expected package.json, src and bun.lock at the root")
        manifest_path = staged / "sdk-manifest.json"
        if not manifest_path.is_file():
            raise ValueError(f"{archive}: missing sdk-manifest.json")
        manifest = json.loads(manifest_path.read_text())
        if manifest.get("sdk_version") != version or manifest.get("component") != "tui":
            raise ValueError(f"{archive}: unexpected TUI SDK manifest {manifest!r}")
        if migrate:
            parent = Path(tempfile.mkdtemp(prefix=".sdk-stage-", dir=destination.parent.parent))
            try:
                staged.rename(parent / destination.name)
                replace_directory(parent, destination.parent)
            except BaseException:
                shutil.rmtree(parent, ignore_errors=True)
                raise
        else:
            replace_directory(staged, destination)
    except BaseException:
        shutil.rmtree(staged, ignore_errors=True)
        raise
    return Path(destination)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", help="SDK version (default: abi-pin.json)")
    parser.add_argument("--target", help="Rust target triple for native and tools archives")
    parser.add_argument("--components", default="native",
                        help="comma-separated components: native,tools,tui")
    parser.add_argument("--release-dir", type=Path,
                        help="already downloaded release assets; skips network download")
    parser.add_argument("--download-dir", type=Path, default=ROOT / "sdk/release")
    parser.add_argument("--out", type=Path, default=ROOT / ".abi-sdk-v3")
    parser.add_argument("--tools-dir", type=Path, default=ROOT / ".sdk-tools")
    parser.add_argument("--tui-dir", type=Path, default=ROOT / "packages/hya-tui-sdk")
    parser.add_argument("--cosign", default=os.environ.get("COSIGN", "cosign"))
    args = parser.parse_args()
    version = canonical_version(args.version) if args.version else pin_version()
    components = [item for item in args.components.split(",") if item]
    if not components:
        raise ValueError("no SDK components requested")
    target = args.target
    if target is None and any(item in ("native", "tools") for item in components):
        output = subprocess.check_output(["rustc", "-vV"], text=True)
        target = re.search(r"^host: (\S+)$", output, re.M)[1]
    if shutil.which(args.cosign) is None and not Path(args.cosign).is_file():
        raise FileNotFoundError(f"cosign not found: {args.cosign}")
    directory = args.release_dir or args.download_dir
    if args.release_dir is None:
        download_release(version, target, components, directory)
    assets = verify_release(directory, version, target, components, args.cosign)
    installed = []
    for component, asset_target, name in assets:
        archive = directory / name
        if component == "native":
            destination = install_native(archive, args.out, version, target)
        elif component == "tools":
            destination = install_tools(archive, args.tools_dir, version, target)
        else:
            destination = install_tui(archive, args.tui_dir, version)
        installed.append(f"{component}->{destination}")
    print(f"Verified signed Hya SDK {version}: {', '.join(installed)}")


if __name__ == "__main__":
    main()
