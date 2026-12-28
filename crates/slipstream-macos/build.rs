fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/window_event.m");
        println!("cargo:rerun-if-changed=src/window_capture.m");
        println!("cargo:rerun-if-changed=src/clipboard.m");
        println!("cargo:rustc-link-lib=framework=ScreenCaptureKit");
        println!("cargo:rustc-link-lib=framework=ImageIO");
        // Without a deployment target cc defaults to the SDK version. That
        // removes the pre-14.2 capture path and makes newer classes required
        // at launch even when the Rust binary advertises an older minimum.
        cc::Build::new()
            .env("MACOSX_DEPLOYMENT_TARGET", "14.0")
            .file("src/window_event.m")
            .file("src/window_capture.m")
            .file("src/clipboard.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("slipstream_window_event");
    }
}
