//! Embeds the Windows application manifest. Its per-monitor DPI awareness must hold from
//! process start: screens are captured before winit opens a window (which would opt in
//! later), and a DPI-unaware process gets scaled-down coordinates and partial captures.
//!
//! On a Mac, it makes ScreenCaptureKit optional. xcap links it for recordings and HDR pictures,
//! which ShotCraft does not take, and macOS 11 would not start the app, because it does not have it.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("ShotCraft.ShotCraft"))?;
    }
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos") {
        println!("cargo:rustc-link-arg-bins=-Wl,-weak_framework,ScreenCaptureKit");
    }
    println!("cargo:rerun-if-changed=build.rs");
    Ok(())
}
