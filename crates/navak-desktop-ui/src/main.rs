//! Entry point for the native Linux and macOS desktop beta.
use std::process::ExitCode;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod controller;
#[cfg(any(test, target_os = "linux", target_os = "macos"))]
mod events;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn has_smoke_fixture() -> bool {
    use std::path::Path;

    std::env::var_os("NAVAK_CODEX_BIN")
        .is_some_and(|p| Path::new(&p).is_absolute() && Path::new(&p).is_file())
        && std::env::var_os("NAVAK_SMOKE_WORKSPACE")
            .is_some_and(|p| Path::new(&p).is_absolute() && Path::new(&p).is_dir())
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let flag = args.next();
    if args.next().is_some() {
        eprintln!("Usage: navak-desktop [--version | --smoke-offscreen]");
        return ExitCode::from(2);
    }
    if flag.as_deref() == Some(std::ffi::OsStr::new("--version")) {
        println!("navak-desktop {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let smoke = flag.as_deref() == Some(std::ffi::OsStr::new("--smoke-offscreen"));
    if flag.is_some() && !smoke {
        eprintln!("Usage: navak-desktop [--version | --smoke-offscreen]");
        return ExitCode::from(2);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        if smoke && !has_smoke_fixture() {
            eprintln!("The desktop smoke test needs an absolute fixture and a disposable project.");
            return ExitCode::from(2);
        }
        navak_win::unix_window::run(controller::Chat::default(), smoke)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        eprintln!("On Windows, open navak-app.");
        ExitCode::from(2)
    }
}
