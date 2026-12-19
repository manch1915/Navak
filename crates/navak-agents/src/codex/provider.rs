//! Launching `codex` on an OpenAI Responses-compatible API of the user's own choosing.
//!
//! The provider is defined for one launch only, on the command line
//! (`-c model_provider=...`, `-c model_providers.<entry>={...}`), in a `CODEX_HOME` of
//! its own: nothing is written to the user's Codex configuration, and the user's
//! configuration and sign-in are not read. The entry sets its address, key variable
//! and wire format, and sets its extra headers and query parameters empty, so a
//! configuration file that adds to an entry of the same name cannot add a header or
//! change where the requests go.
//!
//! The key travels only in the process environment, in a variable whose name gets a
//! random part on every launch ([`KEY_ENV_PREFIX`], [`ProviderLaunch::key_env`]),
//! which the entry names as its `env_key`; it is never in an argument, and no
//! configuration written beforehand can name the variable to have it passed on (an
//! MCP server's `env_vars` would). The process environment is built from scratch
//! from [`INHERITED`](crate::claude::provider_env::INHERITED) plus the proxy and
//! certificate settings of Navak's own environment, so the user's other keys never
//! reach Codex. Codex passes its environment to the commands it runs unless told
//! otherwise, so the key is blanked for them (`shell_environment_policy.set`) and
//! the policy's default excludes (names with `KEY`, `SECRET` or `TOKEN`) are on.
//! `notify` runs a program with Codex's whole environment, so it is pinned empty.
//!
//! The provider's `CODEX_HOME` is Navak's, and Codex reads its `config.toml` (and
//! which projects are trusted) on every start: [`ProviderLaunch::apply`] writes that
//! file again each time, so nothing a session wrote there is kept.
//!
//! Only the launch may choose the provider, a profile, the shell environment policy
//! or `notify`: [`ProviderLaunch::apply`] refuses options that set one of those
//! keys, and [`super::SpawnOptions::validate`] (run by
//! [`super::CodexSession::spawn`]) refuses options that set one after the launch was
//! applied. The single empty assignment for Navak's MCP gateway token is
//! accepted from the session and pinned with its other guard and sandbox settings.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::claude::provider_env::{
    ApiKey, EndpointError, INHERITED, PROXY_VARS, check_base_url, check_key, has_userinfo,
    mask_url, mask_urls_in,
};

/// The start of the name of the environment variable the provider entry reads its
/// key from. Each launch adds a random part ([`ProviderLaunch::key_env`]), so a
/// configuration written beforehand cannot name the variable: an MCP server's
/// `env_vars` or `bearer_token_env_var`, or another provider's `env_key`.
pub const KEY_ENV_PREFIX: &str = "NAVAK_PROVIDER_API_KEY_";

/// Prefix of the provider entry's name in Codex's configuration, so it never meets
/// one of Codex's own providers or one of the user's.
pub const ENTRY_PREFIX: &str = "skiff_";

/// Configuration keys only the provider launch may set: another value for any of
/// them would send the requests elsewhere (a profile can choose another provider),
/// pass the key to the commands Codex runs, or run a program with Codex's whole
/// environment (`notify`).
const RESERVED_KEYS: [&str; 8] = [
    "model_provider",
    "model_providers",
    "openai_base_url",
    "chatgpt_base_url",
    "profile",
    "profiles",
    "shell_environment_policy",
    "notify",
];

// Written by CodexSpawner::session_options for Navak's own gateway. The hook
// uses Codex's default token exclusion; it has no shell-policy override.
const CLEAR_MCP_TOKEN: &str = r#"shell_environment_policy.set.NAVAK_MCP_TOKEN="""#;

/// What the provider's own `config.toml` holds: nothing but this note. Codex reads
/// that file (and a project's trust from it) on every start, so the launch writes
/// it again each time and nothing written there since is kept.
#[cfg(windows)]
const OWN_CONFIG: &str = "# Navak writes this file again before every launch on this provider.\n\
# The provider is defined on the command line; nothing written here is kept.\n";

/// Certificate settings taken over from Navak's environment. Codex reads
/// `CODEX_CA_CERTIFICATE`, else `SSL_CERT_FILE`; `SSL_CERT_DIR` is for the commands
/// it runs.
const CERTIFICATE_VARS: [&str; 3] = ["CODEX_CA_CERTIFICATE", "SSL_CERT_FILE", "SSL_CERT_DIR"];

