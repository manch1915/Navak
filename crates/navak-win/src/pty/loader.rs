//! Where the ConPTY functions come from: the system's `kernel32`, or the `conpty.dll` Navak ships.
//!
//! The ConPTY of Windows 10 (`conhost.exe`) turns 256-colour indices into RGB, has no mouse
//! input and moves output 15–25 times slower than Microsoft's current one. Navak therefore
//! ships `conpty.dll` and `OpenConsole.exe` from the NuGet package
//! `Microsoft.Windows.Console.ConPTY` ([`BUNDLED_VERSION`]) next to its executables; the DLL
//! starts the `OpenConsole.exe` lying in its own folder instead of the system console host.
//!
//! The bundled pair is used only when both files are where the running executable is and both
//! have the exact SHA-256 of the shipped version. The DLL is loaded by its full path, with its
//! own dependencies looked up in its folder and in `System32` only, never by a bare name: a
//! `conpty.dll` in the current directory or on `PATH` is never loaded (DLL planting). Both files
//! are held open without write or delete sharing from the check on, so neither can be swapped
//! between the check and the use. Anything else (a file missing, another version, a changed
//! byte) falls back to the system ConPTY, and the reason is logged once.
//!
//! `NAVAK_CONPTY=system` (see [`FORCE_ENV`]) forces the system ConPTY, for tests and for
//! debugging a terminal problem; there is no user-facing setting.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read as _};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{HANDLE, HMODULE};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::core::HRESULT;

/// Version of the `Microsoft.Windows.Console.ConPTY` package whose files are accepted.
pub const BUNDLED_VERSION: &str = "1.25.261109001";

/// File name of the bundled ConPTY library.
pub const CONPTY_DLL: &str = "conpty.dll";

/// File name of the console host the bundled library starts.
pub const OPEN_CONSOLE_EXE: &str = "OpenConsole.exe";

/// SHA-256 of `runtimes/win-x64/native/conpty.dll` in the package at [`BUNDLED_VERSION`].
pub const CONPTY_DLL_SHA256: &str =
    "e971856f89748dc3b458125e9afdd79b5e9574a7c937676116d3cbbd3b71f492";

/// SHA-256 of `build/native/runtimes/x64/OpenConsole.exe` in the package at [`BUNDLED_VERSION`].
pub const OPEN_CONSOLE_EXE_SHA256: &str =
    "b17e48b07ef153b420f0a6e178bacd31fb4c3390e21ae746586213fc0719a775";

/// Environment variable that, set to `system`, makes [`Conpty::preferred`] skip the bundled
/// ConPTY. For tests and debugging only.
pub const FORCE_ENV: &str = "NAVAK_CONPTY";

type CreateFn = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> HRESULT;
type ResizeFn = unsafe extern "system" fn(HPCON, COORD) -> HRESULT;
type CloseFn = unsafe extern "system" fn(HPCON);

/// Which ConPTY a pseudoconsole runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConptyVariant {
    /// The one built into Windows (`kernel32`, console host `conhost.exe`).
    System,
    /// The shipped `conpty.dll` (console host `OpenConsole.exe`).
    Bundled,
}

impl ConptyVariant {
    /// Short name for logs and diagnostics: `system` or `bundled`.
    pub fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Bundled => "bundled",
        }
    }

    /// Process name of the console host this variant starts for each pseudoconsole.
    pub fn host_exe(self) -> &'static str {
        match self {
            Self::System => "conhost.exe",
            Self::Bundled => OPEN_CONSOLE_EXE,
        }
    }
}

/// Why the bundled ConPTY was not taken.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BundledError {
    /// The folder of the running executable could not be found.
    #[error("the folder of the running executable is unknown: {0}")]
    NoExeDir(#[source] io::Error),
    /// The folder is not an absolute path, so loading from it could search elsewhere.
    #[error("{0} is not an absolute folder")]
    RelativeDir(PathBuf),
    /// A file is missing or could not be read.
    #[error("cannot read {}: {source}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// What reading reported.
        #[source]
        source: io::Error,
    },
    /// A file is not the one shipped with [`BUNDLED_VERSION`].
    #[error("{} is not the shipped ConPTY {BUNDLED_VERSION}: SHA-256 {actual}", path.display())]
    Mismatch {
        /// The file.
        path: PathBuf,
        /// Its SHA-256 in lower-case hex.
        actual: String,
    },
    /// Windows refused to load the library.
    #[error("cannot load {}: {source}", path.display())]
    Load {
        /// The library.
        path: PathBuf,
        /// What `LoadLibraryExW` reported.
        #[source]
        source: io::Error,
    },
    /// The library lacks one of the functions.
    #[error("conpty.dll does not export {0}")]
    Symbol(&'static str),
}

