//! Embeds the Windows resources of `navak.exe`: icon, version and manifest.

include!("../../assets/windows/resources.rs");

fn main() -> Result<(), String> {
    embed(&Resources {
        bin: "navak",
        description: "Navak console client",
        manifest: true,
    })
}
