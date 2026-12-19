//! Release keys for update manifests: make a key pair, print its public key, sign `latest.json`.
//!
//! ```text
//! cargo run -p navak-update --example release-key -- generate --out <secret key file>
//! cargo run -p navak-update --example release-key -- public --key-file <secret key file>
//! cargo run -p navak-update --example release-key -- sign (--key-env <VAR> | --key-file <file>) \
//!     --in latest.json --out latest.json.minisig
//! cargo run -p navak-update --example release-key -- verify --public-key <trusted public line> \
//!     --in latest.json --signature latest.json.minisig
//! ```
//!
//! `generate` refuses an existing file and creates the new one readable by the current user
//! only (on Windows the inherited access entries are dropped with `icacls`). It prints only
//! the public key line (the second line of `minisign.pub`) and the key id. The secret key is
//! never printed, and never taken from the command line: `sign` reads it from a file or from
//! an environment variable (in CI, the secret `NAVAK_UPDATE_SIGNING_KEY`).
//!
//! The key file format is described in `key.rs`. The signature is the prehashed (`ED`)
//! minisign signature that `navak_update::verify_manifest` accepts; before it is written,
//! the tool verifies it with the same library the client uses.
//!
//! The tool is an example of `navak-update`: it uses only the crate's dev-dependencies and
//! nothing of it reaches a product build.

mod key;
mod signature_file;

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use key::SecretKey;

const USAGE: &str = "usage:
  release-key generate --out <secret key file>
  release-key public --key-file <secret key file>
  release-key sign (--key-env <VAR> | --key-file <file>) --in <latest.json> --out <latest.json.minisig>
  release-key verify --public-key <trusted public line> --in <latest.json> --signature <latest.json.minisig>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env = |name: &str| std::env::var(name).ok();
    let mut stdout = std::io::stdout().lock();
    match run(&args, &env, &mut stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("release-key: {message}");
            ExitCode::from(2)
        }
    }
}

/// Where the secret key comes from.
enum KeySource {
    File(PathBuf),
    Env(String),
}

/// Runs one command. Errors are fixed texts plus paths and variable names, never key bytes.
fn run(
    args: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    out: &mut dyn Write,
) -> Result<(), String> {
    let Some((command, rest)) = args.split_first() else {
        return Err(USAGE.to_owned());
    };
    let options = parse_options(rest)?;
    match command.as_str() {
        "generate" => {
            options.only(&["--out"])?;
            generate(&options.path("--out")?, out)
        }
        "public" => {
            options.only(&["--key-file"])?;
            let (key, _) = load_key(&KeySource::File(options.path("--key-file")?), env)?;
            print_public(&key, out)
        }
        "sign" => {
            options.only(&["--key-env", "--key-file", "--in", "--out"])?;
            let source = match (options.get("--key-env"), options.get("--key-file")) {
                (Some(name), None) => KeySource::Env(name.to_owned()),
                (None, Some(path)) => KeySource::File(PathBuf::from(path)),
                _ => return Err("sign needs exactly one of --key-env and --key-file".to_owned()),
            };
            let (key, key_file) = load_key(&source, env)?;
            sign(
                &key,
                &options.path("--in")?,
                &options.path("--out")?,
                key_file.as_ref(),
                out,
            )
        }
        "verify" => {
            options.only(&["--public-key", "--in", "--signature"])?;
            let public = options
                .get("--public-key")
                .ok_or_else(|| format!("missing --public-key\n{USAGE}"))?;
            let data = read_limited(
                &options.path("--in")?,
                navak_update::MAX_MANIFEST_BYTES,
                "latest.json",
            )?;
            let signature = read_limited(
                &options.path("--signature")?,
                navak_update::MAX_SIGNATURE_BYTES,
                "a prehashed Ed25519 (ED) .minisig signature",
            )?;
            // The unsigned first comment can contain text in a local encoding.
            // Use the same decoding as Downloader before checking the signed fields.
            verify(public, &data, &String::from_utf8_lossy(&signature))?;
            writeln!(out, "manifest signature verified (prehashed Ed25519, ED)")
                .map_err(|e| e.to_string())
        }
        _ => Err(USAGE.to_owned()),
    }
}

