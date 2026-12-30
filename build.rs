fn main() {
    if std::env::var_os("CARGO_FEATURE_DESKTOP").is_none()
        || std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
    {
        return;
    }
    println!("cargo:rerun-if-changed=desktop.manifest");
    println!("cargo:rerun-if-env-changed=WINDRES");
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("desktop.manifest");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    } else {
        let out = std::env::var_os("OUT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_default();
        let rc = out.join("desktop.rc");
        let object = out.join("desktop-resource.o");
        let result = std::fs::write(&rc, "1 24 \"desktop.manifest\"\n").and_then(|()| {
            let tool =
                std::env::var_os("WINDRES").unwrap_or_else(|| "x86_64-w64-mingw32-windres".into());
            let status = std::process::Command::new(tool)
                .arg(&rc)
                .arg("-O")
                .arg("coff")
                .arg(&object)
                .status()?;
            if status.success() {
                Ok(())
            } else {
                Err(std::io::Error::other(status.to_string()))
            }
        });
        if let Err(error) = result {
            panic!("compile Win32 manifest: {error}");
        }
        println!("cargo:rustc-link-arg={}", object.display());
    }
}
