//! Shared frame for the main-screen variants (`examples/variant_*`): it opens
//! one window with a given root view and supplies one fixed data set
//! ([`data::sample`]). Each variant brings its own palette, layout and
//! components; nothing of that lives here.
//!
//! Include it from a variant with
//! `#[path = "../variant_kit/mod.rs"] mod kit;`.
//!
//! Command line: `--theme=dark|light` (default dark), `--size=WxH` in
//! logical pixels (default 1440x900), `--show` for an ordinary visible
//! window. Without `--show` the window is created hidden and shown past the
//! desktop's edge as a tool window that never activates: no taskbar button,
//! no focus. Once the first frame after that is drawn it prints
//! [`READY_LINE`] on standard output (`scripts/variant-shot.ps1` waits for
//! it). No engine, tray, notifications, network or user settings.

// Every variant uses a different part of the kit.
#![allow(dead_code)]

pub(crate) mod data;

use std::io::Write as _;
use std::process::ExitCode;

use std::borrow::Cow;

use gpui_kit::{
    AnyView, AppContext as _, AssetSource, Bounds, Context, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, TitlebarOptions, Window, WindowBounds, WindowOptions,
    component::TitleBar, div, px, size,
};
use navak_app::theme::{self, Density, ThemeChoice};

// Icons the variants draw beyond the library's default set and Navak's own
// extras; listed by name so only these are embedded.
gpui_kit::assets::icon_assets!(
    VariantIcons,
    [
        SquarePen,
        ListFilter,
        FolderPlus,
        CircleDashed,
        Clock,
        Paperclip,
        GitPullRequest,
        Keyboard,
        Command,
        CircleDot,
        Hourglass,
        Send,
    ]
);

/// Navak's assets plus [`VariantIcons`], drawn with Navak's lighter stroke.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct KitAssets;

impl AssetSource for KitAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        match VariantIcons.load(path)? {
            Some(bytes) => Ok(Some(lighter(bytes))),
            None => navak_app::assets::NavakAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = navak_app::assets::NavakAssets.list(path)?;
        paths.extend(VariantIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

/// Lucide's 2 px stroke made 1.75 px, as Navak's own asset source does.
fn lighter(bytes: Cow<'static, [u8]>) -> Cow<'static, [u8]> {
    const FROM: &[u8] = br#"stroke-width="2""#;
    const TO: &[u8] = br#"stroke-width="1.75""#;
    let Some(at) = bytes.windows(FROM.len()).position(|w| w == FROM) else {
        return bytes;
    };
    let mut out = Vec::with_capacity(bytes.len() + 3);
    out.extend_from_slice(&bytes[..at]);
    out.extend_from_slice(TO);
    out.extend_from_slice(&bytes[at + FROM.len()..]);
    Cow::Owned(out)
}

/// Printed once the window has drawn its first frame where a picture can be
/// taken of it.
pub(crate) const READY_LINE: &str = "VARIANT_READY";

/// Default window size, logical pixels.
const DEFAULT_SIZE: (f32, f32) = (1440., 900.);

/// The theme the variant is asked to draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Theme {
    Dark,
    Light,
}

impl Theme {
    pub(crate) fn is_dark(self) -> bool {
        self == Self::Dark
    }
}

/// Parsed command line.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Args {
    theme: Theme,
    size: (f32, f32),
    show: bool,
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        theme: Theme::Dark,
        size: DEFAULT_SIZE,
        show: false,
    };
    for arg in args {
        match arg.as_str() {
            "--theme=dark" => parsed.theme = Theme::Dark,
            "--theme=light" => parsed.theme = Theme::Light,
            "--show" => parsed.show = true,
            other => {
                let Some(text) = other.strip_prefix("--size=") else {
                    return Err(format!("unknown argument: {other}"));
                };
                parsed.size = parse_size(text).ok_or_else(|| format!("bad size: {text}"))?;
            }
        }
    }
    Ok(parsed)
}

/// `<width>x<height>`, each between 640x400 and 8192.
fn parse_size(text: &str) -> Option<(f32, f32)> {
    let (width, height) = text.trim().split_once(['x', 'X'])?;
    let width: f32 = width.trim().parse().ok()?;
    let height: f32 = height.trim().parse().ok()?;
    (width >= 640. && height >= 400. && width <= 8192. && height <= 8192.)
        .then_some((width, height))
}

