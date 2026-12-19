//! `navak-app`: the desktop window of Navak.
//!
//! `navak-app --server=https://host[:port]` opens a read-only viewer of that engine.
//! The owner enters the pairing code inside the window.
//!
//! Usage: `navak-app [--measure-startup] [--bench-scroll]
//! [--select=first|last|next|previous|next-waiting,…] [--search=<query>] [--act=<step>,…]
//! [--feed-act=<step>,…] [--bench-feed] [--composer-act=<step>,…] [--bench-composer]
//! [--group=state|project] [--no-focus]
//! [--no-engine-start] [--theme=system|dark|light|contrast]
//! [--accent=navak|system] [--density=compact|default|comfortable]`.
//! With
//! `--measure-startup` the window prints
//! `FIRST_FRAME in_process_ms=<n> unix_ns=<n>` once its first frame is
//! presented and exits with 0; it does not connect to the engine. With
//! `--no-focus` the window opens without taking focus from the active window
//! (for measurements on a machine that is in use). With `--no-engine-start`
//! the window never starts the engine itself, it only connects and retries
//! (for tests and measurements next to a real installation). With
//! `--bench-scroll` the window scrolls its session list from top to end and
//! back once the list is in, prints frame times and memory
//! (`navak_app::scroll_bench`) and exits; point it at a stand-in engine
//! (`NAVAK_PIPE`, `examples/fake_engine.rs`). `--select` runs the panel's
//! keyboard commands in order once the list is in and prints the selected
//! and visible rows after each (`navak_app::select_probe`); `--search` types a
//! query into the panel's search field and prints what it found and how long
//! the search took (`navak_app::search_probe`); `--act` runs the panel's
//! session actions (pin, rename, archive, undo, …) with the handlers their
//! keys run and prints how each ended (`navak_app::act_probe`); `--group` picks
//! the list's grouping. `--feed-act` runs steps on the session feed once a
//! feed is shown (`--act=pick:<title>` opens one) and prints its state after
//! each (`navak_app::feed_view::probe`); `--bench-feed` scrolls the open
//! feed through its history, follows a stream and prints frame times and
//! memory (`navak_app::feed_view::bench`). `--composer-act` runs steps on
//! the message field once a session is open and prints its state after each
//! (`navak_app::composer_view::probe`); `--bench-composer` types, pastes 1 MiB
//! and prints handler and frame times (`navak_app::composer_view::bench`).
//! `--queue-act` runs steps on the message queue over the field once a
//! session is open and prints its state after each
//! (`navak_app::queue_view::probe`).
//! `--requests-act` runs steps on the request card once one shows and prints
//! its state after each (`navak_app::requests_view::probe`); it runs only
//! with `NAVAK_PIPE` set to a pipe of its own, `--no-engine-start`, and the
//! stand-in engine on that pipe.
//! `--tasks-act` runs steps on the task strip and the next-step button once
//! the feed shows rows (`navak_app::tasks_view::probe`).
//! `--palette-act` runs steps on the command palette, the keys screen and the
//! focus ring once the list is in (`navak_app::palette_view::probe`).
//! `--split-act` runs steps on the split window once the list is in and the
//! saved layout is back (`navak_app::split::probe`).
//! `--update-act` checks, applies and reports updates by itself
//! (`navak_app::update::probe`); it runs only with `NAVAK_HOME` set, so it
//! never touches the user's own data.
//! `--theme` picks
//! the theme for this run instead of following Windows (the default) until
//! the setting exists; screenshots of both themes use it. `--density` does
//! the same for the density (default: standard), `--accent` for the accent
//! (default: Navak's own; `system` reads and adapts the Windows accent). Type, colours and
//! components are checked in the gallery (`navak-gallery`), not here.
//!
//! One window runs per engine pipe: a second start asks the first window to
//! show itself and exits with 0 (`navak_app::window_request`). The window
//! prints `WINDOW_REQUEST <start|show> <kind>` for each request it takes and
//! `WINDOW_REQUEST file <name>` once, with the name of its request file.
//! Measurements and scripted checks (`--measure-startup`, `--bench-*`,
//! `--select`, `--search`, `--*act`) stay out of it.
//!
//! Nothing is read from disk, the engine or the network before the first
//! frame: the only system query is the user's preferred languages (the light
//! or dark app mode comes from the window, which GPUI has already asked). The
//! themes are compiled in. The link to the engine (`NAVAK_PIPE` or the
//! per-user pipe) starts after the first frame.

// Release builds are GUI programs without a console window; redirected
// standard output still works, which is what the startup measurement uses.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod remote_window;

use std::{cell::Cell, process::ExitCode, rc::Rc, time::Instant};

use gpui_kit::{
    AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, component::TitleBar, px,
    size,
};

