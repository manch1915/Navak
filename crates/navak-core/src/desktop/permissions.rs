//! Per-application access grants.
//!
//! A grant names an application by executable path and signing publisher, never by window title (any
//! window can call itself anything). Each grant has a level, capped by the application's category, and
//! lapses after a stretch of disuse.
//!
//! Only the engine can grant. [`grant_table`] returns two halves: the [`GrantAuthority`], which stays in
//! the engine and is the only type with `grant` and `revoke`, and the [`GrantReader`], which the desktop
//! service receives and can only check against. A service that builds its own table gets a separate,
//! empty table the engine never consults, so it cannot raise its own rights.
//!
//! ```compile_fail
//! use navak_core::desktop::permissions::{grant_table, AccessLevel, AppId, Categorizer, DEFAULT_IDLE_LIMIT};
//! let (_authority, reader) = grant_table(Categorizer::default(), DEFAULT_IDLE_LIMIT);
//! let app = AppId::new(r"C:\Windows\notepad.exe", None);
//! // The service half has no way to grant.
//! reader.grant(&app, AccessLevel::Full, std::time::Instant::now());
//! ```

use crate::config::{DesktopConfig, desktop::forbidden_app_key};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::DesktopError;

/// How much the agent may do in an application. Ordered: each level includes the ones below it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum AccessLevel {
    /// Read the tree and take screenshots.
    View,
    /// Also invoke, toggle, select, expand, scroll, focus and left-click.
    Click,
    /// Also set values, type, press keys, right-click and drag.
    Full,
}

impl AccessLevel {
    /// Name used in tool arguments and messages.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Click => "click",
            Self::Full => "full",
        }
    }

    /// Parses `view`, `click` or `full`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "view" => Some(Self::View),
            "click" => Some(Self::Click),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

impl fmt::Display for AccessLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Kind of application, which sets the highest level it can be granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// Web browsers: browser control has its own path (M7, M8), here they are view only.
    Browser,
    /// Terminals and IDEs: a typed line can run code, so clicks only.
    TerminalOrIde,
    /// Banking, trading and wallets: view only.
    Finance,
    /// File manager, settings, registry, task manager: full, with a warning about their reach.
    BroadPower,
    /// Password managers and sign-in prompts: never controlled, not even read.
    Forbidden,
    /// Everything else.
    Other,
}

impl Category {
    /// Highest level the category allows; `None` means no access at all.
    pub fn ceiling(self) -> Option<AccessLevel> {
        match self {
            Self::Browser | Self::Finance => Some(AccessLevel::View),
            Self::TerminalOrIde => Some(AccessLevel::Click),
            Self::BroadPower | Self::Other => Some(AccessLevel::Full),
            Self::Forbidden => None,
        }
    }

    /// Name used in messages.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::TerminalOrIde => "terminal or IDE",
            Self::Finance => "finance",
            Self::BroadPower => "system tool",
            Self::Forbidden => "forbidden",
            Self::Other => "app",
        }
    }

    /// Key of the warning string the access card shows, if any (strings live in the app's i18n table).
    pub fn warning_key(self) -> Option<&'static str> {
        match self {
            Self::Browser => Some("desktop.warn.browser"),
            Self::TerminalOrIde => Some("desktop.warn.terminal"),
            Self::Finance => Some("desktop.warn.finance"),
            Self::BroadPower => Some("desktop.warn.broad"),
            Self::Forbidden | Self::Other => None,
        }
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An application identified by its executable and signer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AppId {
    path: String,
    publisher: Option<String>,
}

impl AppId {
    /// Builds an id; the path is compared case-insensitively with either slash direction.
    pub fn new(path: &str, publisher: Option<&str>) -> Self {
        let mut path = path.replace('/', "\\").to_lowercase();
        // Strip the Win32 extended prefix only for paths with ordinary drive/UNC
        // semantics. Keep device names and verbatim-only components distinct.
        if path.starts_with(r"\\?\") && forbidden_app_key(&path).is_some() {
            path = if let Some(unc) = path.strip_prefix(r"\\?\unc\") {
                format!(r"\\{unc}")
            } else {
                path[4..].to_owned()
            };
        }
        Self {
            path,
            publisher: publisher
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_owned),
        }
    }

    /// Normalised executable path.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Signing publisher, if the executable is signed.
    pub fn publisher(&self) -> Option<&str> {
        self.publisher.as_deref()
    }

    /// Lower-case executable name without `.exe`, e.g. `notepad`.
    pub fn exe_stem(&self) -> &str {
        let file = self.path.rsplit('\\').next().unwrap_or(&self.path);
        file.strip_suffix(".exe").unwrap_or(file)
    }
}

