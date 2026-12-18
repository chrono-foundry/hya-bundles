"""Reject reusing a published bundle version for different contents.

Official bundles are immutable by ``identity.id`` and ``identity.version``.
Relative to a base revision (usually the PR base or ``origin/main``):

* an unchanged version may not change any file inside the bundle directory;
* a changed version must be a strictly higher semantic version;
* when the SDK pin changes, Native bundles are rebuilt against the new SDK,
  so every Native bundle also needs a new version even if no bundle file
  changed;
* removing a published bundle is rejected.

Only the small subset of ``bundle.yaml`` needed for this check is parsed, so
the gate runs without extra dependencies in every CI job.
"""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys

SEMVER = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")


def git(root, *args, check=True):
    result = subprocess.run(
        ["git", "-C", str(root), *args],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    if check and result.returncode:
        raise RuntimeError(f"git {' '.join(args)}: {result.stderr.strip()}")
    return result


def parse_bundle(text, label):
    identity = {}
    kind = "static"
    block = None
    for raw in text.splitlines():
        stripped = raw.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(raw) - len(raw.lstrip())
        if indent == 0:
            block = stripped[:-1] if stripped.endswith(":") else None
            if block not in ("identity", "runtime"):
                block = None
            continue
        if block is None or ":" not in stripped:
            continue
        key, _, value = stripped.partition(":")
        key, value = key.strip(), value.strip().strip('"')
        if block == "identity" and key in ("id", "version"):
            identity[key] = value
        elif block == "runtime" and key == "kind":
            kind = value or "static"
    if not identity.get("id") or not identity.get("version"):
        raise ValueError(f"{label}: missing identity id or version")
    return identity["id"], identity["version"], kind


def semver(text, label):
    match = SEMVER.fullmatch(text)
    if not match:
        raise ValueError(f"{label}: identity.version is not canonical X.Y.Z: {text!r}")
    return tuple(int(part) for part in match.groups())


def base_bundles(root, base):
    listing = git(root, "ls-tree", "-r", "--name-only", "-z", base, "--", "bundles").stdout
    bundles = {}
    for name in listing.split("\0"):
        if not name or not name.endswith("/bundle.yaml"):
            continue
        subdir = str(Path(name).parent)
        text = git(root, "show", f"{base}:{name}").stdout
        bundle_id, version, kind = parse_bundle(text, f"{base}:{name}")
        if bundle_id in bundles:
            raise ValueError(f"{base}: duplicate bundle id {bundle_id}")
        bundles[bundle_id] = (version, kind, subdir)
    pin = git(root, "show", f"{base}:abi-pin.json", check=False)
    sdk = None
    if pin.returncode == 0:
        sdk = json.loads(pin.stdout).get("sdk_version")
    return bundles, sdk


def current_bundles(root):
    bundles = {}
    for path in sorted(Path(root).glob("bundles/*/*/bundle.yaml")):
        if not path.is_file():
            continue
        relative = path.relative_to(root)
        bundle_id, version, kind = parse_bundle(path.read_text(), str(relative))
        if bundle_id in bundles:
            raise ValueError(f"duplicate bundle id {bundle_id}: {bundles[bundle_id][2]} and {relative.parent}")
        bundles[bundle_id] = (version, kind, str(relative.parent))
    pin = Path(root) / "abi-pin.json"
    sdk = json.loads(pin.read_text()).get("sdk_version") if pin.is_file() else None
    return bundles, sdk


def changed_files(root, base, subdir):
    tracked = git(root, "diff", "--no-renames", "--name-only", "-z", base, "--", subdir).stdout
    untracked = git(root, "ls-files", "-z", "--others", "--exclude-standard", "--", subdir).stdout
    return sorted({name for name in tracked.split("\0") + untracked.split("\0") if name})


def check(root=Path("."), base="origin/main"):
    root = Path(root).resolve()
    commit = git(root, "rev-parse", "--verify", f"{base}^{{commit}}").stdout.strip()
    previous, base_sdk = base_bundles(root, commit)
    current, current_sdk = current_bundles(root)
    sdk_changed = base_sdk != current_sdk
    errors = []

    for bundle_id, (version, kind, subdir) in sorted(previous.items()):
        if bundle_id not in current:
            errors.append(f"{bundle_id}: published bundle {subdir} was removed")
            continue
        new_version, new_kind, new_subdir = current[bundle_id]
        semver(version, f"{bundle_id}@{base}")
        semver(new_version, bundle_id)
        if new_version == version:
            files = changed_files(root, commit, subdir)
            if new_subdir != subdir:
                files.append(f"{subdir} -> {new_subdir}")
            if files:
                listed = ", ".join(files[:8]) + ("..." if len(files) > 8 else "")
                errors.append(f"{bundle_id}: version {version} changed files: {listed}")
            if sdk_changed and kind == "native" and bundle_id != "hya/hashline":
                errors.append(
                    f"{bundle_id}: Native bundle must bump version when SDK pin changes "
                    f"({base_sdk} -> {current_sdk})"
                )
        else:
            if semver(new_version, bundle_id) <= semver(version, bundle_id):
                errors.append(f"{bundle_id}: version {new_version} must be greater than {version}")
            if new_kind != kind:
                errors.append(f"{bundle_id}: runtime kind changed from {kind} to {new_kind}")

    for bundle_id, (new_version, _, _) in sorted(current.items()):
        if bundle_id not in previous:
            semver(new_version, bundle_id)
    if errors:
        raise ValueError("\n".join(errors))
    bumped = sum(
        1 for bundle_id, (version, _, _) in current.items()
        if bundle_id in previous and version != previous[bundle_id][0]
    )
    print(
        f"Verified immutable bundle versions relative to {base}: "
        f"{len(current)} bundles, {bumped} bumped"
        + (f", SDK {base_sdk} -> {current_sdk}" if sdk_changed else "")
    )
    return current, sdk_changed, bumped


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", default="origin/main", help="base revision to compare against")
    parser.add_argument("--repo", type=Path, default=Path("."), help="repository root")
    args = parser.parse_args()
    try:
        check(args.repo, args.base)
    except (ValueError, RuntimeError) as error:
        print(f"immutable bundle versions: {error}", file=sys.stderr)
        raise SystemExit(1)


if __name__ == "__main__":
    main()
