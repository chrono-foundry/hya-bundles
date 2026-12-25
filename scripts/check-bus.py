"""Audit the complete official inventory after both package builds."""
from collections import Counter
import json
from pathlib import Path
import subprocess
import sys


SYSTEM_MOUNT_KINDS = {
    "tool",
    "hook",
    "api",
    "provider",
    "oauth",
    "uri",
    "driver",
    "reducer",
    "rewriter",
    "post_write",
    "skill",
    "agent",
    "command",
    "events",
}
MOUNT_TOPOLOGIES = {"exclusive", "pipeline", "fan_out"}
MOUNT_MODES = {"pure", "scoped"}
RESERVED_TOOL_MOUNTS = {"hya.tool/todo", "hya.tool/rewrite"}
PROTECTED_TOOL_ALIASES = {"todo", "rewrite", "read"}
MAX_MOUNT_POINT_BYTES = 256


def require(ok, subject, message):
    if not ok:
        raise ValueError(f"{subject}: {message}")


def _is_ascii_alnum(byte):
    return (48 <= byte <= 57) or (65 <= byte <= 90) or (97 <= byte <= 122)


def _is_valid_contract_token(seg):
    if not seg or seg in {".", ".."} or ".." in seg:
        return False
    raw = seg.encode("utf-8")
    if not _is_ascii_alnum(raw[0]):
        return False
    return all(_is_ascii_alnum(b) or b in b"._-" for b in raw)


def _is_valid_contract_namespace(ns):
    return bool(ns) and all(_is_valid_contract_token(seg) for seg in ns.split("/"))


def _is_valid_system_target(target):
    if not target or target.startswith("/") or target.endswith("/"):
        return False
    for seg in target.split("/"):
        if not seg or seg in {".", ".."} or ".." in seg:
            return False
        if not all(_is_ascii_alnum(b) or b in b"._-:" for b in seg.encode("utf-8")):
            return False
    return True


def validate_mount_point(subject, point):
    require(isinstance(point, str), subject, f"invalid mount point {point!r}")
    raw_bytes = point.encode("utf-8")
    require(1 <= len(raw_bytes) <= MAX_MOUNT_POINT_BYTES, subject,
            f"mount point {point!r} must be 1..={MAX_MOUNT_POINT_BYTES} bytes")
    require(not any(b <= 0x20 or b == 0x7F for b in raw_bytes), subject,
            f"mount point {point!r} must not contain whitespace or control characters")
    if point.startswith("hya."):
        rest = point.removeprefix("hya.")
        kind, sep, target = rest.partition("/")
        require(bool(sep), subject,
                f"system mount must have `hya.<kind>/<target>` form: {point!r}")
        require(kind in SYSTEM_MOUNT_KINDS, subject,
                f"unknown system mount kind {kind!r} in {point!r}")
        require(_is_valid_system_target(target), subject,
                f"invalid system mount target in {point!r}")
        return
    require(
        point not in {"hya", "host"}
        and not point.startswith(("hya/", "host/", "host.")),
        subject,
        f"reserved mount prefix in {point!r}",
    )
    namespace, sep, operation = point.rpartition("/")
    require(bool(sep), subject, f"mount point must contain `/`: {point!r}")
    first_seg = namespace.split("/", 1)[0]
    require(
        first_seg not in {"hya", "host"}
        and not first_seg.startswith(("hya.", "host.")),
        subject,
        f"reserved contract namespace prefix in {point!r}",
    )
    require(_is_valid_contract_namespace(namespace), subject,
            f"invalid contract namespace in {point!r}")
    require(_is_valid_contract_token(operation), subject,
            f"invalid contract operation in {point!r}")


def _declared_cli_drivers(items):
    drivers = []
    for item in items or []:
        if isinstance(item, dict):
            if item.get("driver"):
                drivers.append(item["driver"])
            drivers.extend(_declared_cli_drivers(item.get("subcommands")))
    return drivers


