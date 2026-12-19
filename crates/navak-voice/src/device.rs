//! Launch-time settings are supplied by the engine, never by pipe commands.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use navak_voice::wire::ErrorCode;
use navak_voice::{MODELS, ModelSpec};

use crate::service::Session;

#[cfg_attr(
    not(any(test, all(windows, feature = "capture", feature = "whisper"))),
    allow(
        dead_code,
        reason = "the backend-free build validates the same launch contract"
    )
)]
pub(crate) struct Settings {
    spec: &'static ModelSpec,
    model: PathBuf,
    dictionary: Option<PathBuf>,
}

fn local_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return false;
        }
    }
    path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)
}

impl Settings {
    pub(crate) fn parse(mut args: impl Iterator<Item = OsString>) -> Option<Self> {
        if args.next()? != "--stdio-v1" || args.next()? != "--model" {
            return None;
        }
        let id = args.next()?;
        let spec = MODELS.iter().find(|spec| id == spec.id)?;
        if args.next()? != "--model-path" {
            return None;
        }
        let model = PathBuf::from(args.next()?);
        if !local_path(&model) || !model.ends_with(Path::new("models").join(spec.file)) {
            return None;
        }
        let dictionary = match args.next() {
            None => None,
            Some(flag) if flag == "--dictionary-path" => {
                let path = PathBuf::from(args.next()?);
                if !local_path(&path)
                    || !path.ends_with(navak_voice::replacements_path(Path::new("")))
                    || args.next().is_some()
                {
                    return None;
                }
                Some(path)
            }
            _ => return None,
        };
        Some(Self {
            spec,
            model,
            dictionary,
        })
    }
}

#[cfg(not(all(windows, feature = "capture", feature = "whisper")))]
pub(crate) fn open(_settings: &Settings) -> Result<Box<dyn Session>, ErrorCode> {
    Err(ErrorCode::BackendUnavailable)
}

#[cfg(all(windows, feature = "capture", feature = "whisper"))]
pub(crate) fn open(settings: &Settings) -> Result<Box<dyn Session>, ErrorCode> {
    use navak_voice::{CpalCapture, DEFAULT_IDLE_EXIT, Dictation, IdleTimer};
    use std::time::Instant;

    let (pipeline, recognizer) = load_recognition(settings)?;
    Ok(Box::new(Dictation::new(
        CpalCapture::default(),
        recognizer,
        pipeline,
        IdleTimer::new(DEFAULT_IDLE_EXIT, Instant::now()),
    )))
}

#[cfg(all(feature = "whisper", any(test, all(windows, feature = "capture"))))]
fn load_recognition(
    settings: &Settings,
) -> Result<(navak_voice::Pipeline, navak_voice::WhisperRecognizer), ErrorCode> {
    use navak_voice::{EnergyVad, Pipeline, WhisperRecognizer};

    let dictionary = read_dictionary(settings.dictionary.as_deref())?;
    let model = read_model(&settings.model, settings.spec)?;
    // Without a log backend these hooks silence whisper.cpp and GGML diagnostics.
    whisper_rs::install_logging_hooks();
    let mut recognizer =
        WhisperRecognizer::from_buffer(&model, Some("ru")).map_err(|_| ErrorCode::InvalidModel)?;
    drop(model);
    let detector = settings.model.with_file_name(navak_voice::SILERO.file);
    with_verified_detector(&detector, &navak_voice::SILERO, |path| {
        recognizer
            .load_detector(path)
            .map_err(|_| ErrorCode::InvalidDetector)
    })?;
    Ok((Pipeline::new(EnergyVad::default(), dictionary), recognizer))
}

#[cfg(any(test, all(windows, feature = "capture", feature = "whisper")))]
fn read_model(path: &Path, spec: &ModelSpec) -> Result<Vec<u8>, ErrorCode> {
    use std::{fs::File, io::ErrorKind};

    let mut file = File::open(path).map_err(|e| match e.kind() {
        ErrorKind::NotFound => ErrorCode::ModelMissing,
        _ => ErrorCode::InvalidModel,
    })?;
    verified_bytes(&mut file, spec)
}

