//! The pinned SDK and the candidate have the same crate version. The
//! packaged layout identifies which host interfaces the SDK exposes.
use std::error::Error;
use std::fs;

fn main() -> Result<(), Box<dyn Error>> {
    const MANIFEST: &str = "../../../../.abi-sdk-v3/abi-manifest.json";
    println!("cargo:rustc-check-cfg=cfg(hya_bus)");
    println!("cargo:rerun-if-changed={MANIFEST}");
    let sdk: serde_json::Value = serde_json::from_slice(&fs::read(MANIFEST)?)?;
    if sdk["sdk_layout"].as_u64().is_some_and(|layout| layout >= 3) {
        println!("cargo:rustc-cfg=hya_bus");
    }
    Ok(())
}