impl fmt::Display for AppId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.exe_stem())
    }
}

const BROWSERS: &[&str] = &[
    "chrome",
    "msedge",
    "firefox",
    "brave",
    "opera",
    "opera_gx",
    "vivaldi",
    "arc",
    "chromium",
    "iexplore",
    "librewolf",
    "waterfox",
    "thorium",
    "yandex",
    "browser",
];
const TERMINALS_AND_IDES: &[&str] = &[
    "windowsterminal",
    "wt",
    "openconsole",
    "conhost",
    "cmd",
    "powershell",
    "powershell_ise",
    "pwsh",
    "wezterm",
    "wezterm-gui",
    "alacritty",
    "mintty",
    "git-bash",
    "bash",
    "wsl",
    "wslhost",
    "kitty",
    "hyper",
    "tabby",
    "warp",
    "code",
    "code - insiders",
    "cursor",
    "windsurf",
    "zed",
    "devenv",
    "idea64",
    "pycharm64",
    "webstorm64",
    "rider64",
    "clion64",
    "goland64",
    "rustrover64",
    "phpstorm64",
    "datagrip64",
    "studio64",
    "sublime_text",
    "navak",
    "navak-app",
    "navak-engine",
];
const FINANCE: &[&str] = &[
    "exodus",
    "electrum",
    "ledger live",
    "trezor suite",
    "atomic wallet",
    "binance",
    "bybit",
    "okx",
    "kucoin",
    "tradingview",
    "terminal64",
    "terminal",
    "tws",
    "ibgateway",
    "thinkorswim",
    "webull desktop",
];
const FINANCE_PUBLISHERS: &[&str] = &[
    "ledger",
    "binance",
    "metaquotes",
    "interactive brokers",
    "exodus",
    "trezor",
    "tradingview",
];
const BROAD_POWER: &[&str] = &[
    "explorer",
    "systemsettings",
    "regedit",
    "mmc",
    "taskmgr",
    "control",
    "msconfig",
    "perfmon",
    "resmon",
];
const FORBIDDEN: &[&str] = &[
    "keepass",
    "keepassxc",
    "1password",
    "bitwarden",
    "dashlane",
    "lastpass",
    "enpass",
    "roboform",
    "nordpass",
    "keeper",
    "proton pass",
    "consent",
    "logonui",
    "credentialuibroker",
    "lockapp",
];

/// Sorts applications into categories from built-in lists plus the owner's own deny list.
#[derive(Debug, Clone, Default)]
pub struct Categorizer {
    user_forbidden: HashSet<String>,
}

impl From<&DesktopConfig> for Categorizer {
    fn from(settings: &DesktopConfig) -> Self {
        Self {
            user_forbidden: settings
                .forbidden_apps()
                .iter()
                .filter_map(|entry| forbidden_app_key(entry))
                .collect(),
        }
    }
}

impl Categorizer {
    /// Categoriser with the owner's deny list: executable names (`telegram`) or full paths.
    pub fn with_user_forbidden<I, S>(entries: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            user_forbidden: entries
                .into_iter()
                .filter_map(|entry| forbidden_app_key(entry.as_ref().trim()))
                .collect(),
        }
    }

    /// Category of an application. Forbidden wins over everything, then finance, then the rest.
    pub fn categorize(&self, app: &AppId) -> Category {
        let stem = app.exe_stem();
        let user_denied = !self.user_forbidden.is_empty()
            && (self.user_forbidden.contains(stem)
                || forbidden_app_key(app.path())
                    .is_some_and(|key| self.user_forbidden.contains(&key)));
        if user_denied || FORBIDDEN.contains(&stem) {
            return Category::Forbidden;
        }
        let publisher = app.publisher().map(str::to_lowercase).unwrap_or_default();
        if FINANCE.contains(&stem) || FINANCE_PUBLISHERS.iter().any(|p| publisher.contains(p)) {
            return Category::Finance;
        }
        if BROWSERS.contains(&stem) {
            return Category::Browser;
        }
        if TERMINALS_AND_IDES.contains(&stem) || stem.starts_with("jetbrains") {
            return Category::TerminalOrIde;
        }
        if BROAD_POWER.contains(&stem) {
            return Category::BroadPower;
        }
        Category::Other
    }
}