#[cfg(any(test, all(windows, feature = "capture", feature = "whisper")))]
fn verified_bytes(file: &mut std::fs::File, spec: &ModelSpec) -> Result<Vec<u8>, ErrorCode> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let meta = file.metadata().map_err(|_| ErrorCode::InvalidModel)?;
    if !meta.is_file() || meta.len() != spec.size {
        return Err(ErrorCode::InvalidModel);
    }
    // Hand the native parser exactly the bytes that were verified on this handle.
    let mut bytes = vec![0; spec.size as usize];
    file.read_exact(&mut bytes)
        .map_err(|_| ErrorCode::InvalidModel)?;
    if format!("{:x}", Sha256::digest(&bytes)) != spec.sha256 {
        return Err(ErrorCode::InvalidModel);
    }
    Ok(bytes)
}

#[cfg(all(windows, any(test, all(feature = "capture", feature = "whisper"))))]
fn with_verified_detector(
    path: &Path,
    spec: &ModelSpec,
    load: impl FnOnce(&Path) -> Result<(), ErrorCode>,
) -> Result<(), ErrorCode> {
    use ErrorCode::InvalidDetector;
    use std::{
        fs::{self, File},
        io::ErrorKind,
        os::windows::fs::{MetadataExt, OpenOptionsExt},
    };

    // Without an installed detector, the normal energy-only pipeline needs no extra handles.
    if fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
        return Ok(());
    }
    if !local_path(path) {
        return Err(InvalidDetector);
    }
    const SHARE_READ: u32 = 1;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const REPARSE_POINT: u32 = 0x400;
    let mut options = File::options();
    options
        .read(true)
        .share_mode(SHARE_READ)
        .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS);
    // Native VAD can open only a path. Pin each directory as well as the leaf without write
    // or delete sharing, so none can be redirected, renamed or changed while native code opens it.
    let ancestors: Vec<_> = path.ancestors().collect();
    let mut held = Vec::new();
    for part in ancestors.into_iter().rev().skip(1) {
        let handle = options.open(part).map_err(|_| InvalidDetector)?;
        let meta = handle.metadata().map_err(|_| InvalidDetector)?;
        if meta.file_attributes() & REPARSE_POINT != 0 || (part != path && !meta.is_dir()) {
            return Err(InvalidDetector);
        }
        held.push(handle);
    }
    drop(
        verified_bytes(held.last_mut().ok_or(InvalidDetector)?, spec)
            .map_err(|_| InvalidDetector)?,
    );
    let pinned_path = fs::canonicalize(path).map_err(|_| InvalidDetector)?;
    let result = load(&pinned_path);
    drop(held);
    result
}

#[cfg(any(test, all(windows, feature = "capture", feature = "whisper")))]
fn read_dictionary(path: Option<&Path>) -> Result<navak_voice::Replacements, ErrorCode> {
    use navak_voice::Replacements;
    use std::{
        fs::File,
        io::{ErrorKind, Read},
    };

    const MAX_BYTES: u64 = 64 * 1024;
    let Some(path) = path else {
        return Ok(Replacements::default());
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Replacements::default()),
        Err(_) => return Err(ErrorCode::DictionaryUnavailable),
    };
    let meta = file
        .metadata()
        .map_err(|_| ErrorCode::DictionaryUnavailable)?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Err(ErrorCode::DictionaryUnavailable);
    }
    let mut text = String::new();
    file.take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|_| ErrorCode::DictionaryUnavailable)?;
    if text.len() as u64 > MAX_BYTES {
        return Err(ErrorCode::DictionaryUnavailable);
    }
    Replacements::parse(&text, path).map_err(|_| ErrorCode::DictionaryUnavailable)
}

#[cfg(test)]
#[path = "../tests/quality/mod.rs"]
mod quality;

