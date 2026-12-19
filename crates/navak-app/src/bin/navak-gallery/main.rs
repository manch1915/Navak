//! `navak-gallery`: every design token and component of the window on
//! pages, with the theme, density, zoom and a grayscale check switchable
//! live. A development tool: run it with `just gallery`.
//!
//! Usage: `navak-gallery [--no-focus] [--theme=system|dark|light|contrast]
//! [--accent=navak|system]
//! [--density=compact|default|comfortable] [--scale=80|90|100|110|125|150]
//! [--grayscale] [--page=<id>] [--offscreen] [--size=WxH]`. The flags only
//! choose what the first frame shows, for screenshots; everything is
//! switchable in the window. With `--no-focus` the window opens without
//! taking focus from the active one. With `--offscreen` it is created hidden
//! and shown past the desktop's edge as a tool window that never activates,
//! and prints `GALLERY_READY` once a picture can be taken of it
//! (`scripts/gallery-shot.ps1`).

mod gallery;
mod pages;
mod registry;

use std::process::ExitCode;

use gpui_kit::{
    AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, component::TitleBar, px,
    size,
};
use navak_app::i18n::Language;
use navak_app::theme::{self, AccentChoice, Density, ThemeChoice, UiScale};

use crate::gallery::Gallery;

/// Parsed command line.
#[derive(Debug, PartialEq)]
struct Args {
    no_focus: bool,
    theme: ThemeChoice,
    accent: AccentChoice,
    density: Density,
    scale: UiScale,
    grayscale: bool,
    page: Option<String>,
    offscreen: bool,
    size: (f32, f32),
}

/// The window's size unless `--size` says otherwise.
const DEFAULT_SIZE: (f32, f32) = (1280., 840.);

/// Printed once an off-screen window has drawn where a picture can be taken.
const READY_LINE: &str = "GALLERY_READY";

/// `<width>x<height>`, each between 800x480 and 8192.
fn parse_size(text: &str) -> Option<(f32, f32)> {
    let (width, height) = text.trim().split_once(['x', 'X'])?;
    let width: f32 = width.trim().parse().ok()?;
    let height: f32 = height.trim().parse().ok()?;
    (width >= 800. && height >= 480. && width <= 8192. && height <= 8192.)
        .then_some((width, height))
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        no_focus: false,
        theme: ThemeChoice::System,
        accent: AccentChoice::Navak,
        density: Density::Standard,
        scale: UiScale::DEFAULT,
        grayscale: false,
        page: None,
        offscreen: false,
        size: DEFAULT_SIZE,
    };
    for arg in args {
        match arg.as_str() {
            "--no-focus" => parsed.no_focus = true,
            "--theme=system" => parsed.theme = ThemeChoice::System,
            "--theme=dark" => parsed.theme = ThemeChoice::Dark,
            "--theme=light" => parsed.theme = ThemeChoice::Light,
            "--theme=contrast" => parsed.theme = ThemeChoice::HighContrast,
            "--accent=navak" => parsed.accent = AccentChoice::Navak,
            "--accent=system" => parsed.accent = AccentChoice::System,
            "--density=compact" => parsed.density = Density::Compact,
            "--density=default" => parsed.density = Density::Standard,
            "--density=comfortable" => parsed.density = Density::Comfortable,
            "--grayscale" => parsed.grayscale = true,
            "--offscreen" => parsed.offscreen = true,
            other => {
                if let Some(text) = other.strip_prefix("--size=") {
                    parsed.size = parse_size(text).ok_or_else(|| format!("bad size: {text}"))?;
                } else if let Some(percent) = other.strip_prefix("--scale=") {
                    parsed.scale = UiScale::STEPS
                        .into_iter()
                        .find(|step| percent.parse() == Ok(step.percent()))
                        .ok_or_else(|| format!("unknown scale: {percent}"))?;
                } else if let Some(page) = other.strip_prefix("--page=") {
                    if registry::find(page).is_none() {
                        return Err(format!("unknown page: {page}"));
                    }
                    parsed.page = Some(page.to_owned());
                } else {
                    return Err(format!("unknown argument: {other}"));
                }
            }
        }
    }
    Ok(parsed)
}

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("navak-gallery: {message}");
            return ExitCode::from(2);
        }
    };
    let language = Language::detect();
    let themes = match theme::embedded_themes() {
        Ok(themes) => themes,
        Err(error) => {
            eprintln!("navak-gallery: {error}");
            return ExitCode::FAILURE;
        }
    };
    let start_page = args
        .page
        .as_deref()
        .and_then(registry::find)
        .unwrap_or_default();

    gpui_kit::application()
        .with_assets(navak_app::assets::NavakAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            navak_app::theme::fonts::register(cx);
            gpui_kit::component::set_locale(language.code());
            gallery::bind_keys(cx);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(args.size.0), px(args.size.1)),
                    cx,
                ))),
                window_min_size: Some(size(px(800.), px(480.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(language.gallery_strings().window_title.into()),
                    ..TitleBar::title_bar_options()
                }),
                focus: !args.no_focus && !args.offscreen,
                // Off screen it is created hidden and shown once it sits past
                // the desktop's edge.
                show: !args.offscreen,
                ..TitleBar::window_options()
            };
            let opened = gpui_kit::open_window(options, cx, |window, cx| {
                theme::install(themes, args.theme, args.density, window.appearance(), cx);
                theme::set_scale(args.scale, cx);
                theme::set_accent(args.accent, cx);
                theme::set_grayscale(args.grayscale, cx);
                if args.offscreen {
                    park(window, args.size, cx);
                }
                cx.new(|cx| Gallery::new(language, start_page, window, cx))
            });
            if let Err(error) = opened {
                eprintln!("navak-gallery: failed to open the window: {error:#}");
                cx.quit();
            }
        });
    ExitCode::SUCCESS
}

