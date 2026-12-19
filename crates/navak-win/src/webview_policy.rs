//! Startup checks for the installed, windowed preview helper.
//!
//! Launch via [`helper_command`] from the trusted installation directory. Before creating
//! the WebView2 environment, call [`check_registry`] and [`ProfileDir::prepare`]. Pass the
//! resulting UDF to the environment and the profile name to the controller. Keep the
//! controller hidden until [`ProfileDir::verify_ready`] succeeds.

mod close;
mod profile_store;

pub use close::CLOSE_GRACE;

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::process::Command;
use std::ptr;

use navak_core::paths::Paths;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_NOEXPAND, RRF_RT_ANY,
    RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
};

const HELPER: &str = "navak-browser.exe";
const POLICY_ROOT: &str = r"Software\Policies\Microsoft\Edge\WebView2";

/// Reason the caller must keep the helper closed or terminate its job.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A registry override can change the command line, executable or data folder.
    #[error("WebView2 startup is overridden by policy")]
    PolicyOverride,
    /// A debugging marker exists, including one left over from an earlier run.
    #[error("WebView2 debugging marker exists")]
    DebugPort,
    /// The data directory or controller profile differs from the requested one.
    #[error("unexpected WebView2 data folder or profile")]
    Profile,
    /// Required evidence could not be read.
    #[error("could not verify WebView2 startup: {0}")]
    Io(#[from] io::Error),
}

impl From<profile_store::Error> for Error {
    fn from(err: profile_store::Error) -> Self {
        match err {
            profile_store::Error::Profile => Self::Profile,
            profile_store::Error::DebugPort => Self::DebugPort,
            profile_store::Error::Io(e) => Self::Io(e),
        }
    }
}

/// Check before environment creation. Pass the helper's explicit AppUserModelID if it uses one.
/// Checks both registry views and hives. Policy contents are never read or logged.
pub fn check_registry(app_id: Option<&str>) -> Result<(), Error> {
    check_registry_with(app_id, value_exists)
}

fn check_registry_with(
    app_id: Option<&str>,
    mut present: impl FnMut(HKEY, REG_ROUTINE_FLAGS, &str, &str) -> io::Result<bool>,
) -> Result<(), Error> {
    if app_id.is_some_and(|id| id.is_empty() || id.contains('\0')) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid AppUserModelID").into());
    }
    for setting in [
        "AdditionalBrowserArguments",
        "UserDataFolder",
        "BrowserExecutableFolder",
    ] {
        let subkey = format!(r"{POLICY_ROOT}\{setting}");
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for view in [RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY] {
                if present(hive, view, POLICY_ROOT, setting)? {
                    return Err(Error::PolicyOverride);
                }
                for name in ["", "*", HELPER].into_iter().chain(app_id) {
                    if present(hive, view, &subkey, name)? {
                        return Err(Error::PolicyOverride);
                    }
                }
            }
        }
    }
    Ok(())
}

fn value_exists(hive: HKEY, view: REG_ROUTINE_FLAGS, key: &str, name: &str) -> io::Result<bool> {
    let key: Vec<_> = key.encode_utf16().chain([0]).collect();
    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    let mut bytes = 0;
    // SAFETY: Both names are NUL-terminated, the predefined hive stays valid, and only
    // the size is requested. RegGetValueW does not allocate or return the value here.
    let result = unsafe {
        RegGetValueW(
            hive,
            key.as_ptr(),
            name.as_ptr(),
            view | RRF_RT_ANY | RRF_NOEXPAND,
            ptr::null_mut(),
            ptr::null_mut(),
            &raw mut bytes,
        )
    };
    match result {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(false),
        other => Err(io::Error::from_raw_os_error(other as i32)),
    }
}

/// Creates the installed helper's command with a snapshot of the inherited environment.
/// Configure the arguments and stdio on this command before spawning it.
pub fn helper_command(installed_dir: &Path) -> Command {
    command_with_env(installed_dir, std::env::vars_os())
}

fn command_with_env(dir: &Path, vars: impl IntoIterator<Item = (OsString, OsString)>) -> Command {
    let mut command = crate::spawn::command(dir.join(HELPER));
    command
        .env_clear()
        .envs(vars.into_iter().filter(|(name, _)| !webview_override(name)));
    command
}

fn webview_override(name: &OsStr) -> bool {
    name.as_encoded_bytes()
        .get(..b"WEBVIEW2_".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"WEBVIEW2_"))
}

/// Persistent WebView2 profiles in the shared preview UDF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// The owner's manual preview.
    Owner,
    /// The separate agent profile.
    Agent,
}

impl Profile {
    /// Name passed to the controller options before the controller is created.
    pub fn name(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Agent => "agent",
        }
    }
}