/// The three ConPTY functions of one variant.
#[derive(Clone, Copy)]
pub struct Conpty {
    variant: ConptyVariant,
    create: CreateFn,
    resize: ResizeFn,
    close: CloseFn,
}

impl std::fmt::Debug for Conpty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Conpty")
            .field("variant", &self.variant)
            .finish_non_exhaustive()
    }
}

/// Files of the bundled ConPTY held open since their check; never closed, so the checked bytes
/// are the bytes used for as long as the process lives.
static PINNED: Mutex<Vec<File>> = Mutex::new(Vec::new());

impl Conpty {
    /// The ConPTY built into Windows.
    pub fn system() -> Self {
        Self {
            variant: ConptyVariant::System,
            create: CreatePseudoConsole,
            resize: ResizePseudoConsole,
            close: ClosePseudoConsole,
        }
    }

    /// The bundled ConPTY next to the running executable, checked as described in the module
    /// notes.
    ///
    /// # Errors
    ///
    /// [`BundledError`] says which file is missing, different or unloadable.
    pub fn bundled() -> Result<Self, BundledError> {
        Self::bundled_in(&exe_dir()?)
    }

    /// The bundled ConPTY from `dir`, an absolute folder, checked as described in the module
    /// notes. Nothing is loaded unless both files have the pinned SHA-256.
    ///
    /// # Errors
    ///
    /// [`BundledError`] says which file is missing, different or unloadable.
    pub fn bundled_in(dir: &Path) -> Result<Self, BundledError> {
        if !dir.is_absolute() {
            return Err(BundledError::RelativeDir(dir.to_owned()));
        }
        let dll_path = dir.join(CONPTY_DLL);
        let host_path = dir.join(OPEN_CONSOLE_EXE);
        let dll = open_pinned(&dll_path, CONPTY_DLL_SHA256)?;
        let host = open_pinned(&host_path, OPEN_CONSOLE_EXE_SHA256)?;
        let module = load(&dll_path)?;
        let conpty = Self {
            variant: ConptyVariant::Bundled,
            // SAFETY: `module` is the checked `conpty.dll`, which exports these functions with
            // the signatures of `conpty.h`, the same as the `kernel32` ones.
            create: unsafe {
                std::mem::transmute::<Symbol, CreateFn>(symbol(
                    module,
                    c"ConptyCreatePseudoConsole",
                )?)
            },
            // SAFETY: as above, `ConptyResizePseudoConsole(HPCON, COORD) -> HRESULT`.
            resize: unsafe {
                std::mem::transmute::<Symbol, ResizeFn>(symbol(
                    module,
                    c"ConptyResizePseudoConsole",
                )?)
            },
            // SAFETY: as above, `ConptyClosePseudoConsole(HPCON)`.
            close: unsafe {
                std::mem::transmute::<Symbol, CloseFn>(symbol(module, c"ConptyClosePseudoConsole")?)
            },
        };
        PINNED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend([dll, host]);
        Ok(conpty)
    }

    /// The ConPTY every pseudoconsole uses unless told otherwise: the bundled one when it is
    /// next to the executable and intact, else the system one. Chosen once per process; the
    /// choice and, on a fallback, its reason are logged then.
    pub fn preferred() -> Self {
        static CHOSEN: OnceLock<Conpty> = OnceLock::new();
        *CHOSEN.get_or_init(|| {
            let (conpty, fallback) = choose(std::env::var_os(FORCE_ENV).as_deref(), exe_dir());
            match fallback {
                None => tracing::info!(conpty = conpty.variant.name(), "terminal ConPTY chosen"),
                Some(reason) => tracing::warn!(
                    conpty = conpty.variant.name(),
                    %reason,
                    "bundled ConPTY not used, the terminal falls back to the system one"
                ),
            }
            conpty
        })
    }

    /// Which variant these functions belong to.
    pub fn variant(&self) -> ConptyVariant {
        self.variant
    }

    /// `CreatePseudoConsole` with flags 0.
    ///
    /// # Safety
    ///
    /// `input` and `output` are open pipe handles that stay open for the call.
    pub(super) unsafe fn create(
        &self,
        size: COORD,
        input: HANDLE,
        output: HANDLE,
        handle: &mut HPCON,
    ) -> HRESULT {
        // SAFETY: the handles are guaranteed by the caller, `handle` is writable; both
        // variants take the same arguments.
        unsafe { (self.create)(size, input, output, 0, handle) }
    }