/// Parks the window past the desktop's edge from a task of its own (GPUI
/// drops a resize that arrives during an update), lets it draw, then
/// reports that a picture can be taken.
fn park(window: &mut gpui_kit::Window, size: (f32, f32), cx: &mut gpui_kit::App) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::io::Write as _;
    // Spelled out: `Window` has an inherent `window_handle` of its own.
    let hwnd = match HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => {
            eprintln!("navak-gallery: no window handle to park off screen");
            return;
        }
    };
    let scale = window.scale_factor();
    let (width, height) = (
        (size.0 * scale).round() as i32,
        (size.1 * scale).round() as i32,
    );
    cx.spawn(async move |cx| {
        if let Err(error) = navak_win::window::park_offscreen(hwnd, width, height) {
            eprintln!("navak-gallery: cannot park the window off screen: {error}");
        }
        // A few frames for fonts, icons and the first layout.
        cx.background_executor()
            .timer(std::time::Duration::from_millis(1500))
            .await;
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{READY_LINE}");
        let _ = out.flush();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn flags_pick_the_first_frame() {
        let args = parse(&[
            "--theme=contrast",
            "--accent=system",
            "--density=compact",
            "--scale=150",
            "--grayscale",
            "--page=states",
            "--no-focus",
            "--offscreen",
            "--size=1440x900",
        ]);
        assert_eq!(
            args,
            Ok(Args {
                no_focus: true,
                theme: ThemeChoice::HighContrast,
                accent: AccentChoice::System,
                density: Density::Compact,
                scale: UiScale::STEPS[5],
                grayscale: true,
                page: Some("states".to_owned()),
                offscreen: true,
                size: (1440., 900.),
            })
        );
        assert!(parse(&["--size=300x200"]).is_err());
    }

    #[test]
    fn unknown_values_are_errors() {
        assert!(parse(&["--scale=75"]).is_err());
        assert!(parse(&["--accent=blue"]).is_err());
        assert!(parse(&["--page=nope"]).is_err());
        assert!(parse(&["--specimen"]).is_err());
    }
}