/// Expected environment directory and controller identity.
#[derive(Debug)]
pub struct ProfileDir {
    directory: profile_store::Directory,
    profile: Profile,
}

impl ProfileDir {
    /// Prepares a UDF for both profiles. Derive `install` from the current executable.
    pub fn prepare(paths: &Paths, install: &Path, profile: Profile) -> Result<Self, Error> {
        let directory = profile_store::Directory::open(paths.data_dir(), install, None)?;
        Ok(Self { directory, profile })
    }

    /// Directory to pass to WebView2 environment creation.
    pub fn udf(&self) -> &Path {
        &self.directory.path
    }

    /// Controller profile to select inside the shared UDF.
    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// Check after controller creation and before showing or navigating the page. Supply
    /// the UDF and profile name reported by WebView2. On error the caller must close the job.
    pub fn verify_ready(&self, actual_udf: &Path, actual_profile_name: &str) -> Result<(), Error> {
        if actual_profile_name != self.profile.name()
            || !actual_udf.is_absolute()
            || actual_udf.canonicalize()? != self.directory.path
        {
            return Err(Error::Profile);
        }
        self.check_port()
    }

    /// Refuses every existing marker without following, reading or deleting it.
    pub fn check_port(&self) -> Result<(), Error> {
        Ok(self.directory.check()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn applicable_overrides_block_even_if_another_hive_or_view_is_clear() {
        for location in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for registry_view in [RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY] {
                for policy in [
                    "AdditionalBrowserArguments",
                    "UserDataFolder",
                    "BrowserExecutableFolder",
                ] {
                    let subkey = format!(r"{POLICY_ROOT}\{policy}");
                    for (key, value) in [
                        (POLICY_ROOT, policy),
                        (&subkey, ""),
                        (&subkey, "*"),
                        (&subkey, HELPER),
                        (&subkey, "Navak.TestHelper"),
                    ] {
                        let result = check_registry_with(Some("Navak.TestHelper"), |h, v, k, n| {
                            Ok(h == location && v == registry_view && k == key && n == value)
                        });
                        assert!(
                            matches!(result, Err(Error::PolicyOverride)),
                            "{key} {value}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn unrelated_policy_is_ignored_and_unreadable_policy_blocks() {
        assert!(check_registry_with(None, |_, _, _, name| Ok(name == "other.exe")).is_ok());
        let denied = check_registry_with(None, |_, _, _, _| {
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert!(matches!(denied, Err(Error::Io(e)) if e.kind() == io::ErrorKind::PermissionDenied));
    }

    #[test]
    fn fresh_commands_take_only_safe_environment_from_each_snapshot() {
        let dir = Path::new(r"C:\fixture");
        let inherited = [
            ("wEbViEw2_nEw_SwItCh", "value"),
            ("WEBVIEW2_", "value"),
            ("KEEP_WEBVIEW2_FLAG", "keep"),
            ("WEBVIEW20_KEEP", "keep2"),
        ]
        .map(|(key, value)| (OsString::from(key), OsString::from(value)));
        for _ in 0..2 {
            let command = command_with_env(dir, inherited.clone());
            assert_eq!(command.get_program(), dir.join(HELPER).as_os_str());
            let vars: Vec<_> = command.get_envs().collect();
            assert_eq!(vars.len(), 2);
            for (key, value) in &inherited[2..] {
                assert!(vars.contains(&(key.as_os_str(), Some(value.as_os_str()))));
            }
        }
    }

    #[test]
    fn both_profiles_share_only_their_installations_udf() -> Result<(), Error> {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::under(tmp.path());
        fs::create_dir(paths.data_dir())?;
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        fs::create_dir(&first)?;
        fs::create_dir(&second)?;
        let owner = ProfileDir::prepare(&paths, &first, Profile::Owner)?;
        let agent = ProfileDir::prepare(&paths, &first, Profile::Agent)?;
        let other_owner = ProfileDir::prepare(&paths, &second, Profile::Owner)?;
        let other_agent = ProfileDir::prepare(&paths, &second, Profile::Agent)?;
        assert_eq!(owner.udf(), agent.udf());
        assert_eq!(other_owner.udf(), other_agent.udf());
        assert_ne!(owner.udf(), other_owner.udf());
        owner.verify_ready(owner.udf(), "owner")?;
        agent.verify_ready(agent.udf(), "agent")?;
        assert!(matches!(
            owner.verify_ready(owner.udf(), "agent"),
            Err(Error::Profile)
        ));
        assert!(matches!(
            agent.verify_ready(tmp.path(), "agent"),
            Err(Error::Profile)
        ));
        Ok(())
    }

    #[test]
    fn replacing_files_keeps_the_udf_but_replacing_the_install_directory_changes_it()
    -> Result<(), Error> {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::under(tmp.path());
        fs::create_dir(paths.data_dir())?;
        let install = tmp.path().join("portable");
        let replacement = tmp.path().join("replacement");
        fs::create_dir(&install)?;
        fs::create_dir(&replacement)?;
        let component = install.join("component.txt");
        fs::write(&component, b"first")?;
        let first = ProfileDir::prepare(&paths, &install, Profile::Owner)?;
        fs::remove_file(&component)?;
        fs::write(&component, b"updated")?;
        assert_eq!(
            first.udf(),
            ProfileDir::prepare(&paths, &install, Profile::Owner)?.udf()
        );
        fs::rename(&install, tmp.path().join("previous"))?;
        fs::rename(&replacement, &install)?;
        let next = ProfileDir::prepare(&paths, &install, Profile::Owner)?;
        assert_ne!(first.udf(), next.udf());
        Ok(())
    }

    #[test]
    fn helper_rejects_another_udf_before_inspecting_or_creating_it() -> Result<(), Error> {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::under(tmp.path());
        fs::create_dir(paths.data_dir())?;
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        fs::create_dir(&first)?;
        fs::create_dir(&second)?;
        let owner = ProfileDir::prepare(&paths, &first, Profile::Owner)?;
        profile_store::Directory::open(paths.data_dir(), &first, Some(owner.udf()))?;
        fs::write(owner.udf().join("DevToolsActivePort"), b"fixture")?;
        for wrong in [owner.udf(), &tmp.path().join("absent")] {
            assert!(matches!(
                profile_store::Directory::open(paths.data_dir(), &second, Some(wrong)),
                Err(profile_store::Error::Profile)
            ));
        }
        assert_eq!(fs::read_dir(paths.data_dir())?.count(), 1);
        assert!(!tmp.path().join("absent").exists());
        Ok(())
    }

    #[test]
    fn existing_or_new_debug_marker_refuses_both_profiles_and_remains_intact() -> Result<(), Error>
    {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::under(tmp.path());
        fs::create_dir(paths.data_dir())?;
        let owner = ProfileDir::prepare(&paths, tmp.path(), Profile::Owner)?;
        let chromium = owner.udf().join("EBWebView");
        fs::create_dir(&chromium)?;
        for root in [owner.udf(), &chromium] {
            let marker = root.join("DevToolsActivePort");
            fs::write(&marker, b"fixture")?;
            assert!(matches!(
                owner.verify_ready(owner.udf(), "owner"),
                Err(Error::DebugPort)
            ));
            assert!(matches!(
                ProfileDir::prepare(&paths, tmp.path(), Profile::Agent),
                Err(Error::DebugPort)
            ));
            assert_eq!(fs::read(&marker)?, b"fixture");
            fs::remove_file(marker)?;
        }
        owner.verify_ready(owner.udf(), "owner")
    }

    #[test]
    fn redirected_runtime_directory_refuses_the_profile() -> Result<(), Box<dyn std::error::Error>>
    {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::under(tmp.path());
        fs::create_dir(paths.data_dir())?;
        let owner = ProfileDir::prepare(&paths, tmp.path(), Profile::Owner)?;
        let other = tmp.path().join("other");
        fs::create_dir(&other)?;
        let link = owner.udf().join("EBWebView");
        crate::junction::create(&link, &other)?;
        let result = owner.verify_ready(owner.udf(), "owner");
        crate::junction::remove(&link)?;
        assert!(matches!(result, Err(Error::Profile)));
        Ok(())
    }

    #[test]
    fn namespace_and_immediate_profile_directories_must_be_plain()
    -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let paths = Paths::under(tmp.path());
        fs::create_dir(paths.data_dir())?;
        let owner = ProfileDir::prepare(&paths, tmp.path(), Profile::Owner)?;
        let udf = owner.udf().to_owned();
        let chromium = udf.join("EBWebView");
        fs::create_dir(&chromium)?;
        let fixture = tmp.path().join("empty");
        fs::create_dir(&fixture)?;
        let child = chromium.join("fixture-profile");
        crate::junction::create(&child, &fixture)?;
        let child_check = owner.check_port();
        crate::junction::remove(&child)?;
        assert!(matches!(child_check, Err(Error::Profile)));
        drop(owner);
        fs::remove_dir(chromium)?;
        fs::remove_dir(&udf)?;
        crate::junction::create(&udf, &fixture)?;
        let namespace_check = ProfileDir::prepare(&paths, tmp.path(), Profile::Owner);
        crate::junction::remove(&udf)?;
        assert!(matches!(namespace_check, Err(Error::Profile)));
        Ok(())
    }
}
