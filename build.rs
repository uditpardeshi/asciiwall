// Embeds app.manifest in the Windows executable.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let manifest = dir.join("app.manifest");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    } else {
        let out = PathBuf::from(env::var("OUT_DIR").unwrap());
        let rc = out.join("app.rc");
        let obj = out.join("app.o");
        let path = manifest.display().to_string().replace('\\', "/");
        std::fs::write(&rc, format!("1 24 \"{path}\"\n")).unwrap();
        let ok = Command::new("x86_64-w64-mingw32-windres")
            .arg(&rc)
            .arg(&obj)
            .status()
            .expect("windres not found")
            .success();
        assert!(ok, "windres failed");
        println!("cargo:rustc-link-arg-bins={}", obj.display());
    }
}
