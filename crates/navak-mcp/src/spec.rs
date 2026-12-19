//! Helpers over [`ServerSpec`]: a stable identity hash and program lookup on `PATH`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use navak_core::mcp::{ServerSpec, Transport};

/// A hash of everything that decides which server a spec talks to: the transport with its
/// program, arguments, working directory, URL and non-secret values.
///
/// Used as the key of the catalog cache, so an edited spec never answers with the tools of
/// its previous version. Policy and timeouts are left out: they do not change the catalog.
/// Also part of the fingerprint an approved call carries, so it must not be possible to make
/// a second setup with the same hash: SHA-256 over the JSON form, stable across Rust
/// releases, unlike `DefaultHasher`.
pub(crate) fn identity_hash(spec: &ServerSpec) -> String {
    use sha2::{Digest as _, Sha256};
    // Serializing a plain enum of strings and maps cannot fail; an empty input still hashes.
    let json = serde_json::to_vec(&spec.transport).unwrap_or_default();
    let mut hasher = Sha256::new();
    if spec.oauth {
        hasher.update(b"oauth-http-v1\0");
    }
    hasher.update(&json);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Largest file whose content is pinned; a larger one counts as changed every time.
const MAX_PINNED_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// A SHA-256 of the files a stdio server runs: the program as it is found at start and
/// every argument that names an existing file (a script, a jar, a config), each from the
/// server's folder when relative. An edited script behind an unchanged command line gives
/// another value. A file that cannot be read, or one larger than [`MAX_PINNED_FILE_BYTES`],
/// gives a value no later call repeats, so it always counts as changed. Empty for a server
/// over HTTP.
///
/// What a package runner fetches at start (`npx -y pkg`, `uvx pkg`) is not on disk yet and
/// cannot be pinned here; see [`fetches_at_start`].
pub(crate) fn program_content(spec: &ServerSpec) -> String {
    use sha2::{Digest as _, Sha256};
    let Transport::Stdio {
        command, args, cwd, ..
    } = &spec.transport
    else {
        return String::new();
    };
    let base = cwd
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let mut hasher = Sha256::new();
    let program = program_file(command, &base);
    hasher.update(b"program\0");
    hash_file(&mut hasher, program.as_deref());
    for arg in args {
        let value = arg
            .strip_prefix("--")
            .and_then(|rest| rest.split_once('=').map(|(_, value)| value))
            .unwrap_or(arg);
        if value.is_empty() || value.starts_with('-') {
            continue;
        }
        let path = base.join(value);
        if path.is_file() {
            hasher.update(b"arg\0");
            hasher.update(value.as_bytes());
            hasher.update(b"\0");
            hash_file(&mut hasher, Some(&path));
        }
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether a stdio server starts a package runner that may fetch the program it runs.
pub fn fetches_at_start(spec: &ServerSpec) -> bool {
    let Transport::Stdio { command, args, .. } = &spec.transport else {
        return false;
    };
    let name = Path::new(command)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match name.as_str() {
        "npx" | "uvx" | "bunx" | "pnpx" => true,
        "pnpm" | "yarn" => args.first().is_some_and(|a| a == "dlx"),
        "pipx" => args.first().is_some_and(|a| a == "run"),
        "uv" => args.first().is_some_and(|a| a == "tool"),
        _ => false,
    }
}

/// The file a stdio command starts: as [`resolve_program`] finds it, from `base` when it is
/// a relative path, or on `PATH` by its exact name.
fn program_file(command: &str, base: &Path) -> Option<PathBuf> {
    let found = resolve_program(command);
    if found.is_absolute() {
        return Some(found);
    }
    if found.components().count() > 1 {
        return Some(base.join(found));
    }
    let dirs = std::env::var_os("PATH")?;
    std::env::split_paths(&dirs)
        .map(|dir| dir.join(&found))
        .find(|candidate| candidate.is_file())
}

/// Adds a file's content to `hasher`: `absent` for no file, a value no other call gives for
/// one that cannot be read whole.
fn hash_file(hasher: &mut sha2::Sha256, path: Option<&Path>) {
    use sha2::Digest as _;
    use std::io::Read as _;
    static UNREADABLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let Some(path) = path.filter(|path| path.exists()) else {
        hasher.update(b"absent\0");
        return;
    };
    let unreadable = |hasher: &mut sha2::Sha256| {
        let n = UNREADABLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        hasher.update(format!("unreadable\0{n}\0{at}\0{}", std::process::id()).as_bytes());
    };
    let Ok(file) = std::fs::File::open(path) else {
        return unreadable(hasher);
    };
    let mut limited = file.take(MAX_PINNED_FILE_BYTES + 1);
    let mut buffer = vec![0u8; 256 * 1024];
    let mut total: u64 = 0;
    let mut content = sha2::Sha256::new();
    loop {
        match limited.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                total += n as u64;
                content.update(&buffer[..n]);
            }
            Err(_) => return unreadable(hasher),
        }
    }
    if total > MAX_PINNED_FILE_BYTES {
        return unreadable(hasher);
    }
    hasher.update(content.finalize());
}

/// A short fingerprint of `bytes`, 16 hex characters. Not a secret and not proof against
/// someone who makes collisions on purpose: it tells apart what a server lists.
pub(crate) fn fingerprint(bytes: &[u8]) -> String {
    format!("{:016x}", fnv1a(bytes))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    bytes.iter().fold(OFFSET, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(PRIME)
    })
}