use navak_app::{
    act_probe::{ActProbe, ActStep},
    assets::NavakAssets,
    composer_view::bench::ComposerBench,
    composer_view::probe::{ComposerProbe, ComposerStep},
    feed_view::bench::FeedBench,
    feed_view::probe::{FeedProbe, FeedStep},
    i18n::Language,
    requests_view::probe::{RequestsProbe, RequestsStep},
    scroll_bench::ScrollBench,
    search_probe::SearchProbe,
    select_probe::{SelectProbe, SelectStep},
    sessions::Grouping,
    sidebar,
    startup::FirstFrameProbe,
    theme,
    theme::{AccentChoice, Density, ThemeChoice, ThemeDataError},
    window::MainWindow,
    window_request::{
        self,
        serve::{Claim, SingleWindow},
    },
};

/// Parsed command line.
struct Args {
    server: Option<remote_window::Server>,
    measure_startup: bool,
    bench_scroll: bool,
    select: Option<Vec<SelectStep>>,
    search: Option<String>,
    act: Option<Vec<ActStep>>,
    feed_act: Option<Vec<FeedStep>>,
    bench_feed: bool,
    composer_act: Option<Vec<ComposerStep>>,
    bench_composer: bool,
    requests_act: Option<Vec<RequestsStep>>,
    grouping: Grouping,
    no_focus: bool,
    /// The window never activates and sits past the desktop's edge, for
    /// scripted checks while the owner works (`--offscreen` or
    /// `NAVAK_TEST_OFFSCREEN=1`).
    offscreen: bool,
    no_engine_start: bool,
    theme: ThemeChoice,
    accent: AccentChoice,
    /// The cast of the neutrals, when given on the command line.
    tint: Option<navak_app::theme::Tint>,
    /// `--theme` and `--accent` were given: they win over the saved look.
    theme_given: bool,
    accent_given: bool,
    density: Density,
    queue_act: Option<Vec<navak_app::queue_view::probe::QueueStep>>,
    switches_act: Option<Vec<navak_app::switches_view::probe::SwitchStep>>,
    tasks_act: Option<Vec<navak_app::tasks_view::probe::TasksStep>>,
    panel_act: Option<Vec<navak_app::side_panel::probe::PanelStep>>,
    changes_act: Option<Vec<navak_app::changes_view::probe::ChangesStep>>,
    files_act: Option<Vec<navak_app::files_view::probe::FilesStep>>,
    handoff_act: Option<Vec<navak_app::handoff::probe::HandoffStep>>,
    term_act: Option<Vec<navak_app::terminal_view::probe::TermStep>>,
    palette_act: Option<Vec<navak_app::palette_view::probe::PaletteStep>>,
    split_act: Option<Vec<navak_app::split::probe::SplitStep>>,
    update_act: Option<Vec<navak_app::update::probe::UpdateStep>>,
}

/// Size of the window at 100 %, in logical pixels.
const WINDOW_SIZE: (f32, f32) = (1100., 720.);
/// Another size for check runs off screen (`1600x900`): pictures of a wide
/// window.
const WINDOW_SIZE_ENV: &str = "NAVAK_TEST_WINDOW_SIZE";

/// `<width>x<height>` in logical pixels, each at least the window's
/// smallest size.
fn parse_window_size(text: &str) -> Option<(f32, f32)> {
    let (width, height) = text.trim().split_once(['x', 'X'])?;
    let width: f32 = width.trim().parse().ok()?;
    let height: f32 = height.trim().parse().ok()?;
    (width >= 640. && height >= 400. && width <= 8192. && height <= 8192.)
        .then_some((width, height))
}

/// The window's size: [`WINDOW_SIZE`], or the one a check run off screen
/// asks for.
fn window_size(offscreen: bool) -> (f32, f32) {
    std::env::var(WINDOW_SIZE_ENV)
        .ok()
        .filter(|_| offscreen)
        .and_then(|text| parse_window_size(&text))
        .unwrap_or(WINDOW_SIZE)
}

/// The native handle of `window` and its size at 100 % in device pixels.
fn offscreen_target(window: &gpui_kit::Window, size: (f32, f32)) -> Option<(isize, i32, i32)> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // Spelled out: `Window` has an inherent `window_handle` of its own.
    let hwnd = match HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => {
            tracing::warn!("no window handle to park off screen");
            return None;
        }
    };
    let scale = window.scale_factor();
    let width = (size.0 * scale).round() as i32;
    let height = (size.1 * scale).round() as i32;
    Some((hwnd, width, height))
}