struct Options(Vec<(String, String)>);

impl Options {
    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn path(&self, name: &str) -> Result<PathBuf, String> {
        self.get(name)
            .map(PathBuf::from)
            .ok_or_else(|| format!("missing {name}\n{USAGE}"))
    }

    fn only(&self, allowed: &[&str]) -> Result<(), String> {
        match self.0.iter().find(|(k, _)| !allowed.contains(&k.as_str())) {
            Some((k, _)) => Err(format!("unexpected option {k}\n{USAGE}")),
            None => Ok(()),
        }
    }
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut options = Vec::new();
    let mut iter = args.iter();
    while let Some(name) = iter.next() {
        if !name.starts_with("--") {
            // Never echo it: it might be a key pasted where it does not belong.
            return Err(format!("unexpected argument\n{USAGE}"));
        }
        if options.iter().any(|(k, _)| k == name) {
            return Err(format!("{name} given twice"));
        }
        let value = iter.next().ok_or_else(|| format!("{name} needs a value"))?;
        options.push((name.clone(), value.clone()));
    }
    Ok(Options(options))
}

fn generate(path: &Path, out: &mut dyn Write) -> Result<(), String> {
    let key = SecretKey::generate().map_err(|e| e.to_string())?;
    let mut file = create_private(path)?;
    let written = file
        .write_all(key.to_text().as_bytes())
        .and_then(|()| file.sync_all());
    if let Err(error) = written {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(format!("cannot write {}: {error}", path.display()));
    }
    print_public(&key, out)
}

fn print_public(key: &SecretKey, out: &mut dyn Write) -> Result<(), String> {
    writeln!(out, "{}\nkey id: {}", key.public_base64(), key.key_id_hex())
        .map_err(|e| e.to_string())
}

/// Creates `path`, which must not exist, readable and writable by the current user only.
/// The file is restricted while still empty; on failure it is removed.
fn create_private(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{} already exists; not overwriting a key", path.display())
        } else {
            format!("cannot create {}: {e}", path.display())
        }
    })?;
    if let Err(error) = restrict_to_owner(path) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(format!(
            "cannot restrict access to {}: {error}; nothing was written",
            path.display()
        ));
    }
    Ok(file)
}