def check_mounts(name, bundle, runtime, root=None):
    for key in ("required_interfaces", "optional_interfaces"):
        for iface in runtime.get(key, []):
            require(iface.get("interface_id") != 7, name,
                    f"deprecated ExtensionRegistry (interface_id: 7) forbidden in {key}")
    mounts = bundle.get("mounts")
    require(isinstance(mounts, dict), name, "active bundle must declare explicit mounts")
    require(set(mounts) == {"exports"}, name, "mounts declares only exports")
    exports = mounts.get("exports")
    require(isinstance(exports, list), name, "mounts.exports must be a list")
    exported_points = set()
    for entry in exports:
        require(isinstance(entry, dict), name, "each mounts.exports entry must be a mapping")
        point = entry.get("point")
        validate_mount_point(name, point)
        require(point not in exported_points, name, f"duplicate mount point {point!r}")
        exported_points.add(point)
        require(point not in RESERVED_TOOL_MOUNTS, name, f"reserved kernel tool mount {point!r}")
        require(entry.get("topology") in MOUNT_TOPOLOGIES, name,
                f"invalid mount topology {entry.get('topology')!r} on {point!r}")
        require(entry.get("mode") in MOUNT_MODES, name,
                f"invalid mount mode {entry.get('mode')!r} on {point!r}")

    expected_points = set()
    resources = bundle.get("resources") or {}
    for tool in resources.get("tools") or []:
        canonical = tool["id"]
        aliases = list(tool.get("aliases") or [])
        if root is not None and tool.get("path", "").endswith(".json"):
            descriptor = root / tool["path"]
            if descriptor.is_file():
                meta = json.loads(descriptor.read_bytes())
                canonical = meta.get("name", canonical)
                aliases.extend(meta.get("aliases") or [])
        for alias in aliases:
            alias_name = alias.get("name") if isinstance(alias, dict) else alias
            require(alias_name not in PROTECTED_TOOL_ALIASES, name,
                    f"tool {canonical!r} cannot declare protected alias {alias_name!r}")
        expected_points.add(f"hya.tool/{canonical}")
    for hook in resources.get("hooks") or []:
        expected_points.add(f"hya.hook/{hook['id']}")
    for skill in resources.get("skills") or []:
        expected_points.add(f"hya.skill/{skill['id']}")
    for command in resources.get("commands") or []:
        expected_points.add(f"hya.command/{command['id']}")
    for agent in bundle.get("agents") or []:
        agent_id = agent.get("id")
        if not agent_id and agent.get("path"):
            agent_id = Path(agent["path"]).stem
        if agent_id:
            expected_points.add(f"hya.agent/{agent_id}")
    for schema in bundle.get("schemas") or []:
        scheme = schema.get("scheme") if isinstance(schema, dict) else schema
        if scheme:
            expected_points.add(f"hya.uri/{scheme}")
    for driver in _declared_cli_drivers(bundle.get("cli")):
        expected_points.add(f"hya.driver/{driver}")
    has_apis = bool(bundle.get("apis")) or "apis" in (runtime.get("capabilities") or [])
    if has_apis:
        identity = bundle.get("identity")
        bundle_id = identity.get("id") if isinstance(identity, dict) else None
        bundle_id = bundle_id or name
        service = bundle_id.split("/", 1)[-1]
        if service:
            expected_points.add(f"hya.api/{service}")
    missing = sorted(expected_points - exported_points)
    require(not missing, name, f"explicit mounts.exports missing declared capabilities: {missing}")


def native_authors():
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--format-version=1", "--no-deps", "--locked"]
    )
    authors = set()
    facade = Path(".abi-sdk-v3/crates/hya-bus").resolve()
    for crate in json.loads(metadata)["packages"]:
        path = Path(crate["manifest_path"]).parent
        for dep in crate["dependencies"]:
            if dep["name"] == "hya-bus" and dep["kind"] is None:
                require(dep.get("path") == str(facade), path, "use the prepared hya-bus crate")
                authors.add(path)
            if dep["name"] == "hya-native-v3-wire" and path == Path("crates/hya-bus-transport").resolve():
                continue
            require(dep["name"] not in {"hya-bundle-sdk", "hya-native-v3-wire"},
                    path, f'direct dependency on {dep["name"]}')
    return authors