/// Shows the window `hwnd`, created hidden, past the desktop's edge as a
/// tool window that never activates; a failure only goes to the log, the
/// check still runs.
fn park_offscreen(hwnd: isize, width: i32, height: i32) {
    if let Err(error) = navak_win::window::park_offscreen(hwnd, width, height) {
        tracing::warn!(%error, "cannot park the window off screen");
    }
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        server: None,
        measure_startup: false,
        bench_scroll: false,
        select: None,
        search: None,
        act: None,
        feed_act: None,
        bench_feed: false,
        composer_act: None,
        bench_composer: false,
        requests_act: None,
        grouping: Grouping::Overview,
        no_focus: false,
        offscreen: false,
        no_engine_start: false,
        theme: ThemeChoice::System,
        accent: AccentChoice::Navak,
        tint: None,
        theme_given: false,
        accent_given: false,
        density: Density::Standard,
        queue_act: None,
        switches_act: None,
        tasks_act: None,
        panel_act: None,
        changes_act: None,
        files_act: None,
        handoff_act: None,
        term_act: None,
        palette_act: None,
        split_act: None,
        update_act: None,
    };
    for arg in args {
        match arg.as_str() {
            other if other.starts_with("--server=") => {
                if parsed.server.is_some() {
                    return Err("choose one server per window".into());
                }
                parsed.server = Some(
                    remote_window::Server::parse(&other["--server=".len()..])
                        .ok_or("--server needs an exact https://host[:port] origin")?,
                );
            }
            "--measure-startup" => parsed.measure_startup = true,
            "--bench-scroll" => parsed.bench_scroll = true,
            "--bench-feed" => parsed.bench_feed = true,
            "--bench-composer" => parsed.bench_composer = true,
            other if other.starts_with("--composer-act=") => {
                let chain = &other["--composer-act=".len()..];
                parsed.composer_act = Some(
                    ComposerStep::parse_chain(chain)
                        .map_err(|error| format!("--composer-act: {error}"))?,
                );
            }
            other if other.starts_with("--requests-act=") => {
                let chain = &other["--requests-act=".len()..];
                // The chain may carry typed text: the error does not repeat it.
                parsed.requests_act = Some(
                    RequestsStep::parse_chain(chain)
                        .ok_or_else(|| "unknown --requests-act step".to_owned())?,
                );
            }
            other if other.starts_with("--feed-act=") => {
                let chain = &other["--feed-act=".len()..];
                parsed.feed_act = Some(
                    FeedStep::parse_chain(chain)
                        .ok_or_else(|| format!("unknown --feed-act step in: {chain}"))?,
                );
            }
            other if other.starts_with("--queue-act=") => {
                let chain = &other["--queue-act=".len()..];
                parsed.queue_act = Some(
                    navak_app::queue_view::probe::QueueStep::parse_chain(chain)
                        .map_err(|error| format!("--queue-act: {error}"))?,
                );
            }
            other if other.starts_with("--switches-act=") => {
                let chain = &other["--switches-act=".len()..];
                parsed.switches_act = Some(
                    navak_app::switches_view::probe::SwitchStep::parse_chain(chain)
                        .map_err(|error| format!("--switches-act: {error}"))?,
                );
            }
            other if other.starts_with("--tasks-act=") => {
                let chain = &other["--tasks-act=".len()..];
                // The chain may carry typed text: the error does not repeat it.
                parsed.tasks_act = Some(
                    navak_app::tasks_view::probe::TasksStep::parse_chain(chain)
                        .map_err(|_| "unknown --tasks-act step".to_owned())?,
                );
            }
            other if other.starts_with("--panel-act=") => {
                let chain = &other["--panel-act=".len()..];
                parsed.panel_act = Some(
                    navak_app::side_panel::probe::PanelStep::parse_chain(chain)
                        .map_err(|error| format!("--panel-act: {error}"))?,
                );
            }
            other if other.starts_with("--changes-act=") => {
                let chain = &other["--changes-act=".len()..];
                // The chain may carry typed text: the error does not repeat it.
                parsed.changes_act = Some(
                    navak_app::changes_view::probe::ChangesStep::parse_chain(chain)
                        .map_err(|error| format!("--changes-act: {error}"))?,
                );
            }
            other if other.starts_with("--files-act=") => {
                let chain = &other["--files-act=".len()..];
                // The chain may carry typed text: the error does not repeat it.
                parsed.files_act = Some(
                    navak_app::files_view::probe::FilesStep::parse_chain(chain)
                        .map_err(|error| format!("--files-act: {error}"))?,
                );
            }
            other if other.starts_with("--handoff-act=") => {
                let chain = &other["--handoff-act=".len()..];
                // The chain may carry typed text: the error does not repeat it.
                parsed.handoff_act = Some(
                    navak_app::handoff::probe::HandoffStep::parse_chain(chain)
                        .map_err(|error| format!("--handoff-act: {error}"))?,
                );
            }
            other if other.starts_with("--term-act=") => {
                let chain = &other["--term-act=".len()..];
                // The chain may carry typed text: the error does not repeat it.
                parsed.term_act = Some(
                    navak_app::terminal_view::probe::TermStep::parse_chain(chain)
                        .map_err(|error| format!("--term-act: {error}"))?,
                );
            }
            other if other.starts_with("--palette-act=") => {
                let chain = &other["--palette-act=".len()..];
                // The chain may carry typed text: the error does not repeat it.
                parsed.palette_act = Some(
                    navak_app::palette_view::probe::PaletteStep::parse_chain(chain)
                        .map_err(|error| format!("--palette-act: {error}"))?,
                );
            }
            other if other.starts_with("--split-act=") => {
                let chain = &other["--split-act=".len()..];
                // The chain may carry typed text: the error does not repeat it.
                parsed.split_act = Some(
                    navak_app::split::probe::SplitStep::parse_chain(chain)
                        .map_err(|error| format!("--split-act: {error}"))?,
                );
            }
            other if other.starts_with("--update-act=") => {
                let chain = &other["--update-act=".len()..];
                parsed.update_act = Some(
                    navak_app::update::probe::UpdateStep::parse_chain(chain)
                        .map_err(|error| format!("--update-act: {error}"))?,
                );
            }
            "--group=state" => parsed.grouping = Grouping::State,
            "--group=project" => parsed.grouping = Grouping::Project,
            "--group=overview" => parsed.grouping = Grouping::Overview,
            other if other.starts_with("--select=") => {
                let chain = &other["--select=".len()..];
                parsed.select = Some(
                    SelectStep::parse_chain(chain)
                        .ok_or_else(|| format!("unknown --select step in: {chain}"))?,
                );
            }
            other if other.starts_with("--act=") => {
                let chain = &other["--act=".len()..];
                parsed.act = Some(
                    ActStep::parse_chain(chain)
                        .ok_or_else(|| format!("unknown --act step in: {chain}"))?,
                );
            }
            other if other.starts_with("--search=") => {
                let query = &other["--search=".len()..];
                if query.trim().is_empty() {
                    return Err("--search needs a query".to_owned());
                }
                parsed.search = Some(query.to_owned());
            }
            "--no-focus" => parsed.no_focus = true,
            "--offscreen" => parsed.offscreen = true,
            "--no-engine-start" => parsed.no_engine_start = true,
            "--theme=system" => (parsed.theme, parsed.theme_given) = (ThemeChoice::System, true),
            "--theme=dark" => (parsed.theme, parsed.theme_given) = (ThemeChoice::Dark, true),
            "--theme=light" => (parsed.theme, parsed.theme_given) = (ThemeChoice::Light, true),
            "--theme=contrast" => {
                (parsed.theme, parsed.theme_given) = (ThemeChoice::HighContrast, true);
            }
            other if other.starts_with("--accent=") => {
                let name = &other["--accent=".len()..];
                parsed.accent = navak_app::look::accent_of(name)
                    .ok_or_else(|| format!("unknown accent: {name}"))?;
                parsed.accent_given = true;
            }
            other if other.starts_with("--tint=") => {
                let name = &other["--tint=".len()..];
                parsed.tint = Some(
                    navak_app::look::tint_of(name)
                        .ok_or_else(|| format!("unknown tint: {name}"))?,
                );
            }
            "--density=compact" => parsed.density = Density::Compact,
            "--density=default" => parsed.density = Density::Standard,
            "--density=comfortable" => parsed.density = Density::Comfortable,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if parsed.server.is_some() && parsed.is_check_run() {
        return Err("local window probes require a local engine".into());
    }
    Ok(parsed)
}

impl Args {
    /// Whether this run is a measurement or a scripted check that ends by
    /// itself. Such a run stays out of "one window per engine": it neither
    /// claims the window nor gives way to a running one, so a check never
    /// raises the owner's window and a running window never cancels a check.
    fn is_check_run(&self) -> bool {
        self.measure_startup
            || self.bench_scroll
            || self.bench_feed
            || self.bench_composer
            || self.select.is_some()
            || self.search.is_some()
            || self.act.is_some()
            || self.feed_act.is_some()
            || self.composer_act.is_some()
            || self.requests_act.is_some()
            || self.queue_act.is_some()
            || self.switches_act.is_some()
            || self.tasks_act.is_some()
            || self.panel_act.is_some()
            || self.changes_act.is_some()
            || self.files_act.is_some()
            || self.handoff_act.is_some()
            || self.term_act.is_some()
            || self.palette_act.is_some()
            || self.split_act.is_some()
            || self.update_act.is_some()
    }
}

/// Whether the request card check may run with the pipe from the
/// environment (`env_pipe`), the per-user pipe (`default_pipe`) and
/// `--no-engine-start`. Its steps answer requests for real, so it runs only
/// on a pipe set for it, never the user's own, and with no engine the
/// window could start itself; the check then also wants the stand-in
/// engine on the other end (`requests_view::probe`).
fn diagnostic_channel(
    env_pipe: Option<&str>,
    default_pipe: &str,
    no_engine_start: bool,
) -> Result<(), String> {
    match env_pipe {
        Some(pipe) if !pipe.is_empty() && pipe != default_pipe && no_engine_start => Ok(()),
        _ => Err(
            "--requests-act needs NAVAK_PIPE set to a pipe of its own and --no-engine-start"
                .to_owned(),
        ),
    }
}

fn main() -> ExitCode {
    if let Some(code) = navak_app::install_hooks::run_from_args() {
        return code;
    }
    let process_start = Instant::now();
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("navak-app: {message}");
            return ExitCode::from(2);
        }
    };
    run(args, process_start)
}