    /// `ResizePseudoConsole`.
    ///
    /// # Safety
    ///
    /// `handle` is an open pseudoconsole created by this same variant.
    pub(super) unsafe fn resize(&self, handle: HPCON, size: COORD) -> HRESULT {
        // SAFETY: guaranteed by the caller.
        unsafe { (self.resize)(handle, size) }
    }

    /// # Safety
    ///
    /// `handle` is an open pseudoconsole created by this same variant, closed exactly once.
    pub(super) unsafe fn close(&self, handle: HPCON) {
        // SAFETY: guaranteed by the caller.
        unsafe { (self.close)(handle) }
    }
}

/// The ConPTY to use and, when the bundled one was passed over, why. `force` is the value of
/// [`FORCE_ENV`]; `dir` the folder of the running executable.
pub(crate) fn choose(
    force: Option<&OsStr>,
    dir: Result<PathBuf, BundledError>,
) -> (Conpty, Option<String>) {
    if force.is_some_and(|value| value.eq_ignore_ascii_case("system")) {
        return (Conpty::system(), Some(format!("{FORCE_ENV}=system")));
    }
    match dir.and_then(|dir| Conpty::bundled_in(&dir)) {
        Ok(conpty) => (conpty, None),
        Err(error) => (Conpty::system(), Some(error.to_string())),
    }
}

fn exe_dir() -> Result<PathBuf, BundledError> {
    let exe = std::env::current_exe().map_err(BundledError::NoExeDir)?;
    exe.parent().map(Path::to_owned).ok_or_else(|| {
        BundledError::NoExeDir(io::Error::other("the executable path has no folder"))
    })
}

/// Opens `path` so nobody can write, rename or delete it while it stays open, and checks that
/// its bytes have the SHA-256 `expected` (lower-case hex).
fn open_pinned(path: &Path, expected: &str) -> Result<File, BundledError> {
    let read_error = |source| BundledError::Read {
        path: path.to_owned(),
        source,
    };
    let mut file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(read_error)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(read_error)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let actual: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if actual != expected {
        return Err(BundledError::Mismatch {
            path: path.to_owned(),
            actual,
        });
    }
    Ok(file)
}

/// Loads the library at the absolute `path`; its imports come from its own folder and
/// `System32` only. The module is never unloaded.
fn load(path: &Path) -> Result<HMODULE, BundledError> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is a live NUL-terminated absolute path; no file handle; the flags restrict
    // the dependency search to the DLL's folder and System32, which requires an absolute path.
    let module = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(BundledError::Load {
            path: path.to_owned(),
            source: io::Error::last_os_error(),
        });
    }
    Ok(module)
}

type Symbol = unsafe extern "system" fn() -> isize;

fn symbol(module: HMODULE, name: &'static std::ffi::CStr) -> Result<Symbol, BundledError> {
    // SAFETY: `module` is a loaded module that is never unloaded; `name` is NUL-terminated.
    unsafe { GetProcAddress(module, name.as_ptr().cast()) }
        .ok_or_else(|| BundledError::Symbol(name.to_str().unwrap_or("a ConPTY function")))
}

#[cfg(test)]
mod tests {
    use super::*;

    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

