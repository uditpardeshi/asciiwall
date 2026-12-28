// Embeds app.manifest and app.ico in the Windows executable.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=app.ico");
    println!("cargo:rerun-if-changed=app.rc");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let manifest = dir.join("app.manifest");
    let ico = dir.join("app.ico");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
        let rc_file = out.join("icon.rc");
        let res_file = out.join("icon.res");
        let ico_escaped = ico.display().to_string().replace('\\', "\\\\");
        std::fs::write(&rc_file, format!("1 ICON \"{ico_escaped}\"\n")).unwrap();
        let ok = Command::new("rc.exe")
            .arg("/nologo")
            .arg(format!("/fo{}", res_file.display()))
            .arg(&rc_file)
            .status()
            .expect("rc.exe not found (run inside VsDevCmd)")
            .success();
        assert!(ok, "rc.exe failed");
        println!("cargo:rustc-link-arg-bins={}", res_file.display());
    } else {
        let rc = out.join("app.rc");
        let obj = out.join("app.o");
        let mpath = manifest.display().to_string().replace('\\', "/");
        let ipath = ico.display().to_string().replace('\\', "/");
        std::fs::write(&rc, format!("1 24 \"{mpath}\"\n1 ICON \"{ipath}\"\n")).unwrap();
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
