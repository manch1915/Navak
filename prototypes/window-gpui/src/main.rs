//! Measurement prototype: is gpui-kit fit to be Navak's window stack?
//!
//! Usage: `window-gpui [--mode bench|startup|stand] [--messages N]
//! [--sessions N] [--seed N] [--step PX] [--hold-secs N] [--idle-secs N]
//! [--stream-secs N] [--stream-hz N] [--stand-secs N] [--start-at ROW] [--skip-scroll] [--offscreen]`

mod app;
mod bench;
mod data;
mod winmetrics;

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use gpui_kit::{
    AppContext as _, Bounds, Size, WindowBounds, WindowOptions,
    component::{Theme, ThemeMode},
    point, px,
};

use crate::bench::{Config, Mode, Probe};

fn parse_args() -> Result<Config> {
    let mut config = Config {
        mode: Mode::Bench,
        messages: 10_000,
        sessions: 5_000,
        seed: 42,
        step: 120.0,
        hold: Duration::from_secs(4),
        idle: Duration::from_secs(60),
        stream: Duration::from_secs(10),
        stream_hz: 50,
        stand: Duration::ZERO,
        skip_scroll: false,
        start_at: None,
        offscreen: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        if flag == "--skip-scroll" {
            config.skip_scroll = true;
            continue;
        }
        if flag == "--offscreen" {
            config.offscreen = true;
            continue;
        }
        let value = args
            .next()
            .with_context(|| format!("{flag} needs a value"))?;
        let secs = |v: &str| -> Result<Duration> { Ok(Duration::from_secs_f64(v.parse()?)) };
        match flag.as_str() {
            "--mode" => {
                config.mode = match value.as_str() {
                    "bench" => Mode::Bench,
                    "startup" => Mode::Startup,
                    "stand" => Mode::Stand,
                    other => bail!("unknown mode {other}"),
                }
            }
            "--messages" => config.messages = value.parse()?,
            "--sessions" => config.sessions = value.parse()?,
            "--seed" => config.seed = value.parse()?,
            "--step" => config.step = value.parse()?,
            "--hold-secs" => config.hold = secs(&value)?,
            "--idle-secs" => config.idle = secs(&value)?,
            "--stream-secs" => config.stream = secs(&value)?,
            "--stream-hz" => config.stream_hz = value.parse()?,
            "--stand-secs" => config.stand = secs(&value)?,
            "--start-at" => config.start_at = Some(value.parse()?),
            other => bail!("unknown flag {other}"),
        }
    }
    Ok(config)
}

fn main() -> Result<()> {
    let process_start = Instant::now();
    let config = parse_args()?;
    let probe = Probe::new(process_start);

    let application = gpui_kit::application().with_assets(gpui_kit::assets::Assets);
    let application_created = Instant::now();
    application.run(move |cx| {
            let ms = |at: Instant| at.duration_since(process_start).as_secs_f64() * 1000.0;
            let run_entered = Instant::now();
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            let initialised = Instant::now();

            let size = Size::new(px(1400.), px(900.));
            let bounds = if config.offscreen {
                // Unattended runs: keep the window out of the person's way.
                // It is still a normal, visible, non-minimised window, so
                // vsync, layout, paint and present all run as on screen.
                Bounds {
                    origin: point(px(-6000.), px(100.)),
                    size,
                }
            } else {
                Bounds::centered(None, size, cx)
            };
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // The driver measures frame pacing; an unfocused window would
                // otherwise be throttled to 30 Hz and hide the real cost.
                inactive_frame_interval: if config.mode == Mode::Bench {
                    None
                } else {
                    WindowOptions::default().inactive_frame_interval
                },
                // Runs are unattended; do not take focus from whatever the
                // person at the machine is doing.
                focus: false,
                ..WindowOptions::default()
            };
            let view_probe = probe.clone();
            let (messages, sessions, seed) = (config.messages, config.sessions, config.seed);
            let view_built = std::rc::Rc::new(std::cell::Cell::new(None));
            let view_built_in = view_built.clone();
            let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                let view = cx.new(|cx| {
                    app::Prototype::new(messages, sessions, seed, Some(view_probe), window, cx)
                });
                view_built_in.set(Some(Instant::now()));
                view
            });
            let opened_at = Instant::now();
            println!(
                "STARTUP application_created_ms={:.1} run_entered_ms={:.1} init_done_ms={:.1} view_built_ms={:.1} open_window_returned_ms={:.1}",
                ms(application_created),
                ms(run_entered),
                ms(initialised),
                view_built.get().map_or(f64::NAN, ms),
                ms(opened_at)
            );
            match opened {
                Ok((handle, view)) => {
                    let config = config.clone();
                    let driver_probe = probe.clone();
                    probe.set_on_first_frame(
                        move |cx| bench::start(config, handle, view, driver_probe, cx),
                        cx,
                    );
                }
                Err(error) => {
                    eprintln!("failed to open window: {error:#}");
                    cx.quit();
                }
            }
        });
    Ok(())
}
