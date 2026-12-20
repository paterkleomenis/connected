fn main() {
    // Silence Cargo's unused-dependency lint; see desktop/Cargo.toml.
    #[cfg(target_os = "macos")]
    let _alignment_cell = once_cell::sync::OnceCell::<()>::new();
    #[cfg(target_os = "linux")]
    let _alignment_rng = fastrand::Rng::new();

    let Ok(target_os) = std::env::var("CARGO_CFG_TARGET_OS") else {
        return;
    };
    if target_os != "windows" {
        return;
    }

    // Use an absolute path to ensure windres finds it
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .expect("cargo always sets CARGO_MANIFEST_DIR for build scripts");
    let icon_path = std::path::Path::new(&manifest_dir)
        .join("assets")
        .join("logo.ico");
    println!("cargo::rerun-if-changed={}", icon_path.display());

    let mut res = winres::WindowsResource::new();
    res.set("ProductName", "Connected")
        .set(
            "FileDescription",
            "High-speed, offline, cross-platform ecosystem that bridges the gap between your devices",
        )
        .set("CompanyName", "Connected Team")
        .set("LegalCopyright", "Copyright (c) Connected Team")
        .set("OriginalFilename", "connected-desktop.exe")
        .set("InternalName", "connected-desktop");
    if !icon_path.exists() {
        println!(
            "cargo::warning=Icon not found at {}, continuing without icon",
            icon_path.display()
        );
    } else if let Some(path_str) = icon_path.to_str() {
        res.set_icon(path_str);
    } else {
        println!("cargo::warning=Icon path contains invalid UTF-8, skipping icon embedding");
    }

    // Point to the correct windres tool for cross-compilation
    if std::env::consts::OS == "linux" {
        res.set_toolkit_path("/usr/bin");
        res.set_windres_path("x86_64-w64-mingw32-windres");
    }

    if let Err(e) = res.compile() {
        println!(
            "cargo::warning=Failed to compile Windows resources: {e}. Continuing without them."
        );
    }
}
