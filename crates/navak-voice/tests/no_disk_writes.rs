//! Audio must never reach the disk: not as a file, not as a temporary file, not in a log.

use std::collections::BTreeSet;
use std::f32::consts::PI;
use std::path::{Path, PathBuf};
use std::time::Instant;

use navak_voice::{
    DEFAULT_IDLE_EXIT, Dictation, EnergyVad, FakeCapture, FakeRecognizer, IdleTimer, Input,
    Outcome, Pipeline, Replacement, Replacements,
};

/// Calls that write, create or copy files. Reading (the dictionary) is allowed.
const WRITE_APIS: &[&str] = &[
    "fs::write",
    "File::create",
    "File::options",
    "OpenOptions",
    "create_dir",
    "fs::copy",
    "fs::rename",
    "io::Write",
    "BufWriter",
    "write_all",
    "temp_dir",
    "tempfile",
    "hound",
    "WavWriter",
    ".write(true)",
    ".append(true)",
    ".truncate(true)",
    ".create(true)",
    ".create_new(true)",
    ".access_mode(",
];

/// The production part of a source file: everything before its unit tests.
fn production_part(text: &str) -> &str {
    text.split("#[cfg(test)]").next().unwrap_or(text)
}

#[test]
fn no_source_file_has_a_write_operation() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut checked = 0;
    for entry in std::fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let production = production_part(&text);
        // The child must write the encoded reply to its inherited stdout pipe.
        // Keep every other write operation, including in the command loop, under this check.
        let production = if path.file_name().is_some_and(|name| name == "main.rs") {
            assert_eq!(production.matches("out.write_all(&frame)?;").count(), 1);
            production.replace("out.write_all(&frame)?;", "")
        } else if path.file_name().is_some_and(|name| name == "device.rs") {
            // Windows needs explicit read-only sharing flags while native VAD reopens its model.
            assert_eq!(
                production
                    .matches("let mut options = File::options();")
                    .count(),
                1
            );
            production
                .replace("let mut options = File::options();", "")
                .replace("OpenOptionsExt", "")
        } else {
            production.to_owned()
        };
        for api in WRITE_APIS {
            assert!(!production.contains(api), "{} uses {api}", path.display());
        }
        checked += 1;
    }
    // Feature-gated backends are scanned too, even though they are not compiled here.
    assert!(checked >= 12, "only {checked} files scanned");
}

fn audio_files(dir: &Path) -> BTreeSet<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return BTreeSet::new();
    };
    entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "wav" | "pcm" | "raw"))
        })
        .collect()
}

fn speech(rate: u32) -> Vec<f32> {
    let mut v = vec![0.0; rate as usize / 4];
    v.extend((0..rate as usize).map(|i| (2.0 * PI * 210.0 * i as f32 / rate as f32).sin() * 0.3));
    v.extend(vec![0.0; rate as usize / 4]);
    v
}

#[test]
fn dictation_leaves_no_audio_files_behind() {
    let watched = [
        std::env::temp_dir(),
        std::env::current_dir().unwrap(),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")),
    ];
    let before: Vec<_> = watched.iter().map(|d| audio_files(d)).collect();

    let t0 = Instant::now();
    let dict = Replacements::new(vec![Replacement {
        from: "навак".into(),
        to: "Navak".into(),
        case_sensitive: false,
    }]);
    let mut d = Dictation::new(
        FakeCapture::new(speech(48_000), 48_000, 1),
        FakeRecognizer::always("открой навак"),
        Pipeline::new(EnergyVad::default(), dict),
        IdleTimer::new(DEFAULT_IDLE_EXIT, t0),
    );
    for _ in 0..3 {
        d.handle(Input::Press, t0).unwrap();
        let out = d.handle(Input::Release, t0).unwrap();
        // The transcript comes back as text for the field; nothing is sent.
        assert!(matches!(out, Outcome::Text(ref t) if t.text == "открой Navak"));
    }
    d.handle(Input::Press, t0).unwrap();
    d.handle(Input::Cancel, t0).unwrap();

    let after: Vec<_> = watched.iter().map(|d| audio_files(d)).collect();
    for ((dir, b), a) in watched.iter().zip(&before).zip(&after) {
        let new: Vec<_> = a.difference(b).collect();
        assert!(
            new.is_empty(),
            "new audio files in {}: {new:?}",
            dir.display()
        );
    }
}