/// Starts the application and opens one window titled `title` whose content
/// is the view `build` makes. `build` gets the theme from the command line;
/// Navak's own fonts, icons and component theme are installed before it
/// runs. Returns when the window closes or the process is stopped.
pub(crate) fn run<V, F>(title: &'static str, build: F) -> ExitCode
where
    V: Render,
    F: FnOnce(Theme, &mut Window, &mut Context<V>) -> V + 'static,
{
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{title}: {message}");
            return ExitCode::from(2);
        }
    };
    let themes = match theme::embedded_themes() {
        Ok(themes) => themes,
        Err(error) => {
            eprintln!("{title}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let offscreen = !args.show;
    let choice = match args.theme {
        Theme::Dark => ThemeChoice::Dark,
        Theme::Light => ThemeChoice::Light,
    };

    gpui_kit::application()
        .with_assets(KitAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            theme::fonts::register(cx);
            gpui_kit::component::set_locale("ru");
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(args.size.0), px(args.size.1)),
                    cx,
                ))),
                window_min_size: Some(size(px(640.), px(400.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    ..TitleBar::title_bar_options()
                }),
                focus: !offscreen,
                // Off screen it is created hidden and shown by `Shell` once it
                // sits past the desktop's edge.
                show: !offscreen,
                ..TitleBar::window_options()
            };
            let opened = gpui_kit::open_window(options, cx, |window, cx| {
                theme::install(themes, choice, Density::Standard, window.appearance(), cx);
                let inner = cx.new(|cx| build(args.theme, window, cx));
                let park = offscreen
                    .then(|| offscreen_target(window, args.size))
                    .flatten();
                cx.new(|cx| Shell::new(inner.into(), park, cx))
            });
            if let Err(error) = opened {
                eprintln!("{title}: failed to open the window: {error:#}");
                cx.quit();
            }
        });
    ExitCode::SUCCESS
}

/// Wraps the variant's view: parks the window off screen and reports
/// readiness.
struct Shell {
    inner: AnyView,
    /// The window is where pictures can be taken of it.
    placed: bool,
    reported: bool,
}

impl Shell {
    fn new(inner: AnyView, park: Option<(isize, i32, i32)>, cx: &mut Context<Self>) -> Self {
        let placed = match park {
            Some((hwnd, width, height)) => {
                // From a task of its own, outside every update: moving the
                // window sends `WM_SIZE`, and GPUI drops a resize that
                // arrives while the app or the window is borrowed.
                cx.spawn(async move |this, cx| {
                    if let Err(error) = navak_win::window::park_offscreen(hwnd, width, height) {
                        eprintln!("cannot park the window off screen: {error}");
                    }
                    let _ = this.update(cx, |shell, cx| {
                        shell.placed = true;
                        cx.notify();
                    });
                })
                .detach();
                false
            }
            None => true,
        };
        Self {
            inner,
            placed,
            reported: false,
        }
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.placed && !self.reported {
            self.reported = true;
            // Deferred effects run after the update that draws this frame.
            cx.defer(|_| {
                let mut out = std::io::stdout();
                let _ = writeln!(out, "{READY_LINE}");
                let _ = out.flush();
            });
        }
        div().size_full().child(self.inner.clone())
    }
}

/// The native handle of `window` and `size` at its scale in device pixels.
fn offscreen_target(window: &Window, size: (f32, f32)) -> Option<(isize, i32, i32)> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // Spelled out: `Window` has an inherent `window_handle` of its own.
    let hwnd = match HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => {
            eprintln!("no window handle to park off screen");
            return None;
        }
    };
    let scale = window.scale_factor();
    Some((
        hwnd,
        (size.0 * scale).round() as i32,
        (size.1 * scale).round() as i32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn defaults_are_dark_offscreen_and_wide() {
        assert_eq!(
            parse(&[]),
            Ok(Args {
                theme: Theme::Dark,
                size: DEFAULT_SIZE,
                show: false
            })
        );
    }

    #[test]
    fn flags_pick_theme_size_and_visibility() {
        assert_eq!(
            parse(&["--theme=light", "--size=1100x720", "--show"]),
            Ok(Args {
                theme: Theme::Light,
                size: (1100., 720.),
                show: true
            })
        );
        assert!(parse(&["--size=300x200"]).is_err());
        assert!(parse(&["--theme=contrast"]).is_err());
        assert!(parse(&["--offscreen"]).is_err());
    }
}
