//! Run the Windows engine bench example.

#[cfg(windows)]
mod windows;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    windows::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("bench requires the Windows engine and its session creation API");
    std::process::ExitCode::FAILURE
}
