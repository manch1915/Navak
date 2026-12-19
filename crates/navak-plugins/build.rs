//! Embeds resources in the standalone plugin host.
include!("../../assets/windows/resources.rs");

fn main() -> Result<(), String> {
    if std::env::var_os("CARGO_FEATURE_WASMTIME_RUNTIME").is_some() {
        embed(&Resources {
            bin: "navak-plugin-host",
            description: "Navak plugin host",
            manifest: true,
        })?;
    }
    Ok(())
}
