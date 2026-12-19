//! Pilot of the notification-area icon for the engine.
//!
//! Questions it answers before the engine gets an icon:
//! - can `tray-icon` live on one plain thread with a Win32 message loop next
//!   to a `tokio` runtime shaped like the engine's (two workers);
//! - what that costs in private working set and threads;
//! - do the icons drawn by `navak_core::tray::icons` load through Windows
//!   (`LoadImageW` reading our `.ico` files) and show on the taskbar.
//!
//! Usage:
//!   tray-spike measure [--no-tray] [--hold SECS]   print memory and threads, then hold
//!   tray-spike demo [--secs SECS]                  cycle through the states, print clicks
//!   tray-spike gallery DIR                         write every icon as .ico plus a sheet

use std::path::{Path, PathBuf};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use navak_core::tray::icons::{self, IconSize, Taskbar};
use navak_core::tray::{EN, IconSpec, TrayState};
use navak_win::message_loop::{self, QueueHandle};
use tokio::sync::mpsc;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// What the async side sees from the icon thread.
#[derive(Debug)]
enum FromTray {
    Ready(QueueHandle),
    Click(String),
    Menu(MenuId),
    Failed(String),
}

/// What the async side asks the icon thread to do.
enum ToTray {
    Show(TrayState),
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("measure") => measure(&args[1..]),
        Some("demo") => demo(&args[1..]),
        Some("gallery") => match args.get(1) {
            Some(dir) => gallery(Path::new(dir)),
            None => Err("gallery needs a directory".into()),
        },
        _ => Err("usage: tray-spike measure [--no-tray] [--hold SECS] | demo [--secs SECS] | gallery DIR".into()),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("tray-spike: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn flag_value(args: &[String], name: &str, default: u64) -> u64 {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|at| args.get(at + 1))
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// The same runtime shape as the engine (`engine.rs`: two workers).
fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?)
}

fn taskbar() -> Taskbar {
    Taskbar::from_light(navak_win::appearance::taskbar_uses_light_theme().unwrap_or(false))
}

/// The icon for `spec` at the size Windows uses for the notification area
/// on this monitor scale. The spike asks for 32 px and lets Windows pick;
/// the engine will choose by DPI.
fn tray_icon_for(spec: IconSpec, taskbar: Taskbar, size: IconSize) -> Result<Icon> {
    let image = icons::render(spec, taskbar, size);
    let side = image.side();
    Ok(Icon::from_rgba(image.into_rgba(), side, side)?)
}

/// Starts the icon thread. It owns the `TrayIcon` (which is not `Send`),
/// pumps messages, applies `ToTray` commands on wake, and forwards clicks
/// and menu choices into `tokio`.
fn spawn_tray(
    events: mpsc::UnboundedSender<FromTray>,
    commands: std_mpsc::Receiver<ToTray>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || {
            let queue = message_loop::prepare_queue();
            let clicks = events.clone();
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                let _ = clicks.send(FromTray::Click(format!("{event:?}")));
            }));
            let choices = events.clone();
            MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
                let _ = choices.send(FromTray::Menu(event.id));
            })));

            let built = build_tray();
            let (tray, _menu) = match built {
                Ok(built) => built,
                Err(error) => {
                    let _ = events.send(FromTray::Failed(error.to_string()));
                    return;
                }
            };
            // `rect` asks the shell (`Shell_NotifyIconGetRect`) where the
            // icon is: `Some` proves the shell registered it.
            println!("icon rect from the shell: {:?}", tray.rect());
            // `tray-icon` keeps the shell id (`uID`) private and draws it
            // from the same counter as its default `TrayIconId`, so the first
            // icon is not id 1. Probe the first few ids.
            let window = tray.window_handle() as isize;
            let shell_id = (1..=8).find(|id| navak_win::notify_icon::is_registered(window, *id));
            println!("registered with the shell under uID: {shell_id:?}, window {window:#x}");
            let _ = events.send(FromTray::Ready(queue));
            let bar = taskbar();
            let outcome = message_loop::run_with(|| {
                for command in commands.try_iter() {
                    match command {
                        ToTray::Show(state) => {
                            let icon = tray_icon_for(state.icon(), bar, IconSize::S32).ok();
                            let _ = tray.set_icon(icon);
                            let _ = tray.set_tooltip(Some(state.tooltip(&EN)));
                            println!("  rect now: {:?}", tray.rect());
                        }
                    }
                }
            });
            if let Err(error) = outcome {
                let _ = events.send(FromTray::Failed(error.to_string()));
            }
            // Dropping the icon removes it from the notification area.
            let window = tray.window_handle() as isize;
            drop(tray);
            let left = (1..=8).find(|id| navak_win::notify_icon::is_registered(window, *id));
            println!("registered after drop: {left:?}");
        })
        .unwrap_or_else(|error| panic!("cannot start the tray thread: {error}"))
}