/// Default idle time after which a grant lapses.
pub const DEFAULT_IDLE_LIMIT: Duration = Duration::from_secs(2 * 60 * 60);

/// One active grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// Application the grant covers.
    pub app: AppId,
    /// Level after the category cap.
    pub level: AccessLevel,
    /// Category the level was capped by.
    pub category: Category,
    last_used: Instant,
}

/// Result of a grant request, for the access card and the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrantDecision {
    /// Level actually granted.
    pub level: AccessLevel,
    /// Level asked for, when the category cap lowered it.
    pub lowered_from: Option<AccessLevel>,
    /// Category of the application.
    pub category: Category,
}

#[derive(Debug)]
struct Table {
    grants: HashMap<AppId, Grant>,
    idle_limit: Duration,
    categorizer: Categorizer,
}

fn lock(table: &Mutex<Table>) -> MutexGuard<'_, Table> {
    // A panic elsewhere must not lock everyone out of revoking; the table holds plain data.
    table
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Engine half of the grant table: the only holder that can grant and revoke.
///
/// Deliberately neither `Clone` nor constructible outside [`grant_table`].
#[derive(Debug)]
pub struct GrantAuthority {
    table: Arc<Mutex<Table>>,
}

/// Service half of the grant table: checks and lists, never grants.
#[derive(Debug, Clone)]
pub struct GrantReader {
    table: Arc<Mutex<Table>>,
}

/// Creates an empty grant table and splits it into its engine and service halves.
pub fn grant_table(
    categorizer: impl Into<Categorizer>,
    idle_limit: Duration,
) -> (GrantAuthority, GrantReader) {
    let table = Arc::new(Mutex::new(Table {
        grants: HashMap::new(),
        idle_limit,
        categorizer: categorizer.into(),
    }));
    (
        GrantAuthority {
            table: Arc::clone(&table),
        },
        GrantReader { table },
    )
}

impl GrantAuthority {
    /// Grants `requested`, lowered to the category cap; forbidden applications are refused.
    pub fn grant(
        &mut self,
        app: &AppId,
        requested: AccessLevel,
        now: Instant,
    ) -> Result<GrantDecision, DesktopError> {
        let mut table = lock(&self.table);
        let category = table.categorizer.categorize(app);
        let ceiling = category
            .ceiling()
            .ok_or_else(|| DesktopError::Forbidden(app.to_string()))?;
        let level = requested.min(ceiling);
        table.grants.insert(
            app.clone(),
            Grant {
                app: app.clone(),
                level,
                category,
                last_used: now,
            },
        );
        Ok(GrantDecision {
            level,
            lowered_from: (level < requested).then_some(requested),
            category,
        })
    }

    /// Removes the grant for one application; `true` if there was one.
    pub fn revoke(&mut self, app: &AppId) -> bool {
        lock(&self.table).grants.remove(app).is_some()
    }

    /// Removes every grant (session ended, owner pressed stop).
    pub fn revoke_all(&mut self) {
        lock(&self.table).grants.clear();
    }

    /// Apply the owner's deny list. A removed grant needs new consent even if the
    /// owner later takes the application off the list.
    pub fn set_categorizer(&mut self, categorizer: impl Into<Categorizer>) {
        let categorizer = categorizer.into();
        let mut table = lock(&self.table);
        table
            .grants
            .retain(|app, _| categorizer.categorize(app) != Category::Forbidden);
        table.categorizer = categorizer;
    }

    /// A service half bound to this table.
    pub fn reader(&self) -> GrantReader {
        GrantReader {
            table: Arc::clone(&self.table),
        }
    }
}