// On Unix this loader is used only by the owner-selected WAV evaluation. The anonymous file
// contains verified public detector weights; its descriptor binds the native reopen to those bytes.
#[cfg(all(unix, test, feature = "whisper"))]
fn with_verified_detector(
    path: &Path,
    spec: &ModelSpec,
    load: impl FnOnce(&Path) -> Result<(), ErrorCode>,
) -> Result<(), ErrorCode> {
    use std::{io::Write, os::fd::AsRawFd};
    let bytes = match read_model(path, spec) {
        Ok(bytes) => bytes,
        Err(ErrorCode::ModelMissing) => return Ok(()),
        Err(_) => return Err(ErrorCode::InvalidDetector),
    };
    let mut file = tempfile::tempfile().map_err(|_| ErrorCode::InvalidDetector)?;
    file.write_all(&bytes)
        .map_err(|_| ErrorCode::InvalidDetector)?;
    use std::io::Seek;
    file.rewind().map_err(|_| ErrorCode::InvalidDetector)?;
    let directory = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    load(&Path::new(directory).join(file.as_raw_fd().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(model: &Path, dictionary: &Path) -> Vec<OsString> {
        vec![
            "--stdio-v1".into(),
            "--model".into(),
            "base-q5_1".into(),
            "--model-path".into(),
            model.into(),
            "--dictionary-path".into(),
            dictionary.into(),
        ]
    }

    #[test]
    fn command_line_pins_named_local_resources_without_opening_them() {
        let dir = tempfile::tempdir().unwrap();
        let model = navak_voice::model_path(dir.path(), &MODELS[0]);
        let dict = navak_voice::replacements_path(dir.path());
        let good = args(&model, &dict);
        let parsed = Settings::parse(good.clone().into_iter()).unwrap();
        assert_eq!(parsed.spec.id, MODELS[0].id);
        assert_eq!(parsed.model, model);
        assert_eq!(parsed.dictionary.as_deref(), Some(dict.as_path()));
        let mut invalid = good;
        invalid[2] = "other".into();
        assert!(Settings::parse(invalid.into_iter()).is_none());
        assert!(Settings::parse(args(&model, &model).into_iter()).is_none());
        assert!(
            Settings::parse(args(Path::new("models/ggml-base-q5_1.bin"), &dict).into_iter())
                .is_none()
        );
    }

    #[test]
    #[cfg(not(all(windows, feature = "capture", feature = "whisper")))]
    fn build_without_recognizer_reports_backend_unavailable_even_with_no_model() {
        let dir = tempfile::tempdir().unwrap();
        let model = navak_voice::model_path(dir.path(), &MODELS[0]);
        let dict = navak_voice::replacements_path(dir.path());
        let settings = Settings::parse(args(&model, &dict).into_iter()).unwrap();
        assert!(matches!(
            open(&settings),
            Err(ErrorCode::BackendUnavailable)
        ));
    }

    #[test]
    fn model_bytes_are_validated_before_reaching_the_recognizer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture");
        let spec = ModelSpec {
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ..MODELS[0]
        };
        assert_eq!(read_model(&path, &spec), Err(ErrorCode::ModelMissing));
        std::fs::write(&path, b"ab").unwrap();
        assert_eq!(read_model(&path, &spec), Err(ErrorCode::InvalidModel));
        std::fs::write(&path, b"abd").unwrap();
        assert_eq!(read_model(&path, &spec), Err(ErrorCode::InvalidModel));
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(read_model(&path, &spec).unwrap(), b"abc");
    }

    #[test]
    #[cfg(windows)]
    fn detector_is_optional_and_only_verified_pinned_weights_reach_native_loading() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("models");
        std::fs::create_dir(&parent).unwrap();
        let path = parent.join("detector.bin");
        let spec = ModelSpec {
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ..navak_voice::SILERO
        };
        with_verified_detector(&path, &spec, |_| panic!("missing detector reached loader"))
            .unwrap();
        std::fs::write(&path, b"bad").unwrap();
        assert_eq!(
            with_verified_detector(&path, &spec, |_| panic!("corrupt detector reached loader")),
            Err(ErrorCode::InvalidDetector)
        );
        std::fs::write(&path, b"abc").unwrap();
        let mut loaded = false;
        with_verified_detector(&path, &spec, |verified| {
            assert!(std::fs::write(&path, b"bad").is_err());
            assert!(std::fs::rename(&path, parent.join("moved")).is_err());
            assert!(std::fs::rename(&parent, dir.path().join("moved")).is_err());
            assert_eq!(std::fs::read(verified).unwrap(), b"abc");
            loaded = true;
            Ok(())
        })
        .unwrap();
        assert!(loaded);
        std::fs::write(&path, b"bad").unwrap();
    }

    #[test]
    fn missing_dictionary_is_empty_and_oversize_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replacements.toml");
        assert!(read_dictionary(Some(&path)).unwrap().is_empty());
        std::fs::write(&path, vec![b' '; 65_537]).unwrap();
        assert_eq!(
            read_dictionary(Some(&path)),
            Err(ErrorCode::DictionaryUnavailable)
        );
    }
}
