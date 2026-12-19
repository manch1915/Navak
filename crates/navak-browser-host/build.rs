//! Embeds the Windows resources of the native messaging host.

include!("../../assets/windows/resources.rs");

fn main() -> Result<(), String> {
    embed(&Resources {
        bin: "navak-browser-host",
        description: "Navak browser extension host",
        manifest: true,
    })
}