fn build_tray() -> Result<(TrayIcon, Menu)> {
    let menu = Menu::new();
    menu.append_items(&[
        &MenuItem::with_id("open", "Open Navak", true, None),
        &MenuItem::with_id("next", "Next state", true, None),
        &MenuItem::with_id("quit", "Quit", true, None),
    ])?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        .with_menu_on_left_click(false)
        .with_tooltip(TrayState::Starting.tooltip(&EN))
        .with_icon(tray_icon_for(
            TrayState::Starting.icon(),
            taskbar(),
            IconSize::S32,
        )?)
        .build()?;
    Ok((tray, menu))
}

/// Memory and threads of this process, measured from inside.
fn report(label: &str) -> Result<()> {
    let pid = navak_win::process::current_pid();
    let memory = navak_win::process::memory_of(pid)?;
    let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
    println!(
        "{label}: pid={pid} private_ws_mib={:.2} ws_mib={:.2} private_mib={:.2}",
        memory.private_working_set_bytes.map_or(f64::NAN, mib),
        mib(memory.working_set_bytes),
        mib(memory.private_bytes),
    );
    Ok(())
}

fn measure(args: &[String]) -> Result<()> {
    let with_tray = !args.iter().any(|arg| arg == "--no-tray");
    let hold = Duration::from_secs(flag_value(args, "--hold", 10));
    let runtime = runtime()?;
    runtime.block_on(async move {
        let (events_tx, mut events) = mpsc::unbounded_channel();
        let (commands_tx, commands_rx) = std_mpsc::channel();
        let mut queue = None;
        let thread = with_tray.then(|| spawn_tray(events_tx, commands_rx));
        if with_tray {
            match events.recv().await {
                Some(FromTray::Ready(handle)) => queue = Some(handle),
                other => return Err(format!("tray did not start: {other:?}").into()),
            }
            // One state change, as the engine would do right after start.
            let _ = commands_tx.send(ToTray::Show(TrayState::Idle));
            if let Some(handle) = &queue {
                handle.wake()?;
            }
        }
        // Let lazy allocations settle before the reading.
        tokio::time::sleep(Duration::from_secs(3)).await;
        report(if with_tray { "with-tray" } else { "no-tray" })?;
        println!("holding for {} s", hold.as_secs());
        tokio::time::sleep(hold).await;
        if let (Some(handle), Some(thread)) = (queue, thread) {
            handle.quit()?;
            thread.join().map_err(|_| "tray thread panicked")?;
        }
        Ok(())
    })
}

fn demo(args: &[String]) -> Result<()> {
    let secs = Duration::from_secs(flag_value(args, "--secs", 60));
    let runtime = runtime()?;
    runtime.block_on(async move {
        let (events_tx, mut events) = mpsc::unbounded_channel();
        let (commands_tx, commands_rx) = std_mpsc::channel();
        let thread = spawn_tray(events_tx, commands_rx);
        let queue = match events.recv().await {
            Some(FromTray::Ready(handle)) => handle,
            other => return Err(format!("tray did not start: {other:?}").into()),
        };
        let states = [
            TrayState::Idle,
            TrayState::Working { sessions: 2 },
            TrayState::Waiting { sessions: 1 },
            TrayState::Waiting { sessions: 3 },
            TrayState::Waiting { sessions: 12 },
            TrayState::Error { sessions: 1 },
            TrayState::Starting,
        ];
        let mut next = 0usize;
        let show = |at: usize| -> Result<()> {
            let state = states[at % states.len()];
            println!("show {state:?}");
            commands_tx.send(ToTray::Show(state))?;
            queue.wake()?;
            Ok(())
        };
        show(next)?;
        let deadline = Instant::now() + secs;
        let mut tick = tokio::time::interval(Duration::from_millis(1500));
        tick.tick().await;
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline.into()) => break,
                _ = tick.tick() => {
                    next += 1;
                    show(next)?;
                }
                event = events.recv() => match event {
                    Some(FromTray::Click(text)) => println!("click: {text}"),
                    Some(FromTray::Menu(id)) if id.0 == "quit" => {
                        println!("menu: quit");
                        break;
                    }
                    Some(FromTray::Menu(id)) => println!("menu: {}", id.0),
                    Some(FromTray::Failed(error)) => return Err(error.into()),
                    Some(other) => println!("tray: {other:?}"),
                    None => break,
                },
            }
        }
        queue.quit()?;
        thread.join().map_err(|_| "tray thread panicked")?;
        Ok(())
    })
}