impl GrantReader {
    /// Category of an application under the current lists.
    pub fn categorize(&self, app: &AppId) -> Category {
        lock(&self.table).categorizer.categorize(app)
    }

    /// Checks that `needed` is allowed now and marks the grant as used; returns the granted level.
    pub fn check(
        &self,
        app: &AppId,
        needed: AccessLevel,
        now: Instant,
    ) -> Result<AccessLevel, DesktopError> {
        let mut table = lock(&self.table);
        let category = table.categorizer.categorize(app);
        let Some(ceiling) = category.ceiling() else {
            table.grants.remove(app);
            return Err(DesktopError::Forbidden(app.to_string()));
        };
        let idle_limit = table.idle_limit;
        let Some(grant) = table.grants.get_mut(app) else {
            return Err(DesktopError::NotGranted(app.to_string()));
        };
        if now.saturating_duration_since(grant.last_used) >= idle_limit {
            table.grants.remove(app);
            return Err(DesktopError::GrantExpired(app.to_string()));
        }
        if needed > ceiling {
            return Err(DesktopError::CategoryCeiling { category, ceiling });
        }
        let granted = grant.level.min(ceiling);
        if needed > granted {
            return Err(DesktopError::LevelTooLow { needed, granted });
        }
        grant.last_used = now;
        Ok(granted)
    }

