//! Synthetic decoder/metric tests and an opt-in measurement using the owner's local files.

mod wav;

const MAX_WORDS: usize = 4096;
const MAX_TEXT: usize = navak_voice::wire::MAX_FRAME_BYTES;

fn words(text: &str) -> Result<Vec<String>, &'static str> {
    if text.len() > MAX_TEXT {
        return Err("text exceeds evaluation limit");
    }
    let words: Vec<_> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(MAX_WORDS + 1)
        .map(str::to_lowercase)
        .collect();
    if words.len() > MAX_WORDS {
        return Err("word count exceeds evaluation limit");
    }
    Ok(words)
}

struct Score {
    reference: usize,
    hypothesis: usize,
    edits: usize,
}

impl Score {
    fn percent(&self) -> f64 {
        self.edits as f64 * 100.0 / self.reference as f64
    }
}

fn score(reference: &[String], hypothesis: &[String]) -> Result<Score, &'static str> {
    if reference.is_empty() {
        return Err("reference contains no words");
    }
    let mut row: Vec<usize> = (0..=hypothesis.len()).collect();
    for (i, expected) in reference.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, heard) in hypothesis.iter().enumerate() {
            let previous = row[j + 1];
            row[j + 1] = (row[j] + 1)
                .min(previous + 1)
                .min(diagonal + usize::from(expected != heard));
            diagonal = previous;
        }
    }
    Ok(Score {
        reference: reference.len(),
        hypothesis: hypothesis.len(),
        edits: row[hypothesis.len()],
    })
}

fn threshold(value: &str) -> Result<f64, &'static str> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or("invalid maximum WER percentage")
}

fn check_working_set(peak: Option<u64>, budget: u64) -> Result<(), &'static str> {
    let bytes = peak.ok_or("peak working set unavailable for the selected budget")?;
    if bytes > budget {
        return Err("peak working set exceeds the selected budget");
    }
    Ok(())
}

