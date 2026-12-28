// Embeds app.manifest, app.ico, and Windows VERSIONINFO metadata in the executable.
use std::{env, path::PathBuf, process::Command};

fn version_tuple(ver: &str) -> (u32, u32, u32, u32) {
    let mut parts = ver
        .split('.')
        .map(|s| s.chars().take_while(|c| c.is_ascii_digit()).collect::<String>())
        .map(|s| s.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn rc_contents(ico_path: &str, include_manifest: bool, manifest_path: &str, ver: &str) -> String {
    let (maj, min, pat, rev) = version_tuple(ver);
    let mut s = String::new();
    if include_manifest {
        s.push_str(&format!("1 24 \"{manifest_path}\"\n"));
    }
    s.push_str(&format!("1 ICON \"{ico_path}\"\n\n"));
    s.push_str(&format!(
        "1 VERSIONINFO\n\
         FILEVERSION {maj},{min},{pat},{rev}\n\
         PRODUCTVERSION {maj},{min},{pat},{rev}\n\
         FILEFLAGSMASK 0x3fL\n\
         FILEFLAGS 0x0L\n\
         FILEOS 0x40004L\n\
         FILETYPE 0x1L\n\
         FILESUBTYPE 0x0L\n\
         BEGIN\n\
           BLOCK \"StringFileInfo\"\n\
           BEGIN\n\
             BLOCK \"040904b0\"\n\
             BEGIN\n\
               VALUE \"CompanyName\", \"uditpardeshi\"\n\
               VALUE \"FileDescription\", \"asciiwall - Windows Live Wallpaper\"\n\
               VALUE \"FileVersion\", \"{maj}.{min}.{pat}.{rev}\"\n\
               VALUE \"InternalName\", \"asciiwall\"\n\
               VALUE \"OriginalFilename\", \"asciiwall.exe\"\n\
               VALUE \"ProductName\", \"asciiwall\"\n\
               VALUE \"ProductVersion\", \"{ver}\"\n\
             END\n\
           END\n\
           BLOCK \"VarFileInfo\"\n\
           BEGIN\n\
             VALUE \"Translation\", 0x0409, 1200\n\
           END\n\
         END\n"
    ));
    s
}

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=app.ico");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=Cargo.toml");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let manifest = dir.join("app.manifest");
    let ico = dir.join("app.ico");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let ver = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
        let rc_file = out.join("asciiwall_res.rc");
        let res_file = out.join("asciiwall_res.res");
        let ico_escaped = ico.display().to_string().replace('\\', "\\\\");
        std::fs::write(&rc_file, rc_contents(&ico_escaped, false, "", &ver)).unwrap();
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
        let rc = out.join("asciiwall_res.rc");
        let obj = out.join("asciiwall_res.o");
        let mpath = manifest.display().to_string().replace('\\', "/");
        let ipath = ico.display().to_string().replace('\\', "/");
        std::fs::write(&rc, rc_contents(&ipath, true, &mpath, &ver)).unwrap();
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
