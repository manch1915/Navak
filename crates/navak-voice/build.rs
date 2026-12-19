//! Embeds the Windows version information and capabilities of the voice helper.

include!("../../assets/windows/resources.rs");

fn main() -> Result<(), String> {
    let description = if cfg!(all(feature = "capture", feature = "whisper")) {
        "Navak local dictation (WASAPI and whisper.cpp)"
    } else {
        "Navak dictation protocol helper"
    };
    embed(&Resources {
        bin: "navak-voice",
        description,
        manifest: true,
    })
}
