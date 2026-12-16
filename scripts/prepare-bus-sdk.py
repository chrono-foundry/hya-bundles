"""Expose the pinned pre-directory SDK through the common Rust import path.

Only the unpacked build copy is touched. Never modify the SDK archive, its
identity, lockfile, manifest, or the negotiated set of host interfaces.
"""
import json
from pathlib import Path


def prepare(sdk: Path) -> None:
    manifest = json.loads((sdk / "abi-manifest.json").read_bytes())
    layout = manifest.get("sdk_layout", 1)
    facade = sdk / "crates/hya-bus"
    if manifest["abi_major"] != 3 or type(layout) is not int or layout not in (1, 2, 3):
        raise ValueError("Unsupported native SDK")
    if layout == 3:
        if not (facade / "Cargo.toml").is_file() or (facade / "legacy.rs").exists():
            raise ValueError("Layout 3 requires the packaged hya-bus crate")
        return

    # Earlier layouts support BundleAuthor/Router, without directory calls.
    # Isolate this local re-export from the signed SDK's workspace members.
    if not (sdk / "crates/hya-bundle-sdk/Cargo.toml").is_file():
        raise ValueError("Legacy SDK missing hya-bundle-sdk")
    facade.mkdir()
    (facade / "Cargo.toml").write_text(
        """[workspace]

[package]
name = "hya-bus"
version = "0.0.0"
edition = "2021"
publish = false

[lib]
path = "legacy.rs"

[dependencies]
hya-bundle-sdk = { path = "../hya-bundle-sdk" }
"""
    )
    (facade / "legacy.rs").write_text("pub use hya_bundle_sdk::*;\n")


if __name__ == "__main__":
    prepare(Path(".abi-sdk-v3"))
