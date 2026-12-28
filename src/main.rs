#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod config;
#[cfg(windows)]
mod desktop;
#[cfg(windows)]
mod direct;
mod pack;
#[cfg(windows)]
mod play;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod updater;

const USAGE: &str = "usage:
  asciiwall                                        (open UI on Windows)
  asciiwall --autostart                            (start hidden in tray and restore last wallpaper)
  asciiwall pack <video> <out.asc> [cols rows fps] (needs ffmpeg on PATH)
  asciiwall play <file.asc>";

#[cfg(windows)]
fn attach_parent_console() {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    #[cfg(windows)]
    match args.as_slice() {
        [] => {
            if let Err(e) = ui::run_app(false) {
                eprintln!("{e}");
                std::process::exit(1);
            }
            return;
        }
        ["--autostart"] => {
            if let Err(e) = ui::run_app(true) {
                eprintln!("{e}");
                std::process::exit(1);
            }
            return;
        }
        _ => {}
    }

    #[cfg(windows)]
    attach_parent_console();

    let result = match args.as_slice() {
        ["pack", input, output] => pack::pack(input, output, 320, 90, 20),
        ["pack", input, output, c, r, f] => match (c.parse(), r.parse(), f.parse()) {
            (Ok(c), Ok(r), Ok(f)) if c > 0 && r > 0 && f > 0 => {
                pack::pack(input, output, c, r, f)
            }
            _ => Err(USAGE.into()),
        },
        #[cfg(windows)]
        ["play", file] => play::play(file),
        #[cfg(windows)]
        ["play-direct", file] => direct::play(file),
        _ => Err(USAGE.into()),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