fn run(args: Args, process_start: Instant) -> ExitCode {
    // One window per engine (the scope is the engine's pipe, so a test on a
    // pipe of its own has a window of its own). Before anything else: a
    // second start only asks the first window to show itself and leaves.
    let mut single = None;
    let check_run = args.is_check_run();
    if !check_run && args.server.is_none() {
        let data_dir = navak_core::paths::Paths::from_env()
            .ok()
            .map(|paths| paths.data_dir().to_path_buf());
        match window_request::serve::claim(&navak_ipc::pipe_name(), data_dir) {
            Claim::First(claimed) => single = Some(claimed),
            Claim::AlreadyRunning => return ExitCode::SUCCESS,
            Claim::Failed(reason) => {
                eprintln!("navak-app: cannot claim the window, opening anyway: {reason}");
            }
        }
    }
    let requests = single.as_mut().and_then(SingleWindow::take_requests);
    let request_dir = single.as_ref().and_then(SingleWindow::request_file);
    let serve_requests = single.is_some();
    let probe = args
        .measure_startup
        .then(|| FirstFrameProbe::new(process_start));
    let offscreen =
        args.offscreen || std::env::var("NAVAK_TEST_OFFSCREEN").is_ok_and(|value| value == "1");
    let focus = probe.is_none() && !args.no_focus && !offscreen;
    let window_size = window_size(offscreen);
    let launch_engine = !args.no_engine_start;
    let bench_scroll = args.bench_scroll;
    let grouping = args.grouping;
    let select = args.select.map(SelectProbe::new);
    let search = args.search.as_deref().map(SearchProbe::new);
    let act = args.act.map(ActProbe::new);
    let feed_probe = args.feed_act.map(FeedProbe::new);
    let bench_feed = args.bench_feed;
    let composer_probe = args.composer_act.map(ComposerProbe::new);
    let bench_composer = args.bench_composer;
    if args.requests_act.is_some() {
        let pipe = std::env::var(navak_ipc::PIPE_ENV).ok();
        if let Err(message) = diagnostic_channel(
            pipe.as_deref(),
            &navak_ipc::default_pipe_name(),
            args.no_engine_start,
        ) {
            eprintln!("navak-app: {message}");
            return ExitCode::from(2);
        }
    }
    let requests_probe = args.requests_act.map(RequestsProbe::new);
    if args.update_act.is_some()
        && std::env::var_os(navak_core::paths::HOME_OVERRIDE_ENV).is_none_or(|v| v.is_empty())
    {
        eprintln!("navak-app: --update-act needs NAVAK_HOME set to a folder of its own");
        return ExitCode::from(2);
    }
    let update_probe = args
        .update_act
        .map(navak_app::update::probe::UpdateProbe::new);
    // The look the user chose last time, unless the command line names one.
    // Check runs never write it: their choices are the script's, not the user's.
    let look_path = navak_core::paths::Paths::from_env()
        .ok()
        .map(|paths| navak_app::look::path_in(paths.data_dir()));
    let saved = look_path
        .as_deref()
        .map(navak_app::look::read)
        .unwrap_or_default();
    let theme_choice = if args.theme_given {
        args.theme
    } else {
        saved.theme.unwrap_or(args.theme)
    };
    let accent = if args.accent_given {
        args.accent
    } else {
        saved.accent.unwrap_or(args.accent)
    };
    let tint = args.tint.or(saved.tint).unwrap_or_default();
    let look_path = look_path.filter(|_| !check_run);
    let density = args.density;
    let queue_probe = args
        .queue_act
        .map(navak_app::queue_view::probe::QueueProbe::new);
    let switches_probe = args
        .switches_act
        .map(navak_app::switches_view::probe::SwitchesProbe::new);
    let tasks_probe = args
        .tasks_act
        .map(navak_app::tasks_view::probe::TasksProbe::new);
    let panel_probe = args
        .panel_act
        .map(navak_app::side_panel::probe::PanelProbe::new);
    let changes_probe = args
        .changes_act
        .map(navak_app::changes_view::probe::ChangesProbe::new);
    let files_probe = args
        .files_act
        .map(navak_app::files_view::probe::FilesProbe::new);
    let handoff_steps = args.handoff_act;
    let term_steps = args.term_act;
    let palette_probe = args
        .palette_act
        .map(navak_app::palette_view::probe::PaletteProbe::new);
    let split_probe = args.split_act.map(navak_app::split::probe::SplitProbe::new);
    let language = Language::detect();
    let strings = language.strings();
    let themes = match theme::embedded_themes() {
        Ok(themes) => themes,
        Err(error) => return theme_failure(&error),
    };

    let failed = Rc::new(Cell::new(false));
    let failed_in_app = failed.clone();
    gpui_kit::application()
        .with_assets(NavakAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            // Before the theme: its type scale names the faces that loaded.
            theme::fonts::register(cx);
            gpui_kit::component::set_locale(language.code());
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(window_size.0), px(window_size.1)),
                    cx,
                ))),
                window_min_size: Some(size(px(640.), px(400.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(match &args.server {
                        Some(server) => {
                            format!("{} · {}", strings.app_name, server.address()).into()
                        }
                        None => strings.app_name.into(),
                    }),
                    ..TitleBar::title_bar_options()
                }),
                // Measurement runs happen while the owner works on this
                // machine: show the window but leave focus where it is.
                focus,
                // Off screen it is created hidden and shown by
                // `park_offscreen` once it sits past the desktop's edge.
                show: !offscreen,
                ..TitleBar::window_options()
            };
            let prepare = move |window: &mut gpui_kit::Window, cx: &mut gpui_kit::App| {
                if let Some((hwnd, width, height)) = offscreen
                    .then(|| offscreen_target(window, window_size))
                    .flatten()
                {
                    // From a task of its own, outside every update: moving
                    // the window sends `WM_SIZE`, and GPUI drops a resize
                    // that arrives while the app or the window is borrowed
                    // (the window kept its first, larger layout).
                    cx.spawn(async move |_| park_offscreen(hwnd, width, height))
                        .detach();
                }
                // Before the root view exists, so the first frame already
                // has the right theme; the window knows the system mode.
                theme::install(themes, theme_choice, density, window.appearance(), cx);
                theme::set_tint(tint, cx);
                theme::set_accent(accent, cx);
            };
            if let Some(server) = args.server {
                let remote = gpui_kit::open_window(options, cx, |window, cx| {
                    prepare(window, cx);
                    cx.new(|cx| remote_window::RemoteWindow::new(server, language, window, cx))
                });
                if let Err(error) = remote {
                    eprintln!("navak-app: failed to open the server window: {error:#}");
                    failed_in_app.set(true);
                    cx.quit();
                }
                return;
            }
            sidebar::bind_keys(cx);
            navak_app::feed_view::bind_keys(cx);
            navak_app::composer_view::bind_keys(cx);
            navak_app::queue_view::bind_keys(cx);
            navak_app::requests_view::bind_keys(cx);
            navak_app::switches_view::bind_keys(cx);
            navak_app::tasks_view::bind_keys(cx);
            navak_app::side_panel::view::bind_keys(cx);
            navak_app::changes_view::bind_keys(cx);
            navak_app::files_view::bind_keys(cx);
            navak_app::terminal_view::bind_keys(cx);
            navak_app::outbox::view::bind_keys(cx);
            navak_app::schedule::view::bind_keys(cx);
            navak_app::history_search::view::bind_keys(cx);
            navak_app::limits::view::bind_keys(cx);
            navak_app::rules::view::bind_keys(cx);
            navak_app::knowledge::view::bind_keys(cx);
            navak_app::replies::view::bind_keys(cx);
            navak_app::settings_view::bind_keys(cx);
            cx.bind_keys(navak_app::handoff::view::bindings());
            navak_app::commands::keymap::bind_keys(cx);
            navak_app::split::bind_keys(cx);
            cx.bind_keys(navak_app::new_session::view::bindings());
            navak_app::look::bind(
                look_path.clone(),
                navak_app::look::Saved {
                    theme: args.theme_given.then_some(args.theme),
                    accent: args.accent_given.then_some(args.accent),
                    tint: args.tint,
                },
                cx,
            );

            let opened = gpui_kit::open_window(options, cx, |window, cx| {
                prepare(window, cx);
                // The taskbar badge, only on a window the owner sees.
                let badge_hwnd = (!offscreen)
                    .then(|| offscreen_target(window, window_size))
                    .flatten()
                    .map(|(hwnd, _, _)| hwnd);
                let main = cx.new(|cx| {
                    MainWindow::new(strings, probe, probe.is_none(), launch_engine, window, cx)
                        .with_scripted_input(check_run || offscreen)
                        .with_scroll_bench(bench_scroll.then(ScrollBench::new))
                        .with_select_probe(select)
                        .with_search_probe(search)
                        .with_act_probe(act)
                        .with_feed_checks(feed_probe, bench_feed.then(FeedBench::new), cx)
                        .with_composer_checks(
                            composer_probe,
                            bench_composer.then(ComposerBench::new),
                            cx,
                        )
                        .with_requests_probe(requests_probe, cx)
                        .with_grouping(grouping, cx)
                        .with_queue_checks(queue_probe, cx)
                        .with_switches_checks(switches_probe, cx)
                        .with_tasks_probe(tasks_probe, cx)
                        .with_panel_checks(panel_probe, cx)
                        .with_changes_checks(changes_probe, cx)
                        .with_files_checks(files_probe, cx)
                        .with_handoff_checks(handoff_steps, cx)
                        .with_terminal_checks(term_steps, cx)
                        .with_palette_checks(palette_probe, cx)
                        .with_split_checks(split_probe)
                        .with_update_checks(update_probe, cx)
                });
                if let Some(hwnd) = badge_hwnd {
                    let sidebar = main.read(cx).sidebar().clone();
                    navak_app::taskbar_badge::follow(&sidebar, hwnd, strings, cx);
                }
                main
            });
            match opened {
                Ok((window, main)) => {
                    if serve_requests {
                        window_request::serve::serve(
                            window,
                            &main,
                            requests,
                            request_dir,
                            focus,
                            cx,
                        );
                    }
                }
                Err(error) => {
                    eprintln!("navak-app: failed to open the window: {error:#}");
                    failed_in_app.set(true);
                    cx.quit();
                }
            }
        });
    // Held until here: the claim and its listener end with the window.
    drop(single);

    if failed.get() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// The compiled-in themes are covered by tests, so this is a build defect.
