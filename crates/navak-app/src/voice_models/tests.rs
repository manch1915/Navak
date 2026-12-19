use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::download::{Staging, inspect, install};
use super::*;

const SPEC: ModelSpec = ModelSpec {
    id: MODELS[0].id,
    file: "base.bin",
    url: "https://example.invalid/base",
    size: 3,
    sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
};

struct Fixture {
    body: &'static [u8],
    requests: Arc<AtomicUsize>,
    cancel_after_body: Option<watch::Sender<()>>,
}

impl Transport for Fixture {
    fn fetch(
        &self,
        _: ModelSpec,
        sink: &mut Staging<'_>,
        _: &mut watch::Receiver<()>,
    ) -> Result<(), Failure> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        for chunk in self.body.chunks(2) {
            sink.write(chunk)?;
        }
        if let Some(cancel) = &self.cancel_after_body {
            cancel.send_replace(());
        }
        Ok(())
    }
}

impl VoiceModels {
    pub(crate) fn fixture(data: Option<PathBuf>) -> (Self, Arc<AtomicUsize>) {
        let source = Fixture {
            body: b"abc",
            requests: Arc::default(),
            cancel_after_body: None,
        };
        let requests = source.requests.clone();
        let small = ModelSpec {
            id: MODELS[1].id,
            file: "small.bin",
            ..SPEC
        };
        let mut models = Self::new(data, [SPEC, small], Arc::new(source));
        models.detector = ModelSpec {
            id: "detector",
            file: "detector.bin",
            ..SPEC
        };
        (models, requests)
    }
}

fn download(data: &Path, body: &'static [u8], cancelled: bool) -> Result<State, Failure> {
    let (cancel, rx) = watch::channel(());
    let source = Fixture {
        body,
        requests: Arc::default(),
        cancel_after_body: cancelled.then(|| cancel.clone()),
    };
    let (state, _) = watch::channel(State::Downloading(0));
    install(data, SPEC, &source, &state, rx)
}

#[test]
fn exact_file_sizes_use_local_units() {
    assert_eq!(EN.file_size(1), "1 byte");
    assert_eq!(EN.file_size(3), "3 bytes");
    assert_eq!(RU.file_size(1), "1 Б");
    assert_eq!(RU.file_size(3), "3 Б");
}

#[test]
fn short_oversize_and_wrong_hash_leave_no_model_or_staging_files() {
    let data = tempfile::tempdir().unwrap();
    for body in [b"ab".as_slice(), b"abcd", b"bad"] {
        assert_eq!(download(data.path(), body, false), Err(Failure::Integrity));
        assert_eq!(inspect(data.path(), SPEC), Ok(State::Missing));
        assert_eq!(fs::read_dir(data.path().join("models")).unwrap().count(), 0);
    }
}

#[test]
fn a_bad_or_cancelled_replacement_keeps_the_verified_file() {
    let data = tempfile::tempdir().unwrap();
    assert_eq!(download(data.path(), b"abc", false), Ok(State::Installed));
    assert_eq!(
        download(data.path(), b"bad", false),
        Err(Failure::Integrity)
    );
    assert_eq!(download(data.path(), b"abc", true), Err(Failure::Cancelled));
    assert_eq!(inspect(data.path(), SPEC), Ok(State::Installed));
    assert_eq!(fs::read_dir(data.path().join("models")).unwrap().count(), 1);
}

#[test]
fn inspection_checks_the_hash_of_a_same_length_existing_model() {
    let data = tempfile::tempdir().unwrap();
    fs::create_dir(data.path().join("models")).unwrap();
    fs::write(navak_voice::model_path(data.path(), &SPEC), b"bad").unwrap();
    assert_eq!(inspect(data.path(), SPEC), Err(Failure::Integrity));
    assert_eq!(download(data.path(), b"abc", false), Ok(State::Installed));
    assert_eq!(inspect(data.path(), SPEC), Ok(State::Installed));
}
