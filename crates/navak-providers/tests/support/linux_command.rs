#![cfg(target_os = "linux")]
pub(crate) fn command(program: std::path::PathBuf) -> std::process::Command {
    std::process::Command::new(program)
}