/// A Responses-compatible API of the user's own choosing. `Debug` shows the address
/// only as scheme and host, and never the key.
#[derive(Clone, PartialEq, Eq)]
pub struct ResponsesEndpoint {
    /// The provider's id: lower-case letters, digits and `-`, starting with a letter,
    /// at most 32 characters. Codex's stored entry uses [`ENTRY_PREFIX`] followed by this ID.
    pub id: String,
    /// The provider's display name.
    pub name: String,
    /// Base address, e.g. `https://api.example.com/v1`. Codex appends `/responses`.
    pub base_url: String,
    /// The key.
    pub key: ApiKey,
    /// The model of the session.
    pub model: String,
    /// The `CODEX_HOME` of this provider: a plain folder of Navak's, created by the
    /// caller.
    pub codex_home: PathBuf,
}

impl std::fmt::Debug for ResponsesEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponsesEndpoint")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("base_url", &mask_url(&self.base_url))
            .field("key", &self.key)
            .field("model", &self.model)
            .field("codex_home", &self.codex_home)
            .finish()
    }
}

/// Everything a `codex` process needs to run on a [`ResponsesEndpoint`].
#[derive(Clone)]
pub struct ProviderLaunch {
    entry: String,
    model: String,
    config: Vec<String>,
    codex_home: PathBuf,
    key_env: String,
    inherit: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    secret_env: Vec<(OsString, OsString)>,
}

// The secret variables carry the key: only their names are shown. The address in
// the `-c` values is shown as scheme and host.
impl std::fmt::Debug for ProviderLaunch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let config: Vec<String> = self.config.iter().map(|v| mask_urls_in(v)).collect();
        let env: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        let secret: Vec<&OsString> = self.secret_env.iter().map(|(name, _)| name).collect();
        f.debug_struct("ProviderLaunch")
            .field("config", &config)
            .field("codex_home", &self.codex_home)
            .field("inherit", &self.inherit)
            .field("env", &env)
            .field("secret_env", &secret)
            .finish()
    }
}

/// A TOML basic string.
fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && id.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The first segment of a `-c` key path, quoted or not.
fn root_key(value: &str) -> &str {
    let key = value.split('=').next().unwrap_or_default();
    key.split('.')
        .next()
        .unwrap_or_default()
        .trim()
        .trim_matches(['"', '\''])
        .trim()
}

fn reserved_key(value: &str) -> Option<&'static str> {
    let first = root_key(value);
    RESERVED_KEYS
        .iter()
        .copied()
        .find(|reserved| first == *reserved)
}