def check_process(root, runtime):
    require(runtime["mode"] == "process", root, "expected a process entry")
    if runtime["entry"] == "dist/main.mjs":
        # Bun inlines this dependency in the compiled provider.
        entry = root / "src/main.ts"
        adapter = "../../../shared/hya-bus-process/process"
    else:
        entry = root / runtime["entry"]
        adapter = "hya-bus"
        require((root / "hya-bus.ts").read_bytes() ==
                Path("bundles/shared/hya-bus-process/process.ts").read_bytes(),
                root, "run bun bundles/shared/hya-bus-process/sync.ts")
    source = entry.read_text()
    require(adapter in source and "ProcessBus" in source, entry, "missing process adapter")


def main(dist):
    import yaml

    authors = native_authors()
    sdk_version = json.loads(Path("abi-pin.json").read_text())["sdk_version"]
    manifest = json.loads(Path(".abi-sdk-v3/abi-manifest.json").read_text())
    require(manifest.get("sdk_version") == sdk_version, ".abi-sdk-v3",
            f"SDK {manifest.get('sdk_version')!r} != pinned {sdk_version!r}")
    expected = {}
    for path in sorted(Path("bundles").glob("*/*/bundle.yaml")):
        bundle = yaml.safe_load(path.read_bytes())
        root, identity = path.parent, bundle["identity"]
        name = identity["id"]
        if name == "hya/hashline":
            continue  # Temporarily retired; no matching artifact may be shipped.
        require(bundle["schema_version"] == 2 and name not in expected, path, "invalid or duplicate bundle")
        runtime = bundle.get("runtime", {})
        check_mounts(name, bundle, runtime, root=root)
        kind = runtime.get("kind", "static")
        files = [a["path"] for a in bundle.get("assets", [])]
        if kind == "native":
            require(runtime["abi_version"] == 3 and (root / runtime["crate_dir"]).resolve() in authors,
                    name, "native entry must use hya-bus on ABI v3")
        elif kind == "js":
            check_process(root, runtime)
            if runtime["entry"].endswith(".ts"):
                require("hya-bus.ts" in files, name, "missing installed process adapter")
            files.append(runtime["entry"])
        else:
            require(not runtime, name, "unsupported runtime")
        files.extend(r["path"] for group in bundle.get("resources", {}).values() for r in group)
        for agent in bundle.get("agents", []):
            files.extend(agent[key] for key in ("path", "prompt") if key in agent)
        if "tui" in bundle:
            files.append(bundle["tui"]["entry"])
        require(runtime or files, name, "empty declarative bundle")
        for file in files:
            require((root / file).is_file(), name, f"missing {file}")
        expected[name] = (kind, identity["version"], str(root))

    actual = {}
    for inventory in sorted(dist.glob("inventory-*.json")):
        for row in json.loads(inventory.read_bytes()):
            name = row["id"]
            require(name not in actual and (dist / row["filename"]).is_file(),
                    name, "duplicate inventory entry or missing archive")
            if row["runtime_kind"] == "native":
                require(row.get("sdk_version") == sdk_version,
                        name, f"native inventory sdk_version must be {sdk_version}")
            actual[name] = (row["runtime_kind"], row["version"], row["subdir"])
    require(actual == expected, dist, f"inventory differences {actual.items() ^ expected.items()}")
    counts = Counter(kind for kind, _, _ in expected.values())
    require(not any(dist.glob("hya--hashline-*.hyabundle")), dist, "retired Hashline archive")
    require(counts == {"native": 18, "js": 6, "static": 7}, dist, f"unexpected coverage {counts}")
    print(f"Verified {len(actual)} bundles {dict(counts)}")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
