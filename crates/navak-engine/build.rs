//! Embeds the Windows resources of `navak-engine.exe`: icon, version and manifest.

include!("../../assets/windows/resources.rs");

fn main() -> Result<(), String> {
    embed(&Resources {
        bin: "navak-engine",
        description: "Navak engine",
        manifest: true,
    })
}