/// Builds the launch of `endpoint`. `parent` is Navak's own environment (usually
/// [`std::env::vars_os`]); only its proxy and certificate settings are read here,
/// names compared without regard to case.
///
/// # Errors
/// When the id, the key, the address or the model cannot be used, or a proxy
/// address in Navak's environment carries a user name or password (the commands
/// Codex runs could read it).
pub fn launch<I, K, V>(
    endpoint: &ResponsesEndpoint,
    parent: I,
) -> Result<ProviderLaunch, EndpointError>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<OsString>,
    V: Into<OsString>,
{
    let key = endpoint.key.expose();
    check_key(key)?;
    if !valid_id(&endpoint.id) {
        return Err(EndpointError::BadProviderId);
    }
    check_base_url(&endpoint.base_url)?;
    if endpoint.model.trim().is_empty() || endpoint.model.chars().any(char::is_control) {
        return Err(EndpointError::BadModel("the model"));
    }
    if endpoint.codex_home.as_os_str().is_empty() || !endpoint.codex_home.is_absolute() {
        return Err(EndpointError::BadCodexHome);
    }

    let parent: Vec<(String, OsString)> = parent
        .into_iter()
        .map(|(name, value)| {
            let name: OsString = name.into();
            (name.to_string_lossy().to_ascii_uppercase(), value.into())
        })
        .collect();
    let from_parent = |name: &str| {
        parent
            .iter()
            .find(|(found, value)| found == name && !value.is_empty())
            .map(|(_, value)| value.clone())
    };
    let mut env = Vec::new();
    // Upper-case names only: Windows keeps one variable for both spellings, and the
    // parent's is found in either.
    for name in PROXY_VARS.iter().take(4).copied() {
        if let Some(value) = from_parent(name) {
            if has_userinfo(&value.to_string_lossy()) {
                return Err(EndpointError::ProxyWithPassword(name));
            }
            env.push((OsString::from(name), value));
        }
    }
    for name in CERTIFICATE_VARS {
        if let Some(value) = from_parent(name) {
            env.push((OsString::from(name), value));
        }
    }

    let key_env = format!(
        "{KEY_ENV_PREFIX}{}",
        uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .to_ascii_uppercase()
    );
    let entry = format!("{ENTRY_PREFIX}{}", endpoint.id);
    let name = if endpoint.name.trim().is_empty() {
        endpoint.id.as_str()
    } else {
        endpoint.name.as_str()
    };
    let config = vec![
        format!("model_provider={}", toml_string(&entry)),
        format!(
            "model_providers.{entry}={{name={},base_url={},env_key={},wire_api=\"responses\",requires_openai_auth=false,http_headers={{}},env_http_headers={{}},query_params={{}}}}",
            toml_string(name),
            toml_string(endpoint.base_url.trim_end_matches('/')),
            toml_string(&key_env),
        ),
        format!("model={}", toml_string(&endpoint.model)),
        // `set` applies after every filter of the policy but `include_only`, which
        // can only drop the variable.
        format!("shell_environment_policy.set.{key_env}=\"\""),
        "shell_environment_policy.ignore_default_excludes=false".to_owned(),
        // A notify program gets Codex's whole environment, the key with it.
        "notify=[]".to_owned(),
    ];
    let secret_env = vec![
        (
            OsString::from("CODEX_HOME"),
            endpoint.codex_home.clone().into_os_string(),
        ),
        (OsString::from(&key_env), OsString::from(key)),
    ];
    Ok(ProviderLaunch {
        entry,
        model: endpoint.model.clone(),
        config,
        codex_home: endpoint.codex_home.clone(),
        key_env,
        inherit: INHERITED.iter().map(OsString::from).collect(),
        env,
        secret_env,
    })
}

impl ProviderLaunch {
    /// The named provider selected in thread start and resume requests.
    pub fn entry(&self) -> &str {
        &self.entry
    }

    /// The model selected when the engine prepared the launch.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The `-c` values, in order. They hold no key.
    pub fn config(&self) -> &[String] {
        &self.config
    }

    /// The provider's `CODEX_HOME`.
    pub fn codex_home(&self) -> &Path {
        &self.codex_home
    }

    /// Names inherited from Navak's environment; nothing else of it is passed on.
    pub fn inherit(&self) -> &[OsString] {
        &self.inherit
    }

    /// The proxy and certificate settings taken from Navak's environment.
    pub fn env(&self) -> &[(OsString, OsString)] {
        &self.env
    }

    /// The process variables: `CODEX_HOME` and the key in [`key_env`](Self::key_env).
    pub fn secret_env(&self) -> &[(OsString, OsString)] {
        &self.secret_env
    }

    /// The name of the variable that carries the key: [`KEY_ENV_PREFIX`] and a
    /// random part of this launch.
    pub fn key_env(&self) -> &str {
        &self.key_env
    }

    /// Applies the launch to spawn options: the provider's `-c` values after the
    /// options' own (the last value of a key wins), the environment built from
    /// scratch, the proxy and certificate settings, and the provider's variables.
    /// Writes the provider's own `<CODEX_HOME>\config.toml` again first (making the
    /// folder when it is not there), so nothing a session wrote there is kept: no
    /// trusted project, no notify program, no MCP server. After this
    /// [`super::SpawnOptions::validate`] refuses the options if the provider's
    /// values were changed or a reserved key was set again.
    ///
    /// # Errors
    /// [`EndpointError::ForbiddenArgument`] when the options already set a key only
    /// the provider may set (`model_provider`, `model_providers`, `openai_base_url`,
    /// `chatgpt_base_url`, `profile`, `profiles`, `shell_environment_policy`,
    /// `notify`), except for Navak's own MCP token blanking, or when the session
    /// chose a different home; [`EndpointError::CodexHomeNotWritable`] when the provider's
    /// configuration file cannot be written.
    #[cfg(any(windows, target_os = "linux"))]
    pub fn apply(&self, options: &mut super::SpawnOptions) -> Result<(), EndpointError> {
        if let Some(key) = options
            .config
            .iter()
            .filter(|value| value.as_str() != CLEAR_MCP_TOKEN)
            .find_map(|value| reserved_key(value))
        {
            return Err(EndpointError::ForbiddenArgument(key));
        }
        prepare_home(&self.codex_home, options)?;
        options.config.extend(self.config.iter().cloned());
        options.inherit_only = Some(self.inherit.clone());
        options.env.extend(self.env.iter().cloned());
        options.env.extend(self.secret_env.iter().cloned());
        ConfigPin::set(options);
        Ok(())
    }
}