/// Drops the inherited access entries and grants full access to the current user alone.
#[cfg(windows)]
fn restrict_to_owner(path: &Path) -> Result<(), String> {
    use std::process::Command;
    let whoami = Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .map_err(|e| format!("whoami: {e}"))?;
    let text = String::from_utf8_lossy(&whoami.stdout);
    let sid = text
        .trim()
        .rsplit(',')
        .next()
        .map(|s| s.trim_matches('"'))
        .filter(|s| {
            s.starts_with("S-1-") && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
        .ok_or("cannot read the current user's SID from whoami")?;
    let status = Command::new("icacls")
        .arg(path)
        .args(["/inheritance:r", "/grant:r"])
        .arg(format!("*{sid}:F"))
        .stdout(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("icacls: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("icacls exited with {status}"))
    }
}

#[cfg(not(windows))]
fn restrict_to_owner(_path: &Path) -> Result<(), String> {
    // The file was created with mode 0600.
    Ok(())
}

fn load_key(
    source: &KeySource,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(SecretKey, Option<signature_file::Input>), String> {
    match source {
        KeySource::File(path) => {
            let input = signature_file::Input::open(path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let mut text = String::new();
            input
                .file()
                .read_to_string(&mut text)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let key =
                SecretKey::from_text(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok((key, Some(input)))
        }
        KeySource::Env(name) => {
            let text = env(name).filter(|t| !t.trim().is_empty()).ok_or_else(|| {
                format!("environment variable {name} is not set, empty or not text")
            })?;
            let key = SecretKey::from_text(&text)
                .map_err(|e| format!("environment variable {name}: {e}"))?;
            Ok((key, None))
        }
    }
}

fn sign(
    key: &SecretKey,
    input: &Path,
    output: &Path,
    key_file: Option<&signature_file::Input>,
    out: &mut dyn Write,
) -> Result<(), String> {
    if output
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("minisig2"))
    {
        return Err(
            "release-key sign writes prehashed Ed25519 (ED). Use a .minisig output file.".into(),
        );
    }
    let manifest = signature_file::Input::open(input)
        .map_err(|e| format!("cannot read {}: {e}", input.display()))?;
    let data = read_from(
        manifest.file(),
        input,
        navak_update::MAX_MANIFEST_BYTES,
        "latest.json",
    )?;
    let file_name = input
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.chars().any(char::is_control))
        .ok_or_else(|| format!("{}: the file name must be plain text", input.display()))?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "the system clock is before 1970".to_owned())?
        .as_secs();
    let signature = key.sign(&data, file_name, timestamp);
    verify(&key.public_base64(), &data, &signature).map_err(|e| format!("self-check: {e}"))?;
    if let Err(error) = signature_file::publish(&manifest, output, key_file, signature.as_bytes()) {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(format!("cannot write {}: {error}", output.display()));
        }
        // A concurrent first writer may already have published a signature for these bytes.
        let existing = read_limited(
            output,
            navak_update::MAX_SIGNATURE_BYTES,
            "detached signature",
        )?;
        verify(
            &key.public_base64(),
            &data,
            &String::from_utf8_lossy(&existing),
        )
        .map_err(|_| {
            format!(
                "a different signature was published into {}",
                output.display()
            )
        })?;
    }
    writeln!(
        out,
        "signed {} with key {} into {}",
        input.display(),
        key.key_id_hex(),
        output.display()
    )
    .map_err(|e| e.to_string())
}

fn read_limited(path: &Path, limit: usize, format: &str) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    read_from(&file, path, limit, format)
}

fn read_from(file: &File, path: &Path, limit: usize, format: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if bytes.len() > limit {
        return Err(format!(
            "{} exceeds the {limit}-byte limit for {format}",
            path.display()
        ));
    }
    Ok(bytes)
}

fn verify(public: &str, data: &[u8], signature: &str) -> Result<(), String> {
    let primary = navak_update::TrustedKey::from_base64(public).map_err(|e| e.to_string())?;
    let keys = navak_update::TrustedKeys {
        primary,
        backup: None,
    };
    navak_update::verify_manifest_signature(data, signature, &keys)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV_NAME: &str = "NAVAK_UPDATE_SIGNING_KEY";

    fn manifest() -> String {
        let sha = "a".repeat(64);
        format!(
            r#"{{"format":1,"version":"9.0.0","channel":"stable","pub_date":"2026-12-01T00:00:00Z","expires":"2099-01-01T00:00:00Z","package":{{"url":"https://example.invalid/p.zip","name":"p.zip","size":10,"sha256":"{sha}"}}}}"#
        )
    }

    fn policy() -> navak_update::UpdatePolicy {
        navak_update::UpdatePolicy {
            current: navak_update::Version::new(0, 1, 0),
            channel: "stable".into(),
            now: SystemTime::now(),
        }
    }

    fn keys(line: &str) -> navak_update::TrustedKeys {
        navak_update::TrustedKeys {
            primary: navak_update::TrustedKey::from_base64(line).unwrap(),
            backup: None,
        }
    }

    /// Runs the tool; returns its output and its error (as `main` would print it).
    fn call(args: &[&str], env: &[(&str, String)]) -> (String, Option<String>) {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let lookup = |name: &str| env.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone());
        let mut out = Vec::new();
        let result = run(&args, &lookup, &mut out);
        (String::from_utf8(out).unwrap(), result.err())
    }

    fn arg(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    /// Every piece of the secret key that must never appear in what the tool prints.
    fn secrets(key_text: &str) -> Vec<String> {
        let line = key_text.lines().nth(1).unwrap().to_owned();
        let blob = key::decode_base64(&line).unwrap();
        // The seed: bytes 62..94 (after the algorithms, the unused parameters and the key id).
        let seed = &blob[62..94];
        let mut pieces = vec![line.clone()];
        // Any 12-character window of the key line over the seed (the public key that follows
        // it is printed on purpose, so it is left out).
        let chars: Vec<char> = line.chars().collect();
        for window in chars[83..126].windows(12) {
            pieces.push(window.iter().collect());
        }
        // The seed in other encodings: base64 at each alignment, hex in both cases.
        for skip in 0..3 {
            pieces.push(key::encode_base64(&seed[skip..]).trim_end_matches('=')[..20].to_owned());
        }
        let hex: String = seed.iter().map(|b| format!("{b:02x}")).collect();
        pieces.push(hex[..24].to_owned());
        pieces.push(hex[..24].to_uppercase());
        pieces
    }

    fn assert_no_secret(text: &str, key_text: &str) {
        for piece in secrets(key_text) {
            assert!(!text.contains(&piece), "output holds key bytes: {text}");
        }
    }

    #[test]
    fn a_tool_signature_passes_verify_manifest_with_its_key_only() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("release.key");
        let (printed, error) = call(&["generate", "--out", arg(&key_path)], &[]);
        assert_eq!(error, None);
        let public_line = printed.lines().next().unwrap().to_owned();
        assert!(printed.lines().nth(1).unwrap().starts_with("key id: "));

        let json = dir.path().join("latest.json");
        std::fs::write(&json, manifest()).unwrap();
        let sig = dir.path().join("latest.json.minisig");
        let (_, error) = call(
            &[
                "sign",
                "--key-file",
                arg(&key_path),
                "--in",
                arg(&json),
                "--out",
                arg(&sig),
            ],
            &[],
        );
        assert_eq!(error, None);
        let signature = std::fs::read_to_string(&sig).unwrap();
        assert!(signature.contains("\ntrusted comment: timestamp:"));
        assert!(signature.contains("\tfile:latest.json\thashed"));

        let verified = navak_update::verify_manifest(
            manifest().as_bytes(),
            &signature,
            &keys(&public_line),
            &policy(),
        )
        .unwrap();
        assert_eq!(verified.version(), &navak_update::Version::new(9, 0, 0));

        let other = SecretKey::generate().unwrap();
        let error = navak_update::verify_manifest(
            manifest().as_bytes(),
            &signature,
            &keys(&other.public_base64()),
            &policy(),
        )
        .unwrap_err();
        assert!(
            matches!(error, navak_update::ManifestError::UntrustedKey),
            "{error}"
        );

        let mut altered = manifest();
        altered = altered.replace("9.0.0", "9.0.1");
        let error = navak_update::verify_manifest(
            altered.as_bytes(),
            &signature,
            &keys(&public_line),
            &policy(),
        )
        .unwrap_err();
        assert!(
            matches!(error, navak_update::ManifestError::BadSignature),
            "{error}"
        );
    }

    #[test]
    fn public_verification_checks_contents_even_at_a_minisig2_path() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("latest.json");
        let sig = dir.path().join("latest.json.minisig2");
        let data = manifest();
        std::fs::write(&input, &data).unwrap();
        let key = SecretKey::generate().unwrap();
        let public = key.public_base64();
        let verify = [
            "verify",
            "--public-key",
            &public,
            "--in",
            arg(&input),
            "--signature",
            arg(&sig),
        ];
        assert!(
            sign(&key, &input, &sig, None, &mut Vec::new())
                .unwrap_err()
                .contains(".minisig output")
        );
        assert!(!sig.exists());
        let ed = key.sign(data.as_bytes(), "latest.json", 1);
        std::fs::write(&sig, format!("{ed}synthetic unsupported record\n")).unwrap();
        let (stdout, error) = call(&verify, &[]);
        assert!(stdout.is_empty());
        assert!(error.unwrap().contains("prehashed Ed25519 (ED) .minisig"));
        let mut annotated = ed.into_bytes();
        let end_of_comment = annotated.iter().position(|byte| *byte == b'\n').unwrap();
        annotated.insert(end_of_comment, 0xff);
        std::fs::write(&sig, annotated).unwrap();
        assert_eq!(call(&verify, &[]).1, None);
        std::fs::write(&input, b"changed").unwrap();
        assert!(call(&verify, &[]).1.unwrap().contains("does not match"));
    }

    #[test]
    fn a_key_from_the_environment_signs_and_public_matches_generate() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("release.key");
        let (generated, _) = call(&["generate", "--out", arg(&key_path)], &[]);
        let (public, error) = call(&["public", "--key-file", arg(&key_path)], &[]);
        assert_eq!(error, None);
        assert_eq!(public, generated);

        let key_text = std::fs::read_to_string(&key_path).unwrap();
        let json = dir.path().join("latest.json");
        std::fs::write(&json, manifest()).unwrap();
        let sig = dir.path().join("out.minisig");
        let (_, error) = call(
            &[
                "sign",
                "--key-env",
                ENV_NAME,
                "--in",
                arg(&json),
                "--out",
                arg(&sig),
            ],
            &[(ENV_NAME, key_text)],
        );
        assert_eq!(error, None);
        let signature = std::fs::read_to_string(&sig).unwrap();
        let line = generated.lines().next().unwrap();
        navak_update::verify_manifest(manifest().as_bytes(), &signature, &keys(line), &policy())
            .unwrap();

        let (_, error) = call(
            &[
                "sign",
                "--key-env",
                ENV_NAME,
                "--in",
                arg(&json),
                "--out",
                arg(&sig),
            ],
            &[],
        );
        assert!(error.unwrap().contains("is not set"));
    }

    #[test]
    fn signing_preserves_the_manifest_and_key_through_output_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("latest.json");
        let key_file = dir.path().join("test.key");
        let key = SecretKey::generate().unwrap();
        let fixture_key = key.to_text();
        std::fs::write(&input, manifest()).unwrap();
        std::fs::write(&key_file, &fixture_key).unwrap();
        let linked_input = dir.path().join("manifest-alias.minisig");
        let linked_key = dir.path().join("key-alias.minisig");
        std::fs::hard_link(&input, &linked_input).unwrap();
        std::fs::hard_link(&key_file, &linked_key).unwrap();
        for output in [&input, &key_file, &linked_input, &linked_key] {
            let (_, err) = call(
                &[
                    "sign",
                    "--key-file",
                    arg(&key_file),
                    "--in",
                    arg(&input),
                    "--out",
                    arg(output),
                ],
                &[],
            );
            assert!(err.is_some_and(|e| e.contains("refers to the manifest or key file")));
            assert!(
                std::fs::read_to_string(&key_file).unwrap() == fixture_key,
                "the signing key changed"
            );
            assert_eq!(std::fs::read_to_string(&input).unwrap(), manifest());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_detached_signature_survives_failed_replacement() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("latest.json");
        let signature = dir.path().join("latest.json.minisig");
        let key = SecretKey::generate().unwrap();
        std::fs::write(&input, manifest()).unwrap();
        sign(&key, &input, &signature, None, &mut Vec::new()).unwrap();
        let original = std::fs::read(&signature).unwrap();
        // Permit ordinary reads and writes, but hold the Windows delete share closed.
        let held = OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&signature)
            .unwrap();
        std::fs::write(&input, b"changed release fixture").unwrap();
        assert!(sign(&key, &input, &signature, None, &mut Vec::new()).is_err());
        assert_eq!(std::fs::read(&signature).unwrap(), original);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        drop(held);
        sign(&key, &input, &signature, None, &mut Vec::new()).unwrap();
        verify(
            &key.public_base64(),
            b"changed release fixture",
            &std::fs::read_to_string(&signature).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn generate_never_overwrites_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("release.key");
        std::fs::write(&key_path, "precious").unwrap();
        let (printed, error) = call(&["generate", "--out", arg(&key_path)], &[]);
        assert!(error.unwrap().contains("already exists"));
        assert!(printed.is_empty());
        assert_eq!(std::fs::read_to_string(&key_path).unwrap(), "precious");

        let (first, _) = call(&["generate", "--out", arg(&dir.path().join("a.key"))], &[]);
        let before = std::fs::read(dir.path().join("a.key")).unwrap();
        let (_, error) = call(&["generate", "--out", arg(&dir.path().join("a.key"))], &[]);
        assert!(error.is_some());
        assert!(!first.is_empty());
        assert_eq!(std::fs::read(dir.path().join("a.key")).unwrap(), before);
    }

    #[test]
    fn no_command_prints_any_byte_of_the_secret_key() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("release.key");
        let json = dir.path().join("latest.json");
        std::fs::write(&json, manifest()).unwrap();
        let sig = dir.path().join("latest.json.minisig");

        let (generated, error) = call(&["generate", "--out", arg(&key_path)], &[]);
        assert_eq!(error, None);
        let key_text = std::fs::read_to_string(&key_path).unwrap();
        let env = [(ENV_NAME, key_text.clone())];
        let runs = [
            call(&["generate", "--out", arg(&key_path)], &[]),
            call(&["public", "--key-file", arg(&key_path)], &[]),
            call(
                &[
                    "sign",
                    "--key-file",
                    arg(&key_path),
                    "--in",
                    arg(&json),
                    "--out",
                    arg(&sig),
                ],
                &[],
            ),
            call(
                &[
                    "sign",
                    "--key-env",
                    ENV_NAME,
                    "--in",
                    arg(&json),
                    "--out",
                    arg(&sig),
                ],
                &env,
            ),
            // A key pasted onto the command line is refused without being echoed.
            call(&["sign", &key_text], &env),
            call(
                &["public", "--key-file", arg(&key_path), "--x", &key_text],
                &env,
            ),
        ];
        assert_no_secret(&generated, &key_text);
        for (printed, error) in &runs {
            assert_no_secret(printed, &key_text);
            assert_no_secret(error.as_deref().unwrap_or(""), &key_text);
        }
        // Nor does the signature file.
        assert_no_secret(&std::fs::read_to_string(&sig).unwrap(), &key_text);
    }

    #[test]
    fn a_damaged_key_file_gives_a_plain_error_without_its_content() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("release.key");
        call(&["generate", "--out", arg(&key_path)], &[]);
        let key_text = std::fs::read_to_string(&key_path).unwrap();

        // One base64 character changed in the middle of the secret part.
        let mut chars: Vec<char> = key_text.chars().collect();
        let at = key::KEY_FILE_HEADER.len() + 1 + 120;
        chars[at] = if chars[at] == 'A' { 'B' } else { 'A' };
        let damaged: String = chars.into_iter().collect();
        let bad = dir.path().join("bad.key");
        std::fs::write(&bad, &damaged).unwrap();
        let (printed, error) = call(&["public", "--key-file", arg(&bad)], &[]);
        let error = error.unwrap();
        assert!(printed.is_empty());
        assert!(error.contains("damaged"), "{error}");
        assert_no_secret(&error, &key_text);
        assert_no_secret(&error, &damaged);

        let truncated = dir.path().join("short.key");
        std::fs::write(&truncated, &key_text[..key_text.len() / 2]).unwrap();
        let (_, error) = call(&["public", "--key-file", arg(&truncated)], &[]);
        let error = error.unwrap();
        assert!(
            error.contains("base64") || error.contains("length"),
            "{error}"
        );
        assert_no_secret(&error, &key_text);

        let garbage = dir.path().join("garbage.key");
        std::fs::write(&garbage, "not a key at all").unwrap();
        let (_, error) = call(&["public", "--key-file", arg(&garbage)], &[]);
        let error = error.unwrap();
        assert!(!error.contains("not a key at all"), "{error}");
    }

    #[cfg(windows)]
    #[test]
    fn a_new_key_file_has_no_inherited_access() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("release.key");
        call(&["generate", "--out", arg(&key_path)], &[]);
        let listing = std::process::Command::new("icacls")
            .arg(&key_path)
            .output()
            .unwrap();
        let listing = String::from_utf8_lossy(&listing.stdout);
        // "(I)" marks an inherited entry; one explicit entry is left.
        assert!(!listing.contains("(I)"), "{listing}");
        assert_eq!(listing.matches(":(F)").count(), 1, "{listing}");
    }

    #[test]
    fn options_are_checked() {
        assert!(call(&[], &[]).1.is_some());
        assert!(
            call(
                &[
                    "sign",
                    "--key-file",
                    "a",
                    "--key-env",
                    "B",
                    "--in",
                    "x",
                    "--out",
                    "y"
                ],
                &[]
            )
            .1
            .unwrap()
            .contains("exactly one")
        );
        assert!(
            call(&["generate"], &[])
                .1
                .unwrap()
                .contains("missing --out")
        );
        assert!(
            call(&["generate", "--out"], &[])
                .1
                .unwrap()
                .contains("needs a value")
        );
    }
}
