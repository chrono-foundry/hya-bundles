//! The pinned SDK and the candidate have the same crate version. The
//! layout identifies directory support. Optional authoring APIs have their own markers.
use std::error::Error;
use std::fs;

fn main() -> Result<(), Box<dyn Error>> {
    const MANIFEST: &str = "../../../../.abi-sdk-v3/abi-manifest.json";
    println!("cargo:rustc-check-cfg=cfg(hya_bus)");
    println!("cargo:rustc-check-cfg=cfg(hya_binary_driver)");
    println!("cargo:rerun-if-changed={MANIFEST}");
    let sdk: serde_json::Value = serde_json::from_slice(&fs::read(MANIFEST)?)?;
    if sdk["sdk_layout"].as_u64().is_some_and(|layout| layout >= 3) {
        println!("cargo:rustc-cfg=hya_bus");
        if sdk["sdk_features"]
            .as_array()
            .is_some_and(|features| features.iter().any(|feature| feature == "binary_driver"))
        {
            println!("cargo:rustc-cfg=hya_binary_driver");
        }
    }
    Ok(())
}