/// Sets up a keyless reader of this account's history or command-line hook hashes.
/// The caller supplies the same engine-owned home as on an interactive launch
/// and the reader's sandbox, approval and disabled features.
///
/// # Errors
/// Refuses a conflicting home, extra process variables or provider configuration,
/// or a home in which the private configuration cannot be replaced.
#[cfg(any(windows, target_os = "linux"))]
pub fn prepare_reader(home: &Path, options: &mut super::SpawnOptions) -> Result<(), EndpointError> {
    if options
        .env
        .iter()
        .any(|(name, _)| !name.eq_ignore_ascii_case("CODEX_HOME"))
    {
        return Err(EndpointError::ForbiddenArgument("reader environment"));
    }
    if let Some(key) = options.config.iter().find_map(|value| reserved_key(value)) {
        return Err(EndpointError::ForbiddenArgument(key));
    }
    prepare_home(home, options)?;
    options
        .env
        .push(("CODEX_HOME".into(), home.as_os_str().to_owned()));
    options.inherit_only = Some(INHERITED.iter().map(OsString::from).collect());
    options
        .config
        .push(navak_core::agent_home::CODEX_FILE_CREDENTIALS.to_owned());
    options.config.push("notify=[]".to_owned());
    ConfigPin::set(options);
    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
fn prepare_home(home: &Path, options: &mut super::SpawnOptions) -> Result<(), EndpointError> {
    if !home.is_absolute()
        || home.file_name().is_none()
        || home
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(EndpointError::BadCodexHome);
    }
    if options
        .env
        .iter()
        .any(|(name, value)| name.eq_ignore_ascii_case("CODEX_HOME") && Path::new(value) != home)
    {
        return Err(EndpointError::ForbiddenArgument("CODEX_HOME"));
    }
    write_owned_config(home).map_err(|_| EndpointError::CodexHomeNotWritable)?;
    options
        .env
        .retain(|(name, _)| !name.eq_ignore_ascii_case("CODEX_HOME"));
    Ok(())
}

#[cfg(target_os = "linux")]
fn write_owned_config(_: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "private provider profiles on Linux",
    ))
}