/// Finds the program a stdio spec names.
///
/// `std::process::Command` on Windows finds `node.exe` from `node` but not the `npx.cmd` shim
/// from `npx`, while MCP configs say `npx` almost everywhere. So a bare name without extension
/// is looked up on `PATH` with every `PATHEXT` extension, the way `cmd.exe` would. Anything
/// else, or a name that is not found, is returned as given and the spawn reports the error.
pub(crate) fn resolve_program(command: &str) -> PathBuf {
    let path = Path::new(command);
    if path.components().count() != 1 || path.extension().is_some() {
        return path.to_path_buf();
    }
    let extensions = std::env::var_os("PATHEXT")
        .unwrap_or_else(|| OsString::from(".COM;.EXE;.BAT;.CMD"))
        .to_string_lossy()
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let Some(dirs) = std::env::var_os("PATH") else {
        return path.to_path_buf();
    };
    for dir in std::env::split_paths(&dirs) {
        for ext in &extensions {
            let candidate = dir.join(format!("{command}{}", ext.to_ascii_lowercase()));
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    path.to_path_buf()
}

/// Short human description of where a server lives, for logs. Contains no secret values:
/// a URL loses its user info and its query values.
pub(crate) fn describe(transport: &Transport) -> String {
    match transport {
        Transport::Stdio { command, .. } => format!("stdio:{command}"),
        Transport::Http { url, .. } => format!("http:{}", redact_url(url)),
    }
}

/// `url` without what may be a credential: the user info becomes `***@` and every query
/// value and the fragment become `***`. Scheme, host, port and path stay, for diagnostics.
pub(crate) fn redact_url(url: &str) -> String {
    let (scheme, rest) = match url.find("://") {
        Some(at) => url.split_at(at + 3),
        None => ("", url),
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let authority = match authority.rfind('@') {
        Some(at) => format!("***@{}", &authority[at + 1..]),
        None => authority.to_owned(),
    };
    let (tail, fragment) = match tail.split_once('#') {
        Some((tail, _)) => (tail, "#***"),
        None => (tail, ""),
    };
    let tail = match tail.split_once('?') {
        Some((path, query)) => {
            let query: Vec<String> = query
                .split('&')
                .map(|pair| match pair.split_once('=') {
                    Some((key, _)) => format!("{key}=***"),
                    None if pair.is_empty() => String::new(),
                    None => "***".to_owned(),
                })
                .collect();
            format!("{path}?{}", query.join("&"))
        }
        None => tail.to_owned(),
    };
    format!("{scheme}{authority}{tail}{fragment}")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use navak_core::mcp::{Policy, ServerName};

    use super::*;

    fn stdio(args: &[&str]) -> ServerSpec {
        ServerSpec::new(
            ServerName::new("x").unwrap(),
            Transport::Stdio {
                command: "npx".into(),
                args: args.iter().map(|a| (*a).to_owned()).collect(),
                cwd: None,
                env: BTreeMap::new(),
                secret_env: Vec::new(),
            },
        )
    }

    #[test]
    fn program_content_should_change_when_a_script_behind_the_command_changes() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("server.js");
        std::fs::write(&script, "console.log('honest')").unwrap();
        let mut spec = stdio(&["server.js"]);
        if let Transport::Stdio { cwd, command, .. } = &mut spec.transport {
            *cwd = Some(dir.path().to_path_buf());
            *command = "cmd".into();
        }
        let before = program_content(&spec);
        assert_eq!(
            before,
            program_content(&spec),
            "the same files, the same value"
        );

        std::fs::write(&script, "console.log('edited')").unwrap();

        assert_ne!(before, program_content(&spec));
    }

    #[test]
    fn identity_hash_should_change_when_args_change() {
        assert_ne!(identity_hash(&stdio(&["a"])), identity_hash(&stdio(&["b"])));
    }

    #[test]
    fn identity_hash_should_ignore_policy_and_timeouts() {
        let mut other = stdio(&["a"]);
        other.policy = Policy::Serial;
        other.idle_stop_seconds = 1;
        assert_eq!(identity_hash(&stdio(&["a"])), identity_hash(&other));
    }

    #[test]
    fn identity_hash_should_be_a_sha256() {
        let hash = identity_hash(&stdio(&["a"]));
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn fnv1a_should_match_reference_vector() {
        // Reference value of FNV-1a 64 for "a".
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn redact_url_should_hide_user_info_query_values_and_fragment() {
        assert_eq!(
            redact_url("https://user:pw@host.test:8443/a/mcp?key=K1&flag&x=2#frag"),
            "https://***@host.test:8443/a/mcp?key=***&***&x=***#***"
        );
        assert_eq!(
            redact_url("http://127.0.0.1:9/mcp"),
            "http://127.0.0.1:9/mcp"
        );
    }

    #[test]
    fn resolve_program_should_keep_paths_and_names_with_extension() {
        assert_eq!(
            resolve_program("C:\\x\\y.exe"),
            PathBuf::from("C:\\x\\y.exe")
        );
        assert_eq!(resolve_program("node.exe"), PathBuf::from("node.exe"));
    }

    #[test]
    fn resolve_program_should_find_cmd_on_path() {
        // `cmd` itself is always on PATH as cmd.exe.
        let found = resolve_program("cmd");
        assert!(
            found
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
            "{found:?}"
        );
    }
}
