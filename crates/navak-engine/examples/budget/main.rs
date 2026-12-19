//! Run the Windows engine budget example.

#[cfg(windows)]
mod windows;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    windows::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("budget requires the Windows engine services and Windows process memory counters");
    std::process::ExitCode::FAILURE
}