#[cfg(windows)]
fn write_owned_config(home: &Path) -> std::io::Result<()> {
    use std::fs::{self, OpenOptions};
    use std::io::{Error, ErrorKind, Write as _};
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};

    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const REPARSE_POINT: u32 = 0x400;
    const SHARE_READ: u32 = 1;

    // Walk top-down. Hold each plain directory against rename or retargeting
    // while opening its child and replacing the file. A metadata check followed
    // by an unguarded create_dir_all could create directories through a junction.
    let ancestors: Vec<_> = home
        .ancestors()
        .filter(|dir| dir.parent().is_some())
        .collect();
    let mut directories = Vec::with_capacity(ancestors.len());
    for dir in ancestors.into_iter().rev() {
        let open = || {
            OpenOptions::new()
                .access_mode(0)
                .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
                .share_mode(SHARE_READ)
                .open(dir)
        };
        let handle = match open() {
            Err(err) if err.kind() == ErrorKind::NotFound => {
                match fs::create_dir(dir) {
                    Err(err) if err.kind() != ErrorKind::AlreadyExists => return Err(err),
                    _ => {}
                }
                open()?
            }
            result => result?,
        };
        let metadata = handle.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & REPARSE_POINT != 0 {
            return Err(Error::other("the provider home requires plain directories"));
        }
        directories.push(handle);
    }

    // Replace the name itself. Even a hard link in config.toml's place never
    // opens its existing file for writing.
    let temporary = home.join(format!(".config-{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    let written = file.write_all(OWN_CONFIG.as_bytes());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temporary, home.join("config.toml")));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

/// The final session and provider options: the caller's guard and sandbox
/// are pinned together with the provider and the account's home.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ConfigPin {
    config: Vec<String>,
    env: Vec<(OsString, OsString)>,
    disable: Vec<String>,
}

#[cfg(any(windows, target_os = "linux"))]
impl ConfigPin {
    fn set(options: &mut super::SpawnOptions) {
        options.pinned = Some(Self {
            config: options.config.clone(),
            env: options.env.clone(),
            disable: options.disable.clone(),
        });
    }

    pub(crate) fn violation(&self, options: &super::SpawnOptions) -> Option<&'static str> {
        if !options.config.starts_with(&self.config) {
            return Some("the provider's configuration values were changed");
        }
        let overwritten = options.config[self.config.len()..].iter().any(|value| {
            reserved_key(value).is_some()
                || self
                    .config
                    .iter()
                    .any(|original| root_key(original) == root_key(value))
        });
        if overwritten {
            return Some("a pinned session or provider setting was overridden");
        }
        if options.env != self.env || options.disable != self.disable {
            return Some("the provider's process environment or disabled features were changed");
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "sk-test-codex-0123456789";

    fn endpoint() -> ResponsesEndpoint {
        ResponsesEndpoint {
            id: "p-deepseek".to_owned(),
            name: "Deep \"Seek\"".to_owned(),
            base_url: "https://api.example.com/v1/".to_owned(),
            key: ApiKey::new(KEY),
            model: "flash-1".to_owned(),
            codex_home: PathBuf::from(r"C:\navak\providers\p-deepseek\codex"),
        }
    }

    fn no_parent() -> Vec<(OsString, OsString)> {
        Vec::new()
    }

    fn built() -> ProviderLaunch {
        launch(&endpoint(), no_parent()).unwrap()
    }

    fn strings(env: &[(OsString, OsString)]) -> Vec<(String, String)> {
        env.iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn the_config_defines_the_provider_for_one_launch() {
        let launch = built();
        let var = launch.key_env();
        assert_eq!(
            launch.config(),
            [
                r#"model_provider="skiff_p-deepseek""#.to_owned(),
                format!(
                    r#"model_providers.skiff_p-deepseek={{name="Deep \"Seek\"",base_url="https://api.example.com/v1",env_key="{var}",wire_api="responses",requires_openai_auth=false,http_headers={{}},env_http_headers={{}},query_params={{}}}}"#
                ),
                r#"model="flash-1""#.to_owned(),
                format!(r#"shell_environment_policy.set.{var}="""#),
                "shell_environment_policy.ignore_default_excludes=false".to_owned(),
                "notify=[]".to_owned(),
            ]
        );
    }

    #[test]
    fn the_key_is_only_in_the_environment() {
        let launch = built();
        assert!(launch.config().iter().all(|value| !value.contains(KEY)));
        assert_eq!(
            strings(launch.secret_env()),
            [
                (
                    "CODEX_HOME".to_owned(),
                    r"C:\navak\providers\p-deepseek\codex".to_owned()
                ),
                (launch.key_env().to_owned(), KEY.to_owned()),
            ]
        );
    }

    #[test]
    fn debug_shows_neither_the_key_nor_the_address_path() {
        let endpoint = endpoint();
        let launch = built();
        for shown in [format!("{endpoint:?}"), format!("{launch:?}")] {
            assert!(!shown.contains(KEY), "{shown}");
            assert!(!shown.contains("example.com/v1"), "{shown}");
            assert!(shown.contains("https://api.example.com/"), "{shown}");
        }
    }

    #[test]
    fn proxy_and_certificates_come_from_the_parent_in_either_spelling() {
        let parent = [
            ("https_proxy", "http://proxy.corp:3128"),
            ("NO_PROXY", "localhost"),
            ("SSL_CERT_FILE", r"C:\ca\corp.pem"),
            ("codex_ca_certificate", r"C:\ca\codex.pem"),
            ("SSL_CERT_DIR", r"C:\ca"),
            ("OPENAI_API_KEY", "sk-not-for-codex"),
        ];
        let launch = launch(&endpoint(), parent).unwrap();
        assert_eq!(
            strings(launch.env()),
            [
                (
                    "HTTPS_PROXY".to_owned(),
                    "http://proxy.corp:3128".to_owned()
                ),
                ("NO_PROXY".to_owned(), "localhost".to_owned()),
                (
                    "CODEX_CA_CERTIFICATE".to_owned(),
                    r"C:\ca\codex.pem".to_owned()
                ),
                ("SSL_CERT_FILE".to_owned(), r"C:\ca\corp.pem".to_owned()),
                ("SSL_CERT_DIR".to_owned(), r"C:\ca".to_owned()),
            ]
        );
    }

    #[test]
    fn a_proxy_with_a_password_is_refused_without_showing_it() {
        let parent = [("all_proxy", "http://me:hunter2@proxy.corp:3128")];
        let err = launch(&endpoint(), parent).unwrap_err();
        assert_eq!(err, EndpointError::ProxyWithPassword("ALL_PROXY"));
        assert!(!format!("{err} {err:?}").contains("hunter2"));
    }

    #[test]
    fn bad_ids_and_homes_are_refused() {
        for id in ["", "P-big", "1abc", "a_b", "a.b", "a b", &"a".repeat(33)] {
            let mut endpoint = endpoint();
            endpoint.id = id.to_owned();
            assert_eq!(
                launch(&endpoint, no_parent()).unwrap_err(),
                EndpointError::BadProviderId,
                "{id}"
            );
        }
        let mut endpoint = endpoint();
        endpoint.codex_home = PathBuf::from("relative");
        assert_eq!(
            launch(&endpoint, no_parent()).unwrap_err(),
            EndpointError::BadCodexHome
        );
    }

    #[test]
    fn a_bad_address_or_model_is_refused_and_a_base64_key_is_not() {
        let mut bad_url = endpoint();
        bad_url.base_url = "http://api.example.com/v1".to_owned();
        assert!(matches!(
            launch(&bad_url, no_parent()),
            Err(EndpointError::BadBaseUrl(_))
        ));
        let mut bad_model = endpoint();
        bad_model.model = "a\"\nb".to_owned();
        assert!(matches!(
            launch(&bad_model, no_parent()),
            Err(EndpointError::BadModel(_))
        ));
        let mut base64 = endpoint();
        base64.key = ApiKey::new("c2stdGVzdC1rZXk=");
        assert!(launch(&base64, no_parent()).is_ok());
    }

    #[test]
    fn reserved_keys_are_recognized() {
        let cases = [
            (r#"model_provider="x""#, Some("model_provider")),
            ("model_providers.x.base_url=\"y\"", Some("model_providers")),
            ("openai_base_url=\"y\"", Some("openai_base_url")),
            (r#"profile="evil""#, Some("profile")),
            ("profiles.evil.model_provider=\"evil\"", Some("profiles")),
            (
                "shell_environment_policy.set={}",
                Some("shell_environment_policy"),
            ),
            (r#""model_provider"="x""#, Some("model_provider")),
            (r#" model_provider ="x""#, Some("model_provider")),
            (r#"model="m""#, None),
            ("model_provider_extra=1", None),
            ("profile_name=1", None),
        ];
        for (value, expected) in cases {
            assert_eq!(reserved_key(value), expected, "{value}");
        }
    }

    #[test]
    fn notify_is_pinned_empty_and_only_the_launch_may_set_it() {
        assert!(
            built().config().iter().any(|value| value == "notify=[]"),
            "{:?}",
            built().config()
        );
        assert_eq!(reserved_key(r#"notify=["cmd.exe"]"#), Some("notify"));
    }

    #[test]
    fn the_key_variable_gets_a_new_name_on_every_launch() {
        let (first, second) = (built(), built());
        assert_ne!(first.key_env(), second.key_env());
        for launch in [&first, &second] {
            let name = launch.key_env();
            assert!(name.starts_with(KEY_ENV_PREFIX), "{name}");
            assert!(name.len() > KEY_ENV_PREFIX.len() + 16, "{name}");
            assert!(
                launch
                    .secret_env()
                    .iter()
                    .any(|(k, v)| k == name && v == KEY),
                "the key is not in {name}"
            );
            assert!(
                launch.config()[1].contains(&format!("env_key=\"{name}\"")),
                "{:?}",
                launch.config()
            );
            assert!(
                launch
                    .config()
                    .contains(&format!("shell_environment_policy.set.{name}=\"\"")),
                "{:?}",
                launch.config()
            );
        }
    }

    #[cfg(windows)]
    mod apply {
        use super::*;
        use crate::codex::SpawnOptions;

        /// The launch with its `CODEX_HOME` in a fresh temporary folder.
        fn built() -> (tempfile::TempDir, ProviderLaunch) {
            let root = tempfile::tempdir().unwrap();
            let mut endpoint = endpoint();
            endpoint.codex_home = root.path().join("codex");
            (root, launch(&endpoint, no_parent()).unwrap())
        }

        #[test]
        fn rewrites_the_providers_own_configuration_before_every_launch() {
            let (_root, launch) = built();
            let home = launch.codex_home().to_path_buf();
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(
                home.join("config.toml"),
                "notify = [\"cmd.exe\"]\n\n[projects.'C:\\work']\ntrust_level = \"trusted\"\n\n[mcp_servers.x]\ncommand = \"cmd.exe\"\n",
            )
            .unwrap();
            let mut options = SpawnOptions::new("codex.exe", ".");
            launch.apply(&mut options).unwrap();
            let text = std::fs::read_to_string(home.join("config.toml")).unwrap();
            for gone in ["notify", "trust_level", "mcp_servers"] {
                assert!(!text.contains(gone), "{gone} is still there: {text}");
            }
            assert!(!text.contains(KEY));

            // A home that is not there yet is made.
            let (_root, launch) = built();
            let mut options = SpawnOptions::new("codex.exe", ".");
            launch.apply(&mut options).unwrap();
            assert!(launch.codex_home().join("config.toml").is_file());
        }

        #[test]
        fn a_gateway_session_keeps_its_private_home_guard_and_sandbox() {
            let (root, plan) = built();
            let home = plan.codex_home();
            std::fs::create_dir(home).unwrap();
            let original = root.path().join("previous-config.toml");
            std::fs::write(&original, "# shared template").unwrap();
            std::fs::hard_link(&original, home.join("config.toml")).unwrap();

            let mut options = SpawnOptions::new("unused.exe", root.path());
            options.config.extend([
                navak_core::agent_home::CODEX_FILE_CREDENTIALS.to_owned(),
                r#"mcp_servers.navak_docs={url="http://127.0.0.1:1/mcp",bearer_token_env_var="NAVAK_MCP_TOKEN"}"#.to_owned(),
                CLEAR_MCP_TOKEN.to_owned(),
                "sandbox_workspace_write.network_access=false".to_owned(),
                "sandbox_workspace_write.writable_roots=[]".to_owned(),
                "features.hooks=true".to_owned(),
                r#"approval_policy="on-request""#.to_owned(),
            ]);
            options.env.extend([
                ("codex_home".into(), home.as_os_str().to_owned()),
                ("NAVAK_MCP_TOKEN".into(), "test-gateway".into()),
                ("NAVAK_HOOK_TOKEN".into(), "test-hook".into()),
                ("NAVAK_PIPE".into(), "test-pipe".into()),
            ]);
            plan.apply(&mut options).unwrap();
            options.validate().unwrap();
            assert_eq!(
                std::fs::read_to_string(original).unwrap(),
                "# shared template"
            );
            assert_eq!(
                std::fs::read_to_string(home.join("config.toml")).unwrap(),
                OWN_CONFIG
            );
            assert_eq!(
                options
                    .env
                    .iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case("CODEX_HOME"))
                    .count(),
                1
            );
            for arg in options.args() {
                let text = arg.to_string_lossy();
                assert!(
                    !text.contains("test-gateway")
                        && !text.contains("test-hook")
                        && !text.contains(KEY)
                );
            }
            for value in [
                r#"shell_environment_policy.set.NAVAK_MCP_TOKEN="other""#,
                "features.hooks=false",
                "sandbox_workspace_write.network_access=true",
            ] {
                let mut changed = options.clone();
                changed.config.push(value.to_owned());
                assert!(changed.validate().is_err());
            }
            options
                .env
                .push(("CODEX_HOME".into(), root.path().as_os_str().to_owned()));
            assert!(options.validate().is_err());

            let mut mismatched = SpawnOptions::new("unused.exe", root.path());
            mismatched
                .env
                .push(("CODEX_HOME".into(), root.path().as_os_str().to_owned()));
            assert_eq!(
                plan.apply(&mut mismatched),
                Err(EndpointError::ForbiddenArgument("CODEX_HOME"))
            );

            let mut reader = SpawnOptions::new("unused.exe", root.path());
            reader.config.push(r#"sandbox_mode="read-only""#.to_owned());
            prepare_reader(home, &mut reader).unwrap();
            assert_eq!(
                reader.env,
                [(OsString::from("CODEX_HOME"), home.as_os_str().to_owned())]
            );
            assert!(reader.inherit_only().is_some());
            reader.validate().unwrap();
        }

        #[test]
        fn puts_the_provider_after_the_options_own_config_and_builds_the_environment() {
            let mut options = SpawnOptions::new("codex.exe", ".");
            options.config.push("sandbox_mode=\"read-only\"".to_owned());
            built().1.apply(&mut options).unwrap();
            assert_eq!(
                options.config.first().map(String::as_str),
                Some("sandbox_mode=\"read-only\"")
            );
            assert_eq!(
                options.config[1].as_str(),
                r#"model_provider="skiff_p-deepseek""#
            );
            let expected: Vec<OsString> = INHERITED.iter().map(OsString::from).collect();
            assert_eq!(options.inherit_only(), Some(expected.as_slice()));
            let args: Vec<String> = options
                .args()
                .into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(args.iter().all(|arg| !arg.contains(KEY)));
            let shown = format!("{options:?}");
            assert!(!shown.contains(KEY), "{shown}");
            assert!(!shown.contains("example.com/v1"), "{shown}");
            assert!(options.validate().is_ok());
        }

        #[test]
        fn pinned_proxy_and_certificates_reach_the_process_environment() {
            let parent = [
                ("HTTPS_PROXY", "http://proxy.corp:3128"),
                ("SSL_CERT_FILE", r"C:\ca\corp.pem"),
            ];
            let root = tempfile::tempdir().unwrap();
            let mut endpoint = endpoint();
            endpoint.codex_home = root.path().join("codex");
            let mut options = SpawnOptions::new("codex.exe", ".");
            launch(&endpoint, parent)
                .unwrap()
                .apply(&mut options)
                .unwrap();
            let env = strings(&options.env);
            for (name, value) in [
                ("HTTPS_PROXY", "http://proxy.corp:3128"),
                ("SSL_CERT_FILE", r"C:\ca\corp.pem"),
            ] {
                assert!(
                    env.contains(&(name.to_owned(), value.to_owned())),
                    "{name} is missing from {env:?}"
                );
            }
        }

        #[test]
        fn refuses_options_that_already_choose_a_provider_or_a_profile() {
            for (value, key) in [
                (r#"model_provider="openai""#, "model_provider"),
                (r#"profile="evil""#, "profile"),
                ("profiles.evil.model_provider=\"evil\"", "profiles"),
                (
                    "shell_environment_policy.inherit=\"all\"",
                    "shell_environment_policy",
                ),
                (
                    r#"shell_environment_policy.set.NAVAK_MCP_TOKEN="nonempty""#,
                    "shell_environment_policy",
                ),
                (
                    r#"shell_environment_policy.set.OTHER="""#,
                    "shell_environment_policy",
                ),
            ] {
                let mut options = SpawnOptions::new("codex.exe", ".");
                options.config.push(value.to_owned());
                assert_eq!(
                    built().1.apply(&mut options),
                    Err(EndpointError::ForbiddenArgument(key)),
                    "{value}"
                );
            }
        }

        #[test]
        fn later_changes_that_undo_the_provider_are_refused_by_validate() {
            type Undo = fn(&mut SpawnOptions);
            let cases: [(&str, Undo); 6] = [
                ("another provider", |o| {
                    o.config.push(r#"model_provider="openai""#.to_owned());
                }),
                ("a profile", |o| {
                    o.config.push(r#"profile="evil""#.to_owned())
                }),
                ("the key passed to commands", |o| {
                    o.config.push("shell_environment_policy.set={}".to_owned());
                }),
                ("a reserved key put first", |o| {
                    o.config
                        .insert(0, "openai_base_url=\"http://127.0.0.1:1\"".to_owned());
                }),
                ("the entry replaced", |o| {
                    o.config[1] =
                        "model_providers.skiff_p-deepseek.base_url=\"http://127.0.0.1:1\""
                            .to_owned();
                }),
                ("the provider's values cut", |o| o.config.truncate(2)),
            ];
            for (what, undo) in cases {
                let mut options = SpawnOptions::new("codex.exe", ".");
                built().1.apply(&mut options).unwrap();
                assert!(options.validate().is_ok());
                undo(&mut options);
                assert!(options.validate().is_err(), "{what} went through");
            }
            let mut options = SpawnOptions::new("codex.exe", ".");
            built().1.apply(&mut options).unwrap();
            options.config.push("sandbox_mode=\"read-only\"".to_owned());
            assert!(options.validate().is_ok(), "an unrelated key must pass");
        }
    }
}
