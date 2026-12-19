//! Embeds the Windows resources of `navak-app.exe`: icon and version. The
//! manifest comes from GPUI (see `assets/windows/resources.rs`).

include!("../../assets/windows/resources.rs");

fn main() -> Result<(), String> {
    embed(&Resources {
        bin: "navak-app",
        description: "Navak",
        manifest: false,
    })
}
