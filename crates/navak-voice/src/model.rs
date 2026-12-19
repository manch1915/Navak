//! Recognition models Navak knows about and where they are kept.
//!
//! The files come from the official whisper.cpp model repository. Size and SHA-256 are taken from
//! the repository's file listing and are checked after download, so a swapped or truncated file is
//! never loaded. Downloading itself happens only on an explicit action of the owner.

use std::path::{Path, PathBuf};

/// One downloadable model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    /// Short name shown in settings.
    pub id: &'static str,
    /// File name inside the models folder.
    pub file: &'static str,
    /// Download address.
    pub url: &'static str,
    /// Exact size in bytes.
    pub size: u64,
    /// Lowercase hex SHA-256 of the file.
    pub sha256: &'static str,
}

/// Known models; the first one is the default.
pub const MODELS: [ModelSpec; 2] = [
    ModelSpec {
        id: "base-q5_1",
        file: "ggml-base-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base-q5_1.bin",
        size: 59_707_625,
        sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
    },
    ModelSpec {
        id: "small-q5_1",
        file: "ggml-small-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin",
        size: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
    },
];

/// Optional speech detector shared by both recognition models.
pub const SILERO: ModelSpec = ModelSpec {
    id: "Silero 5.1.2",
    file: "ggml-silero-v5.1.2.bin",
    url: "https://huggingface.co/ggml-org/whisper-vad/resolve/e5614ed76a5dd4b03fad5068c89efcd2617a9d1e/ggml-silero-v5.1.2.bin",
    size: 885_098,
    sha256: "29940d98d42b91fbd05ce489f3ecf7c72f0a42f027e4875919a28fb4c04ea2cf",
};

/// The models folder, given the data folder (`Paths::data_dir`).
pub fn models_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("models")
}

/// Full path of `model` inside the data folder.
pub fn model_path(data_dir: &Path, model: &ModelSpec) -> PathBuf {
    models_dir(data_dir).join(model.file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_are_well_formed() {
        for m in MODELS {
            assert_eq!(m.sha256.len(), 64, "{}", m.id);
            assert!(m.sha256.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
            assert!(
                m.url
                    .starts_with("https://huggingface.co/ggerganov/whisper.cpp/")
            );
            assert!(m.url.ends_with(m.file));
            assert!(m.size > 0);
        }
        assert_eq!(MODELS[0].id, "base-q5_1");
    }

    #[test]
    fn model_lives_under_data_models() {
        let p = model_path(Path::new("data"), &MODELS[0]);
        assert_eq!(
            p,
            Path::new("data").join("models").join("ggml-base-q5_1.bin")
        );
    }

    #[test]
    fn detector_is_a_shared_resource_outside_the_recognizer_choices() {
        assert_eq!(MODELS.map(|m| m.id), ["base-q5_1", "small-q5_1"]);
        assert!(!MODELS.contains(&SILERO));
        assert_eq!(SILERO.size, 885_098);
        assert_eq!(SILERO.sha256.len(), 64);
        assert!(SILERO.url.ends_with(SILERO.file));
        assert_eq!(
            model_path(Path::new("data"), &SILERO),
            model_path(Path::new("data"), &MODELS[1]).with_file_name(SILERO.file),
        );
    }

    /// The install script must download exactly the model this crate expects.
    #[test]
    fn install_script_matches_the_default_model() {
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/install-voice-toolchain.cmd");
        let text = std::fs::read_to_string(script).unwrap();
        let m = MODELS[0];
        assert!(text.contains(m.url), "url");
        assert!(text.contains(m.sha256), "sha256");
        assert!(text.contains(m.file), "file");
        assert!(text.contains(&m.size.to_string()), "size");
    }
}