    /// Current level for an application without marking it used; `None` if absent or lapsed.
    pub fn level(&self, app: &AppId, now: Instant) -> Option<AccessLevel> {
        let table = lock(&self.table);
        let ceiling = table.categorizer.categorize(app).ceiling()?;
        let grant = table.grants.get(app)?;
        (now.saturating_duration_since(grant.last_used) < table.idle_limit)
            .then(|| grant.level.min(ceiling))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(path: &str) -> AppId {
        AppId::new(path, None)
    }

    fn table() -> (GrantAuthority, GrantReader) {
        grant_table(Categorizer::default(), DEFAULT_IDLE_LIMIT)
    }

    #[test]
    fn a_leading_space_in_a_deny_entry_is_part_of_the_executable_name() {
        let config =
            crate::config::Config::parse("[desktop]\nforbidden_apps = [' Архив проекта.exe']")
                .unwrap()
                .config;
        let (mut owner, reader) = table();
        let blocked = app(r"C:\Apps\ Архив проекта.exe");
        let other = app(r"C:\Apps\Архив проекта.exe");
        let now = Instant::now();
        owner.grant(&blocked, AccessLevel::View, now).unwrap();
        owner.grant(&other, AccessLevel::View, now).unwrap();
        owner.set_categorizer(&config.desktop);
        owner.set_categorizer(Categorizer::default());
        assert_eq!(reader.level(&blocked, now), None);
        assert_eq!(reader.level(&other, now), Some(AccessLevel::View));
    }

    #[test]
    fn app_ids_ignore_case_and_slash_direction() {
        let a = AppId::new(
            r"C:\Windows\System32\NOTEPAD.EXE",
            Some(" Microsoft Windows "),
        );
        let b = AppId::new("c:/windows/system32/notepad.exe", Some("Microsoft Windows"));
        assert_eq!(a, b);
        assert_eq!(a.exe_stem(), "notepad");
        assert_eq!(a.publisher(), Some("Microsoft Windows"));
        // Same path, other signer: a different app (a swapped binary does not inherit the grant).
        assert_ne!(
            a,
            AppId::new(r"C:\Windows\System32\notepad.exe", Some("Someone Else"))
        );
    }

    #[test]
    fn each_category_is_recognised() {
        let c = Categorizer::default();
        let table = [
            (
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                Category::Browser,
            ),
            (
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
                Category::Browser,
            ),
            (
                r"C:\Program Files\Mozilla Firefox\firefox.exe",
                Category::Browser,
            ),
            (
                r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal\WindowsTerminal.exe",
                Category::TerminalOrIde,
            ),
            (r"C:\Windows\System32\cmd.exe", Category::TerminalOrIde),
            (
                r"C:\Program Files\PowerShell\7\pwsh.exe",
                Category::TerminalOrIde,
            ),
            (
                r"C:\Users\u\AppData\Local\Programs\Microsoft VS Code\Code.exe",
                Category::TerminalOrIde,
            ),
            (
                r"C:\Program Files\JetBrains\RustRover\bin\rustrover64.exe",
                Category::TerminalOrIde,
            ),
            (
                r"C:\Program Files\Navak\navak-app.exe",
                Category::TerminalOrIde,
            ),
            (
                r"C:\Users\u\AppData\Local\exodus\Exodus.exe",
                Category::Finance,
            ),
            (
                r"C:\Program Files\MetaTrader 5\terminal64.exe",
                Category::Finance,
            ),
            (r"C:\Windows\explorer.exe", Category::BroadPower),
            (r"C:\Windows\regedit.exe", Category::BroadPower),
            (
                r"C:\Program Files\KeePassXC\KeePassXC.exe",
                Category::Forbidden,
            ),
            (
                r"C:\Program Files\Bitwarden\Bitwarden.exe",
                Category::Forbidden,
            ),
            (r"C:\Windows\System32\consent.exe", Category::Forbidden),
            (r"C:\Windows\System32\notepad.exe", Category::Other),
        ];
        for (path, expected) in table {
            assert_eq!(c.categorize(&app(path)), expected, "{path}");
        }
        let signed = AppId::new(r"C:\Apps\wallet\app.exe", Some("Ledger SAS"));
        assert_eq!(c.categorize(&signed), Category::Finance);
    }

    #[test]
    fn category_caps_lower_the_granted_level() {
        let (mut authority, reader) = table();
        let now = Instant::now();
        let chrome = app(r"C:\x\chrome.exe");
        let decision = authority.grant(&chrome, AccessLevel::Full, now).unwrap();
        assert_eq!(decision.level, AccessLevel::View);
        assert_eq!(decision.lowered_from, Some(AccessLevel::Full));
        // set_value into a browser is refused by the category cap.
        assert_eq!(
            reader.check(&chrome, AccessLevel::Full, now),
            Err(DesktopError::CategoryCeiling {
                category: Category::Browser,
                ceiling: AccessLevel::View
            })
        );
        assert_eq!(
            reader.check(&chrome, AccessLevel::View, now),
            Ok(AccessLevel::View)
        );

        // Typing into a terminal is refused; clicking is allowed.
        let term = app(r"C:\x\WindowsTerminal.exe");
        assert_eq!(
            authority
                .grant(&term, AccessLevel::Full, now)
                .unwrap()
                .level,
            AccessLevel::Click
        );
        assert!(matches!(
            reader.check(&term, AccessLevel::Full, now),
            Err(DesktopError::CategoryCeiling { .. })
        ));
        assert_eq!(
            reader.check(&term, AccessLevel::Click, now),
            Ok(AccessLevel::Click)
        );

        let wallet = app(r"C:\x\exodus.exe");
        assert_eq!(
            authority
                .grant(&wallet, AccessLevel::Click, now)
                .unwrap()
                .level,
            AccessLevel::View
        );
        assert!(reader.check(&wallet, AccessLevel::Click, now).is_err());

        let explorer = app(r"C:\Windows\explorer.exe");
        let d = authority.grant(&explorer, AccessLevel::Full, now).unwrap();
        assert_eq!((d.level, d.lowered_from), (AccessLevel::Full, None));
        assert_eq!(d.category.warning_key(), Some("desktop.warn.broad"));
    }

    #[test]
    fn forbidden_apps_cannot_be_granted() {
        let (mut authority, reader) = table();
        let keepass = app(r"C:\x\keepass.exe");
        let now = Instant::now();
        assert_eq!(
            authority.grant(&keepass, AccessLevel::View, now),
            Err(DesktopError::Forbidden("keepass".into()))
        );
        assert_eq!(
            reader.check(&keepass, AccessLevel::View, now),
            Err(DesktopError::Forbidden("keepass".into()))
        );
    }

    #[test]
    fn user_deny_list_forbids_and_applies_to_existing_grants() {
        let (mut authority, reader) = table();
        let now = Instant::now();
        let telegram = app(r"C:\Users\u\AppData\Roaming\Telegram Desktop\Telegram.exe");
        authority.grant(&telegram, AccessLevel::Full, now).unwrap();
        assert!(reader.check(&telegram, AccessLevel::Full, now).is_ok());
        authority.set_categorizer(Categorizer::with_user_forbidden(["Telegram.exe"]));
        assert_eq!(reader.categorize(&telegram), Category::Forbidden);
        assert!(matches!(
            reader.check(&telegram, AccessLevel::View, now),
            Err(DesktopError::Forbidden(_))
        ));
        // A full path entry works too.
        let c = Categorizer::with_user_forbidden([r"C:/Tools/Thing.exe"]);
        assert_eq!(
            c.categorize(&app(r"c:\tools\thing.exe")),
            Category::Forbidden
        );
        assert_eq!(c.categorize(&app(r"c:\other\thing2.exe")), Category::Other);
    }

    #[test]
    fn no_grant_means_refusal() {
        let (_authority, reader) = table();
        assert_eq!(
            reader.check(
                &app(r"C:\Windows\notepad.exe"),
                AccessLevel::View,
                Instant::now()
            ),
            Err(DesktopError::NotGranted("notepad".into()))
        );
    }

    #[test]
    fn a_service_built_table_does_not_grant_in_the_engine_table() {
        let (_engine_authority, engine_reader) = table();
        let (mut rogue, _) = table();
        let notepad = app(r"C:\Windows\notepad.exe");
        let now = Instant::now();
        rogue.grant(&notepad, AccessLevel::Full, now).unwrap();
        assert!(matches!(
            engine_reader.check(&notepad, AccessLevel::View, now),
            Err(DesktopError::NotGranted(_))
        ));
    }

    #[test]
    fn grants_lapse_after_idle_time_and_use_keeps_them_alive() {
        let (mut authority, reader) = table();
        let notepad = app(r"C:\Windows\notepad.exe");
        let t0 = Instant::now();
        authority.grant(&notepad, AccessLevel::Full, t0).unwrap();
        let hour = Duration::from_secs(3600);
        assert!(reader.check(&notepad, AccessLevel::Full, t0 + hour).is_ok());
        // Used at 1 h, so still valid at 2 h 59 min.
        assert!(
            reader
                .check(
                    &notepad,
                    AccessLevel::Full,
                    t0 + 3 * hour - Duration::from_secs(60)
                )
                .is_ok()
        );
        assert_eq!(
            reader.level(&notepad, t0 + 3 * hour),
            Some(AccessLevel::Full)
        );
        let late = t0 + 5 * hour;
        assert_eq!(reader.level(&notepad, late), None);
        assert_eq!(
            reader.check(&notepad, AccessLevel::View, late),
            Err(DesktopError::GrantExpired("notepad".into()))
        );
        // Lapsed grants are gone, not revived by time running backwards.
        assert!(matches!(
            reader.check(&notepad, AccessLevel::View, t0),
            Err(DesktopError::NotGranted(_))
        ));
    }

    #[test]
    fn revoke_removes_access() {
        let (mut authority, reader) = table();
        let notepad = app(r"C:\Windows\notepad.exe");
        let paint = app(r"C:\Windows\mspaint.exe");
        let now = Instant::now();
        authority.grant(&notepad, AccessLevel::Click, now).unwrap();
        authority.grant(&paint, AccessLevel::Click, now).unwrap();
        assert_eq!(
            reader.check(&notepad, AccessLevel::Full, now),
            Err(DesktopError::LevelTooLow {
                needed: AccessLevel::Full,
                granted: AccessLevel::Click
            })
        );
        assert!(authority.revoke(&notepad));
        assert!(!authority.revoke(&notepad));
        assert!(reader.check(&notepad, AccessLevel::View, now).is_err());
        assert!(
            authority
                .reader()
                .check(&paint, AccessLevel::View, now)
                .is_ok()
        );
        authority.revoke_all();
        assert!(reader.check(&paint, AccessLevel::View, now).is_err());
    }

    #[test]
    fn levels_parse_and_order() {
        assert!(AccessLevel::View < AccessLevel::Click && AccessLevel::Click < AccessLevel::Full);
        for l in [AccessLevel::View, AccessLevel::Click, AccessLevel::Full] {
            assert_eq!(AccessLevel::parse(l.as_str()), Some(l));
        }
        assert_eq!(AccessLevel::parse("admin"), None);
    }
}