fn theme_failure(error: &ThemeDataError) -> ExitCode {
    eprintln!("navak-app: {error}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn a_check_run_may_ask_for_another_window_size() {
        assert_eq!(parse_window_size("1600x900"), Some((1600., 900.)));
        assert_eq!(parse_window_size(" 1280 X 800 "), Some((1280., 800.)));
        assert_eq!(
            parse_window_size("300x200"),
            None,
            "under the smallest size"
        );
        assert_eq!(parse_window_size("wide"), None);
        // Only off screen: a normal window keeps its size.
        assert_eq!(window_size(false), WINDOW_SIZE);
    }

    #[test]
    fn server_mode_uses_one_origin_and_excludes_local_window_probes() {
        let args = parse(&["--server=https://desk.test:8443", "--offscreen"]).unwrap();
        assert_eq!(
            args.server.as_ref().map(|s| s.address()),
            Some("https://desk.test:8443")
        );
        assert!(parse(&["--server=https://desk.test", "--select=first"]).is_err());
        assert!(parse(&["--server=https://desk.test", "--server=https://other.test"]).is_err());
        let error = parse(&["--server=https://desk.test/pair#c=private"])
            .err()
            .unwrap();
        assert!(!error.contains("private"));
    }

    #[test]
    fn no_arguments_open_a_normal_window() {
        assert!(!parse(&[]).map(|args| args.measure_startup).unwrap_or(true));
    }

    #[test]
    fn measure_startup_flag_is_recognised() {
        assert!(
            parse(&["--measure-startup"])
                .map(|args| args.measure_startup)
                .unwrap_or(false)
        );
    }

    #[test]
    fn no_focus_flag_is_recognised() {
        assert!(
            parse(&["--no-focus"])
                .map(|args| args.no_focus && !args.measure_startup)
                .unwrap_or(false)
        );
    }

    #[test]
    fn bench_scroll_flag_is_recognised() {
        assert!(
            parse(&["--bench-scroll"])
                .map(|args| args.bench_scroll)
                .unwrap_or(false)
        );
        assert!(!parse(&[]).map(|args| args.bench_scroll).unwrap_or(true));
    }

    #[test]
    fn select_and_group_flags_are_recognised() {
        let args = parse(&["--select=last,first", "--group=project"]);
        assert!(args.as_ref().is_ok_and(|args| {
            args.select == Some(vec![SelectStep::Last, SelectStep::First])
                && args.grouping == Grouping::Project
        }));
        assert!(parse(&["--select=bottom"]).is_err());
    }

    #[test]
    fn act_flag_takes_a_chain_of_steps() {
        let args = parse(&["--act=pin,rename:Новое имя,quit"]);
        assert!(args.as_ref().is_ok_and(|args| {
            args.act
                == Some(vec![
                    ActStep::Pin,
                    ActStep::Rename("Новое имя".to_owned()),
                    ActStep::Quit,
                ])
        }));
        assert!(parse(&["--act=pin,fly"]).is_err());
    }

    #[test]
    fn feed_flags_are_recognised() {
        let args = parse(&["--feed-act=top,card:-1,quit", "--bench-feed"]);
        assert!(args.as_ref().is_ok_and(|args| {
            args.bench_feed
                && args.feed_act == Some(vec![FeedStep::Top, FeedStep::Card(-1), FeedStep::Quit])
        }));
        assert!(parse(&["--feed-act=fly"]).is_err());
    }

    #[test]
    fn composer_flags_are_recognised() {
        let args = parse(&[
            "--composer-act=focus,type:привет,key:enter,quit",
            "--bench-composer",
        ]);
        assert!(args.as_ref().is_ok_and(|args| {
            args.bench_composer
                && args.composer_act
                    == Some(vec![
                        ComposerStep::Focus,
                        ComposerStep::Type("привет".to_owned()),
                        ComposerStep::Key("enter"),
                        ComposerStep::Quit,
                    ])
        }));
        assert!(parse(&["--composer-act=fly"]).is_err());
    }

    #[test]
    fn a_bad_composer_step_is_named_by_place_without_the_typed_text() {
        let error = parse(&["--composer-act=type:секрет-7f3a,fly"])
            .err()
            .unwrap_or_default();
        assert!(
            !error.contains("секрет-7f3a"),
            "the error printed the text of a type step: {error}"
        );
        assert!(error.contains('2'), "the error names the bad step: {error}");
    }

    #[test]
    fn requests_flag_takes_a_chain_without_echoing_it() {
        let args = parse(&["--requests-act=focus:card,key:enter,quit"]);
        assert!(args.as_ref().is_ok_and(|args| {
            args.requests_act
                == Some(vec![
                    RequestsStep::Focus(true),
                    RequestsStep::Key("enter"),
                    RequestsStep::Quit,
                ])
        }));
        let error = parse(&["--requests-act=reason:секрет-9b1,fly"])
            .err()
            .unwrap_or_default();
        assert!(
            !error.is_empty() && !error.contains("секрет-9b1"),
            "{error}"
        );
    }

    #[test]
    fn the_request_check_runs_only_on_its_own_pipe() {
        let user = r"\\.\pipe\navak-user";
        let test = r"\\.\pipe\navak-requests-check-1";
        assert!(diagnostic_channel(None, user, true).is_err(), "no pipe set");
        assert!(diagnostic_channel(Some(""), user, true).is_err(), "empty");
        assert!(
            diagnostic_channel(Some(user), user, true).is_err(),
            "the user's own engine"
        );
        assert!(
            diagnostic_channel(Some(test), user, false).is_err(),
            "the window could start an engine of its own"
        );
        assert!(diagnostic_channel(Some(test), user, true).is_ok());
    }

    #[test]
    fn no_engine_start_flag_is_recognised() {
        assert!(
            parse(&["--no-engine-start"])
                .map(|args| args.no_engine_start)
                .unwrap_or(false)
        );
        assert!(!parse(&[]).map(|args| args.no_engine_start).unwrap_or(true));
    }

    #[test]
    fn theme_flag_picks_the_theme() {
        let theme = |args: &[&str]| parse(args).map(|args| args.theme).ok();
        assert_eq!(theme(&[]), Some(ThemeChoice::System));
        assert_eq!(theme(&["--theme=dark"]), Some(ThemeChoice::Dark));
        assert_eq!(theme(&["--theme=light"]), Some(ThemeChoice::Light));
        assert_eq!(theme(&["--theme=system"]), Some(ThemeChoice::System));
        assert!(parse(&["--theme=blue"]).is_err());
        assert_eq!(
            theme(&["--theme=contrast"]),
            Some(ThemeChoice::HighContrast)
        );
        let accent = |args: &[&str]| parse(args).map(|args| args.accent).ok();
        assert_eq!(accent(&[]), Some(AccentChoice::Navak));
        assert_eq!(accent(&["--accent=system"]), Some(AccentChoice::System));
        assert!(parse(&["--accent=blue"]).is_err());
    }

    #[test]
    fn density_flag_picks_the_density() {
        let density = |args: &[&str]| parse(args).map(|args| args.density).ok();
        assert_eq!(density(&[]), Some(Density::Standard));
        assert_eq!(density(&["--density=compact"]), Some(Density::Compact));
        assert_eq!(density(&["--density=default"]), Some(Density::Standard));
        assert_eq!(
            density(&["--density=comfortable"]),
            Some(Density::Comfortable)
        );
        assert!(parse(&["--density=huge"]).is_err());
    }

    #[test]
    fn search_flag_takes_a_query() {
        let query = |args: &[&str]| parse(args).ok().and_then(|args| args.search);
        assert_eq!(
            query(&["--search=сборка релиза"]),
            Some("сборка релиза".to_owned())
        );
        assert_eq!(query(&[]), None);
        assert!(parse(&["--search=  "]).is_err());
    }

    #[test]
    fn only_measurements_and_checks_stay_out_of_the_single_window() {
        let check = |args: &[&str]| parse(args).map(|args| args.is_check_run()).ok();
        assert_eq!(check(&[]), Some(false));
        assert_eq!(check(&["--no-focus", "--no-engine-start"]), Some(false));
        assert_eq!(check(&["--theme=dark", "--density=compact"]), Some(false));
        for flag in [
            "--measure-startup",
            "--bench-scroll",
            "--bench-feed",
            "--bench-composer",
            "--select=first",
            "--search=x",
            "--act=quit",
            "--feed-act=quit",
            "--composer-act=quit",
            "--requests-act=quit",
            "--queue-act=quit",
            "--palette-act=quit",
            "--update-act=quit",
        ] {
            assert_eq!(check(&["--no-focus", flag]), Some(true), "{flag}");
        }
    }

    #[test]
    fn split_flag_takes_a_chain_without_echoing_it() {
        let args = parse(&["--split-act=beside-next,focus:2,quit"]);
        assert!(args.as_ref().is_ok_and(|args| {
            args.split_act
                .as_ref()
                .is_some_and(|steps| steps.len() == 3)
        }));
        let error = parse(&["--split-act=pick:секрет-4c,fly"])
            .err()
            .unwrap_or_default();
        assert!(!error.contains("секрет-4c"), "{error}");
    }

    #[test]
    fn update_flag_takes_a_chain() {
        let args = parse(&["--update-act=check,apply,quit"]);
        assert!(args.as_ref().is_ok_and(|args| {
            args.update_act
                .as_ref()
                .is_some_and(|steps| steps.len() == 3)
        }));
        assert!(parse(&["--update-act=check,fly"]).is_err());
    }

    #[test]
    fn unknown_argument_is_an_error() {
        assert!(parse(&["--no-such-flag"]).is_err());
    }
}