    /// Whether a module with this full path is loaded in this process.
    fn is_loaded(path: &Path) -> bool {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` is a live NUL-terminated path; the call takes no reference.
        !unsafe { GetModuleHandleW(wide.as_ptr()) }.is_null()
    }

    /// A real, loadable DLL that is not the shipped `conpty.dll`.
    fn some_other_dll() -> PathBuf {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        Path::new(&root).join(r"System32\version.dll")
    }

    /// The shipped files next to the test executable, copied there from the cache that
    /// `just conpty-local` fills; `None` when the cache is empty.
    fn shipped_dir() -> Option<PathBuf> {
        static ONCE: std::sync::Once = std::sync::Once::new();
        let dir = exe_dir().ok()?;
        ONCE.call_once(|| {
            let cache = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../.local/conpty")
                .join(BUNDLED_VERSION);
            for name in [CONPTY_DLL, OPEN_CONSOLE_EXE] {
                if !dir.join(name).exists() && cache.join(name).is_file() {
                    std::fs::copy(cache.join(name), dir.join(name)).ok();
                }
            }
        });
        (dir.join(CONPTY_DLL).is_file() && dir.join(OPEN_CONSOLE_EXE).is_file()).then_some(dir)
    }

    #[test]
    fn a_dll_with_a_wrong_hash_should_not_be_loaded_and_fall_back_to_the_system() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let planted = dir.path().join(CONPTY_DLL);
        std::fs::copy(some_other_dll(), &planted).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            dir.path().join(OPEN_CONSOLE_EXE),
            b"MZ not the console host",
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let result = Conpty::bundled_in(dir.path());
        let (chosen, reason) = choose(None, Ok(dir.path().to_owned()));

        assert!(
            matches!(&result, Err(BundledError::Mismatch { path, .. }) if *path == planted),
            "{result:?}"
        );
        assert!(!is_loaded(&planted), "the planted DLL was loaded");
        assert_eq!(chosen.variant(), ConptyVariant::System);
        assert!(reason.is_some_and(|r| r.contains("SHA-256")));
    }

    #[test]
    fn a_changed_console_host_should_keep_the_real_dll_unloaded() {
        let Some(shipped) = shipped_dir() else {
            eprintln!("skipped: no shipped ConPTY in the cache (just conpty-local fills it)");
            return;
        };
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let copy = dir.path().join(CONPTY_DLL);
        std::fs::copy(shipped.join(CONPTY_DLL), &copy).unwrap_or_else(|e| panic!("{e}"));
        let mut host = std::fs::read(shipped.join(OPEN_CONSOLE_EXE)).unwrap_or_default();
        if let Some(last) = host.last_mut() {
            *last ^= 1;
        }
        std::fs::write(dir.path().join(OPEN_CONSOLE_EXE), host).unwrap_or_else(|e| panic!("{e}"));

        let result = Conpty::bundled_in(dir.path());

        assert!(
            matches!(&result, Err(BundledError::Mismatch { path, .. }) if path.ends_with(OPEN_CONSOLE_EXE)),
            "{result:?}"
        );
        assert!(
            !is_loaded(&copy),
            "the DLL was loaded although its host is not the shipped one"
        );
    }

    #[test]
    fn missing_files_or_the_switch_should_give_the_system_conpty() {
        let empty = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (missing, reason) = choose(None, Ok(empty.path().to_owned()));
        assert_eq!(missing.variant(), ConptyVariant::System);
        assert!(reason.is_some());

        let dir = shipped_dir().unwrap_or_else(|| empty.path().to_owned());
        let (forced, _) = choose(Some(OsStr::new("system")), Ok(dir));
        assert_eq!(forced.variant(), ConptyVariant::System);

        let (relative, _) = choose(None, Ok(PathBuf::from("relative")));
        assert_eq!(relative.variant(), ConptyVariant::System);
    }

    #[test]
    fn the_shipped_files_next_to_the_executable_should_be_taken() {
        let Some(dir) = shipped_dir() else {
            eprintln!("skipped: no shipped ConPTY in the cache (just conpty-local fills it)");
            return;
        };
        let (chosen, reason) = choose(None, Ok(dir.clone()));
        assert_eq!(chosen.variant(), ConptyVariant::Bundled, "{reason:?}");
        assert!(is_loaded(&dir.join(CONPTY_DLL)));
    }

    /// Set in the child run of the planting test.
    const PLANT_CHILD_ENV: &str = "NAVAK_TEST_CONPTY_PLANT_CHILD";

    #[test]
    fn a_dll_planted_in_the_current_directory_should_not_be_loaded() {
        let cwd = std::env::current_dir().unwrap_or_else(|e| panic!("{e}"));
        if std::env::var_os(PLANT_CHILD_ENV).is_some() {
            // The child: started with the planted folder as its current directory.
            let conpty = Conpty::preferred();
            let expected = if shipped_dir().is_some() {
                ConptyVariant::Bundled
            } else {
                ConptyVariant::System
            };
            assert_eq!(conpty.variant(), expected);
            assert!(
                !is_loaded(&cwd.join(CONPTY_DLL)),
                "the planted DLL was loaded"
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        // The planted copy may even have the right hash: the current directory is never
        // looked at.
        match shipped_dir() {
            Some(shipped) => {
                for name in [CONPTY_DLL, OPEN_CONSOLE_EXE] {
                    std::fs::copy(shipped.join(name), dir.path().join(name))
                        .unwrap_or_else(|e| panic!("{e}"));
                }
            }
            None => {
                std::fs::copy(some_other_dll(), dir.path().join(CONPTY_DLL))
                    .unwrap_or_else(|e| panic!("{e}"));
            }
        }
        let exe = std::env::current_exe().unwrap_or_else(|e| panic!("{e}"));
        let output = crate::spawn::command(exe)
            .args([
                "--exact",
                "pty::loader::tests::a_dll_planted_in_the_current_directory_should_not_be_loaded",
                "--nocapture",
                "--test-threads=1",
            ])
            .current_dir(dir.path())
            .env(PLANT_CHILD_ENV, "1")
            .env_remove(FORCE_ENV)
            .output()
            .unwrap_or_else(|e| panic!("{e}"));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child run failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