#[cfg(all(windows, feature = "whisper"))]
fn peak_working_set() -> Option<u64> {
    let program = std::path::PathBuf::from(std::env::var_os("SystemRoot")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let query = format!(
        "[Diagnostics.Process]::GetProcessById({}).PeakWorkingSet64",
        std::process::id()
    );
    let result = navak_win::spawn::command(program)
        .args(["-NoProfile", "-NonInteractive", "-Command", &query])
        .output()
        .ok()?;
    if !result.status.success() {
        return None;
    }
    std::str::from_utf8(&result.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[cfg(all(target_os = "linux", feature = "whisper"))]
fn peak_working_set() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let entry = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?;
    let kib: u64 = entry.trim().strip_suffix(" kB")?.trim().parse().ok()?;
    kib.checked_mul(1024)
}

#[cfg(all(not(any(windows, target_os = "linux")), feature = "whisper"))]
fn peak_working_set() -> Option<u64> {
    None
}

#[cfg(feature = "whisper")]
fn owner_file(name: &str) -> Result<std::path::PathBuf, &'static str> {
    let path = std::env::var_os(name)
        .map(std::path::PathBuf::from)
        .ok_or("missing evaluation file argument")?;
    if !super::local_path(&path) || !path.is_file() {
        return Err("expected an existing absolute local file");
    }
    Ok(path)
}

#[cfg(feature = "whisper")]
#[test]
#[ignore = "requires the owner's explicitly selected WAV, UTF-8 reference and installed model"]
fn owner_wav_quality() -> Result<(), &'static str> {
    use serde_json::json;
    use std::{ffi::OsStr, fs::File, io::Read, time::Instant};

    let wav = owner_file("NAVAK_VOICE_EVAL_WAV")?;
    let reference = owner_file("NAVAK_VOICE_EVAL_REFERENCE")?;
    let model = owner_file("NAVAK_VOICE_EVAL_MODEL")?;
    let dictionary = std::env::var_os("NAVAK_VOICE_EVAL_DICTIONARY")
        .map(|_| owner_file("NAVAK_VOICE_EVAL_DICTIONARY"))
        .transpose()?;
    let max_wer = std::env::var_os("NAVAK_VOICE_EVAL_MAX_WER_PERCENT")
        .map(|v| threshold(v.to_str().ok_or("invalid maximum WER percentage")?))
        .transpose()?;
    let memory_budget = std::env::var_os("NAVAK_VOICE_EVAL_MAX_WORKING_SET_BYTES")
        .map(|v| {
            v.to_str()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or("invalid working set budget in bytes")
        })
        .transpose()?;
    let require_silero = match std::env::var_os("NAVAK_VOICE_EVAL_REQUIRE_SILERO").as_deref() {
        None => false,
        Some(v) if v == "0" => false,
        Some(v) if v == "1" => true,
        Some(_) => return Err("expected 0 or 1 for the Silero requirement"),
    };
    let spec = navak_voice::MODELS
        .iter()
        .find(|s| model.file_name() == Some(OsStr::new(s.file)))
        .ok_or("unknown evaluation model")?;
    let mut expected = String::new();
    File::open(reference)
        .map_err(|_| "cannot open reference")?
        .take(MAX_TEXT as u64 + 1)
        .read_to_string(&mut expected)
        .map_err(|_| "invalid UTF-8 reference")?;
    let reference = words(&expected)?;
    if reference.is_empty() {
        return Err("reference contains no words");
    }
    let settings = super::Settings {
        spec,
        model,
        dictionary,
    };
    let loading = Instant::now();
    let (pipeline, mut recognizer) =
        super::load_recognition(&settings).map_err(|_| "cannot load model or dictionary")?;
    let load_ms = loading.elapsed().as_millis();
    if require_silero && !recognizer.has_detector() {
        return Err("the selected evaluation requires an installed Silero model");
    }
    let audio = wav::decode(File::open(wav).map_err(|_| "cannot open WAV")?)?;
    let audio_ms =
        audio.samples.len() as u64 * 1000 / u64::from(audio.channels) / u64::from(audio.rate);
    let recognizing = Instant::now();
    let result = pipeline
        .process(audio, &mut recognizer)
        .map_err(|_| "recognition failed")?;
    let recognition_ms = recognizing.elapsed().as_millis();
    let hypothesis = words(result.as_ref().map_or("", |t| t.text.as_str()))?;
    let score = score(&reference, &hypothesis)?;
    let mut report = json!({
        "model_bytes": spec.size,
        "silero_model_bytes": if recognizer.has_detector() { navak_voice::SILERO.size } else { 0 },
        "audio_ms": audio_ms, "model_load_ms": load_ms, "recognition_ms": recognition_ms,
        "reference_words": score.reference, "recognized_words": score.hypothesis,
        "word_edits": score.edits, "wer_percent": score.percent(),
    });
    let peak = peak_working_set();
    if let Some(bytes) = peak {
        report["peak_working_set_bytes"] = json!(bytes);
    }
    if let Some(budget) = memory_budget {
        report["max_working_set_bytes"] = json!(budget);
    }
    if let Some(limit) = max_wer {
        report["max_wer_percent"] = json!(limit);
    }
    println!("{report}");
    if let Some(budget) = memory_budget {
        check_working_set(peak, budget)?;
    }
    if max_wer.is_some_and(|limit| score.percent() > limit) {
        return Err("WER exceeds the selected threshold");
    }
    Ok(())
}

#[test]
fn working_set_at_the_budget_passes_and_missing_or_excess_usage_fails() {
    assert_eq!(check_working_set(Some(10), 10), Ok(()));
    assert!(check_working_set(Some(11), 10).is_err());
    assert!(check_working_set(None, 10).is_err());
}

#[test]
fn russian_punctuation_and_case_preserve_words_and_digits() {
    let reference = words("«Ёж», НАВАК — 42!").unwrap();
    let heard = words("ёж... навак 42").unwrap();
    let score = score(&reference, &heard).unwrap();
    assert_eq!((score.reference, score.hypothesis, score.edits), (3, 3, 0));
    assert_eq!(score.percent(), 0.0);
}

#[test]
fn substitutions_insertions_deletions_and_no_speech_count() {
    let r = words("раз два три").unwrap();
    for (heard, edits) in [
        ("раз пять три", 1),
        ("раз два тут три", 1),
        ("два три", 1),
        ("", 3),
        ("а б в г д е", 6),
    ] {
        assert_eq!(score(&r, &words(heard).unwrap()).unwrap().edits, edits);
    }
    assert!(score(&[], &[]).is_err());
    assert!(words(&"в ".repeat(MAX_WORDS + 1)).is_err());
    assert_eq!(threshold("12.5"), Ok(12.5));
    for invalid in ["NaN", "inf", "-1", "abc"] {
        assert!(threshold(invalid).is_err());
    }
}