/// Writes every icon as an `.ico` file, then loads each size back through
/// Windows (`LoadImageW` inside `Icon::from_path`), and draws a contact sheet
/// as a 32-bit BMP: one row per icon, both taskbar colours, all sizes.
fn gallery(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let specs: Vec<IconSpec> = IconSpec::all().collect();
    let mut loaded = 0usize;
    for spec in &specs {
        for taskbar in Taskbar::ALL {
            let set = icons::render_all_sizes(*spec, taskbar);
            let path = dir.join(ico_name(*spec, taskbar));
            std::fs::write(&path, icons::encode_ico(&set))?;
            for size in IconSize::ALL {
                let side = size.pixels();
                Icon::from_path(&path, Some((side, side)))
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                loaded += 1;
            }
        }
    }
    println!(
        "wrote {} .ico files, Windows loaded {loaded} images back",
        specs.len() * 2
    );
    let sheet = dir.join("sheet.bmp");
    write_sheet(&sheet, &specs)?;
    println!("sheet: {}", sheet.display());
    Ok(())
}

fn ico_name(spec: IconSpec, taskbar: Taskbar) -> PathBuf {
    let badge = spec.badge.map_or_else(String::new, |badge| {
        format!("-{}", badge.label().replace('+', "plus"))
    });
    PathBuf::from(format!("{:?}{badge}-{:?}.ico", spec.glyph, taskbar).to_lowercase())
}

/// A contact sheet at 4x zoom: per row one icon; left half on a dark
/// taskbar colour, right half on a light one.
fn write_sheet(path: &Path, specs: &[IconSpec]) -> Result<()> {
    const ZOOM: u32 = 4;
    const PAD: u32 = 8;
    let cell: u32 = 32 * ZOOM + PAD;
    let width = cell * 8 + PAD;
    let height = cell * specs.len() as u32 + PAD;
    let mut pixels = vec![[0u8; 3]; (width * height) as usize];
    let backgrounds = [
        (Taskbar::Dark, [0x20, 0x20, 0x20]),
        (Taskbar::Light, [0xee, 0xee, 0xee]),
    ];
    for (half, (taskbar, bg)) in backgrounds.into_iter().enumerate() {
        for y in 0..height {
            for x in (half as u32 * cell * 4)..((half as u32 + 1) * cell * 4).min(width) {
                pixels[(y * width + x) as usize] = bg;
            }
        }
        for (row, spec) in specs.iter().enumerate() {
            for (col, image) in icons::render_all_sizes(*spec, taskbar).iter().enumerate() {
                let ox = half as u32 * cell * 4 + col as u32 * cell + PAD;
                let oy = row as u32 * cell + PAD;
                let side = image.side();
                for y in 0..side * ZOOM {
                    for x in 0..side * ZOOM {
                        let at = (((y / ZOOM) * side + x / ZOOM) * 4) as usize;
                        let px = &image.rgba()[at..at + 4];
                        let a = u32::from(px[3]);
                        let dst = &mut pixels[((oy + y) * width + ox + x) as usize];
                        for c in 0..3 {
                            dst[c] =
                                ((u32::from(px[c]) * a + u32::from(bg[c]) * (255 - a)) / 255) as u8;
                        }
                    }
                }
            }
        }
    }
    let mut bmp = Vec::new();
    let data_len = width * height * 4;
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(54 + data_len).to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&(width as i32).to_le_bytes());
    bmp.extend_from_slice(&(height as i32).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&32u16.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&data_len.to_le_bytes());
    bmp.extend_from_slice(&[0; 16]);
    for y in (0..height).rev() {
        for x in 0..width {
            let [r, g, b] = pixels[(y * width + x) as usize];
            bmp.extend_from_slice(&[b, g, r, 255]);
        }
    }
    std::fs::write(path, bmp)?;
    Ok(())
}
