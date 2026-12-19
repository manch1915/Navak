//! PLAN 8.1 prototype: `alacritty_terminal` on ConPTY, system (kernel32) against Microsoft's
//! `conpty.dll` + `OpenConsole.exe`. Headless: no window is created; children run on the
//! pseudoconsole and the grid is dumped as text.
//!
//! `terminal-proto run [system|bundled|both] [cmd,powershell,claude]` runs every scenario and
//! writes `out/results.md` and grid dumps to `out/dumps/`. `terminal-proto emit <what>` is the
//! child side, started by the shell inside the pseudoconsole.

mod conpty;
mod emit;
mod host;
mod procs;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color, NamedColor};

use conpty::{Api, Variant};
use host::Session;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shell {
    Cmd,
    PowerShell,
    Claude,
}

impl Shell {
    fn name(self) -> &'static str {
        match self {
            Self::Cmd => "cmd",
            Self::PowerShell => "powershell",
            Self::Claude => "claude",
        }
    }
}

struct Ctx {
    exe_dir: PathBuf,
    out_dir: PathBuf,
    claude: Option<PathBuf>,
    claude_cwd: PathBuf,
}

struct Row {
    variant: Variant,
    shell: Shell,
    scenario: &'static str,
    pass: Option<bool>,
    detail: String,
}

fn command_line(ctx: &Ctx, shell: Shell) -> String {
    match shell {
        Shell::Cmd => {
            let cmd = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
            format!("\"{cmd}\"")
        }
        Shell::PowerShell => {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
            format!("\"{root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoLogo -NoProfile")
        }
        Shell::Claude => format!("\"{}\"", ctx.claude.as_deref().unwrap_or(Path::new("claude.exe")).display()),
    }
}

fn open(api: Api, ctx: &Ctx, shell: Shell, columns: u16, rows: u16) -> std::io::Result<Session> {
    let cwd = if shell == Shell::Claude { Some(ctx.claude_cwd.as_path()) } else { Some(ctx.exe_dir.as_path()) };
    Session::open(api, &command_line(ctx, shell), cwd, columns, rows)
}

fn prompt_ready(s: &Session, timeout: Duration) -> bool {
    s.wait_for(timeout, |g| g.lines().iter().any(|l| l.trim_end().ends_with('>')))
}

/// Short prompt `> ` and a clean screen, so later checks see only their own output.
fn prepare(s: &Session, shell: Shell) -> bool {
    if !prompt_ready(s, Duration::from_secs(20)) {
        return false;
    }
    match shell {
        // The parent environment may forbid running programs from the current folder.
        Shell::Cmd => s.type_text("set NoDefaultCurrentDirectoryInExePath=\rprompt $g$s\rcls\r"),
        Shell::PowerShell => s.type_text("function prompt {'> '}; cls\r"),
        Shell::Claude => {}
    }
    s.wait_quiet(Duration::from_millis(400), Duration::from_secs(10));
    s.wait_for(Duration::from_secs(10), |g| {
        let busy: Vec<String> = g.lines().into_iter().filter(|l| !l.trim().is_empty()).collect();
        busy.len() == 1 && busy[0].starts_with('>')
    })
}

fn emit(s: &Session, shell: Shell, what: &str) {
    let line = match shell {
        Shell::PowerShell => format!(".\\terminal-proto.exe emit {what}\r"),
        _ => format!("terminal-proto.exe emit {what}\r"),
    };
    s.type_text(&line);
}

fn dump(ctx: &Ctx, variant: Variant, shell: Shell, name: &str, s: &Session) {
    let text = s.with(|g| {
        let (c, r) = g.size();
        format!("# {}x{} cursor-mode {:?}\n{}\n", c, r, g.mode(), g.text())
    });
    let path = ctx.out_dir.join("dumps").join(format!("{}-{}-{name}.txt", variant.name(), shell.name()));
    std::fs::write(path, text).ok();
}

fn close_text(r: &host::CloseReport) -> String {
    format!(
        "exit={} close={} eof={} host_gone={} hosts_left={}",
        r.child_exited,
        r.console_closed_ms.map_or("HANG".into(), |ms| format!("{ms}ms")),
        r.reader_eof,
        r.host_gone,
        r.hosts_left
    )
}

fn close_ok(r: &host::CloseReport) -> bool {
    r.console_closed_ms.is_some() && r.reader_eof && r.host_gone && r.hosts_left == 0
}

fn color_name(c: Color) -> String {
    match c {
        Color::Named(n) => format!("named:{n:?}"),
        Color::Indexed(i) => format!("idx:{i}"),
        Color::Spec(rgb) => format!("rgb:{},{},{}", rgb.r, rgb.g, rgb.b),
    }
}

// ---------------------------------------------------------------- shells

fn shell_scenarios(api: Api, ctx: &Ctx, shell: Shell, rows_out: &mut Vec<Row>, mem: &mut Vec<String>) {
    let v = api.variant;
    let mut push = |scenario: &'static str, pass: Option<bool>, detail: String| {
        println!("[{}/{}] {scenario}: {} {detail}", v.name(), shell.name(), pass.map_or("n/a", |p| if p { "PASS" } else { "FAIL" }));
        rows_out.push(Row { variant: v, shell, scenario, pass, detail });
    };

    // Startup ×5, idle memory of the host, graceful exit.
    let mut starts = Vec::new();
    let mut closes = Vec::new();
    for k in 0..5 {
        let t0 = Instant::now();
        let s = match open(api, ctx, shell, 80, 24) {
            Ok(s) => s,
            Err(e) => {
                push("startup", Some(false), format!("open: {e}"));
                return;
            }
        };
        let ready = prompt_ready(&s, Duration::from_secs(20));
        let prompt_ms = t0.elapsed().as_millis();
        starts.push((s.created_in.as_micros(), s.first_byte().map_or(0, |d| d.as_millis()), prompt_ms, ready));
        if k == 0 {
            s.wait_quiet(Duration::from_millis(500), Duration::from_secs(5));
            if let Some((pid, h)) = &s.host {
                if let Some(m) = procs::mem(h) {
                    mem.push(format!(
                        "| {} | {} idle at prompt | {} pid {pid} | {:.1} | {:.1} |",
                        v.name(), shell.name(), v.host_exe(), procs::mb(m.private), procs::mb(m.working_set)
                    ));
                }
            }
            dump(ctx, v, shell, "startup", &s);
        }
        s.type_text("exit\r");
        closes.push(s.close(true));
    }
    let mut prompt: Vec<u128> = starts.iter().map(|s| s.2).collect();
    prompt.sort_unstable();
    let mut create: Vec<u128> = starts.iter().map(|s| s.0).collect();
    create.sort_unstable();
    let mut first: Vec<u128> = starts.iter().map(|s| s.1).collect();
    first.sort_unstable();
    push(
        "startup",
        Some(starts.iter().all(|s| s.3)),
        format!("CreatePseudoConsole median {} us, first byte median {} ms, prompt median {} ms (min {} max {}), n=5",
            create[2], first[2], prompt[2], prompt[0], prompt[4]),
    );
    push(
        "close (exit)",
        Some(closes.iter().all(|c| c.child_exited && close_ok(c))),
        closes.iter().map(close_text).collect::<Vec<_>>().join("; "),
    );

    let fresh = |cols: u16, rows: u16| -> Option<Session> {
        let s = match open(api, ctx, shell, cols, rows) {
            Ok(s) => s,
            Err(e) => {
                println!("[{}/{}] open failed: {e}", v.name(), shell.name());
                return None;
            }
        };
        if prepare(&s, shell) {
            Some(s)
        } else {
            println!("[{}/{}] prepare failed, screen:\n{}", v.name(), shell.name(), s.with(host::Grid::text));
            None
        }
    };

    // Echo.
    if let Some(s) = fresh(80, 24) {
        s.type_text("echo navak-echo-42\r");
        let ok = s.wait_for(Duration::from_secs(10), |g| g.count("navak-echo-42") >= 2);
        dump(ctx, v, shell, "echo", &s);
        let c = s.close(false);
        push("echo", Some(ok), format!("typed line and output both on the grid; {}", close_text(&c)));
    }

    // Colours.
    if let Some(s) = fresh(80, 24) {
        emit(&s, shell, "colors");
        let seen = s.wait_for(Duration::from_secs(10), |g| g.contains("BRGB"));
        let (ok, detail) = s.with(|g| {
            let mut d = String::new();
            let mut all = seen;
            for (tag, want_fg) in [("C16", "named:Red|idx:1"), ("C256", "idx:123"), ("CRGB", "rgb:10,200,30")] {
                let fg = g.find_out(tag).map(|(r, c)| color_name(g.cell(r, c).fg));
                let fg = fg.unwrap_or_else(|| "missing".into());
                let good = want_fg.split('|').any(|w| w == fg);
                all &= good;
                let _ = write!(d, "{tag} fg={fg}; ");
            }
            let bg = g.find_out("BRGB").map(|(r, c)| color_name(g.cell(r, c).bg)).unwrap_or_else(|| "missing".into());
            all &= bg == "rgb:200,10,30";
            let _ = write!(d, "BRGB bg={bg}");
            (all, d)
        });
        dump(ctx, v, shell, "colors", &s);
        s.close(false);
        push("colors 16/256/RGB", Some(ok), detail);
    }

    // Mouse.
    if let Some(s) = fresh(80, 24) {
        emit(&s, shell, "mouse");
        let ready = s.wait_for(Duration::from_secs(10), |g| g.contains("MOUSE-READY"));
        // Give the console a moment to pass the mode on, then look at the grid's modes.
        s.wait_quiet(Duration::from_millis(300), Duration::from_secs(3));
        let mode = s.with(host::Grid::mode);
        let in_grid = mode.contains(TermMode::MOUSE_REPORT_CLICK) && mode.contains(TermMode::SGR_MOUSE);
        // Column 5, row 3 (1-based) press and release, as a terminal would send it.
        s.write(b"\x1b[<0;5;3M\x1b[<0;5;3m");
        let got = s.wait_for(Duration::from_secs(12), |g| g.contains("GOT keys="));
        let line = s.with(|g| g.lines().into_iter().find(|l| l.contains("GOT keys=")).unwrap_or_default());
        let arrived = line.contains("[<0;5;3M") || line.contains("(4,2,b1");
        let mode_after = s.with(host::Grid::mode).intersects(TermMode::MOUSE_MODE);
        dump(ctx, v, shell, "mouse", &s);
        s.close(false);
        push(
            "mouse (SGR 1000+1006)",
            Some(ready && in_grid && got && arrived),
            format!("mode reached grid={in_grid}; event reached child={arrived}; mode off after={}; child saw: `{}`", !mode_after, line.trim()),
        );
    }

    // Resize: shrink then grow; the child's own idea of its size must match the grid's, and
    // after `cls` nothing but the prompt and the size line may be left.
    if let Some(s) = fresh(80, 24) {
        let mut details = Vec::new();
        let mut all = true;
        for (cols, rows) in [(40_u16, 12_u16), (120, 40), (80, 24)] {
            // Fill the screen first, so the console has something to reflow.
            emit(&s, shell, "lines 30");
            s.wait_for(Duration::from_secs(10), |g| g.contains("line 030"));
            s.wait_quiet(Duration::from_millis(300), Duration::from_secs(5));
            if let Err(e) = s.resize(cols, rows) {
                all = false;
                details.push(format!("{cols}x{rows}: resize error {e}"));
                continue;
            }
            s.wait_quiet(Duration::from_millis(400), Duration::from_secs(5));
            let last_kept = s.with(|g| g.contains("line 030"));
            dump(ctx, v, shell, &format!("resize-{cols}x{rows}-before-cls"), &s);
            s.type_text("cls\r");
            s.wait_quiet(Duration::from_millis(300), Duration::from_secs(5));
            emit(&s, shell, "size");
            let want = format!("SIZE {cols}x{rows}");
            let agreed = s.wait_for(Duration::from_secs(10), |g| g.contains(&want));
            s.wait_quiet(Duration::from_millis(300), Duration::from_secs(5));
            let (grid_size, busy_rows, child) = s.with(|g| {
                let child = g.lines().into_iter().find(|l| l.starts_with("SIZE")).unwrap_or_default();
                (g.size(), g.lines().iter().filter(|l| !l.trim().is_empty()).count(), child)
            });
            let grid_ok = grid_size == (usize::from(cols), usize::from(rows));
            // Prompt+command (may wrap at 40 columns), the size line, the next prompt.
            let clean = busy_rows <= 5;
            all &= agreed && grid_ok && clean && last_kept;
            details.push(format!(
                "{cols}x{rows}: child `{child}`, grid {}x{}, rows in use after cls {busy_rows}, last line kept {last_kept}",
                grid_size.0, grid_size.1
            ));
            dump(ctx, v, shell, &format!("resize-{cols}x{rows}"), &s);
        }
        s.close(false);
        push("resize 80x24→40x12→120x40→80x24", Some(all), details.join("; "));
    }

    // Russian: typed input echoed by the shell, and output of a program.
    if let Some(s) = fresh(80, 24) {
        // Quoted: PowerShell's echo would print the comma-separated words one per line.
        s.type_text("echo 'Привет, мир Ёж'\r");
        let typed = s.wait_for(Duration::from_secs(10), |g| g.count("Привет, мир Ёж") >= 2);
        emit(&s, shell, "russian");
        let printed = s.wait_for(Duration::from_secs(10), |g| g.contains("RU Привет, мир! Ёжик съел щи"));
        dump(ctx, v, shell, "russian", &s);
        s.close(false);
        push("russian", Some(typed && printed), format!("typed+echoed={typed}, printed={printed}"));
    }

    // Wide characters and emoji: grid column after each sample against the console's cursor.
    if let Some(s) = fresh(80, 24) {
        emit(&s, shell, "wide");
        let done = s.wait_for(Duration::from_secs(10), |g| g.contains("CUR W1="));
        let (ok, detail) = s.with(|g| {
            let cur = g.lines().into_iter().find(|l| l.starts_with("CUR ")).unwrap_or_default();
            let mut d = Vec::new();
            let mut all = done;
            for tag in ["W1", "W2", "W3", "W4"] {
                let console_x: Option<usize> = cur
                    .split_whitespace()
                    .find_map(|p| p.strip_prefix(&format!("{tag}=")))
                    .and_then(|x| x.parse().ok());
                let row = g.lines().iter().position(|l| l.starts_with(&format!("{tag} ")));
                let grid_x = row.and_then(|r| g.find_in_row(r, "|")).map(|(_, c)| c + 1);
                let wide = row.map(|r| {
                    (0..g.size().0)
                        .filter(|c| g.cell(r, *c).flags.contains(Flags::WIDE_CHAR))
                        .map(|c| g.cell(r, c).c.to_string())
                        .collect::<String>()
                });
                let agree = console_x.is_some() && console_x == grid_x;
                all &= agree;
                d.push(format!("{tag}: console x={console_x:?} grid x={grid_x:?} wide cells=`{}`", wide.unwrap_or_default()));
            }
            (all, d.join("; "))
        });
        dump(ctx, v, shell, "wide", &s);
        s.close(false);
        push("wide chars + emoji", Some(ok), detail);
    }

    // 50 MB burst.
    if let Some(s) = fresh(120, 30) {
        let peak = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sampler = s.host.as_ref().and_then(|(pid, _)| procs::open(*pid)).map(|h| {
            let (peak, stop) = (std::sync::Arc::clone(&peak), std::sync::Arc::clone(&stop));
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Acquire) {
                    if let Some(m) = procs::mem(&h) {
                        peak.fetch_max(m.private, std::sync::atomic::Ordering::AcqRel);
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            })
        });
        let bytes0 = s.bytes();
        let t0 = Instant::now();
        emit(&s, shell, "burst 50");
        let done = s.wait_for(Duration::from_secs(900), |g| g.lines().iter().any(|l| l.starts_with("BURST-DONE")));
        let secs = t0.elapsed().as_secs_f64();
        let pty_bytes = s.bytes() - bytes0;
        stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(t) = sampler {
            t.join().ok();
        }
        let own = procs::own_mem().map_or(0.0, |m| procs::mb(m.private));
        let host_peak = procs::mb(peak.load(std::sync::atomic::Ordering::Acquire));
        mem.push(format!(
            "| {} | {} during 50 MB burst (peak private, sampled 200 ms) | {} | {:.1} | — |",
            v.name(), shell.name(), v.host_exe(), host_peak
        ));
        dump(ctx, v, shell, "burst", &s);
        let c = s.close(false);
        push(
            "burst 50 MB",
            Some(done && close_ok(&c)),
            format!(
                "done={done} in {secs:.1}s ({:.2} MB/s of program output), {:.1} MB crossed the pipe; host peak {host_peak:.1} MB; our process private {own:.1} MB; {}",
                50.0 / secs, procs::mb(usize::try_from(pty_bytes).unwrap_or(0)), close_text(&c)
            ),
        );
    }

    // Kill with the program still running (job terminate), no orphans.
    if let Some(s) = fresh(80, 24) {
        s.type_text("ping -n 30 127.0.0.1\r");
        s.wait_quiet(Duration::from_millis(500), Duration::from_secs(5));
        let c = s.close(false);
        push("close (kill running)", Some(close_ok(&c)), close_text(&c));
    }
}

// ---------------------------------------------------------------- claude

fn longest_rule(g: &host::Grid) -> usize {
    g.lines()
        .iter()
        .map(|l| l.chars().filter(|c| *c == '─').count())
        .max()
        .unwrap_or(0)
}

fn claude_scenarios(api: Api, ctx: &Ctx, rows_out: &mut Vec<Row>, mem: &mut Vec<String>) {
    let v = api.variant;
    let shell = Shell::Claude;
    let mut push = |scenario: &'static str, pass: Option<bool>, detail: String| {
        println!("[{}/claude] {scenario}: {} {detail}", v.name(), pass.map_or("n/a", |p| if p { "PASS" } else { "FAIL" }));
        rows_out.push(Row { variant: v, shell, scenario, pass, detail });
    };
    if ctx.claude.is_none() {
        push("startup", None, "claude.exe not found on PATH".into());
        return;
    }
    let t0 = Instant::now();
    let s = match open(api, ctx, shell, 120, 30) {
        Ok(s) => s,
        Err(e) => {
            push("startup", Some(false), format!("open: {e}"));
            return;
        }
    };
    let prompt_box = |g: &host::Grid| {
        longest_rule(g) > 20
            && !g.contains("Enter to confirm")
            // Claude Code puts a no-break space after its `>`.
            && g.lines().iter().any(|l| l.starts_with('>') || l.starts_with('❯'))
    };
    let drawn = s.wait_for(Duration::from_secs(45), |g| g.lines().iter().filter(|l| !l.trim().is_empty()).count() >= 5 && longest_rule(g) > 20);
    let drawn_ms = t0.elapsed().as_millis();
    s.wait_quiet(Duration::from_millis(1500), Duration::from_secs(20));
    let settled_ms = t0.elapsed().as_millis();
    dump(ctx, v, shell, "first-screen", &s);
    // A one-time notice dialog may come first; Esc is its "keep things as they are" answer.
    if s.with(|g| g.contains("Enter to confirm")) {
        s.write(b"\x1b");
        s.wait_quiet(Duration::from_millis(1000), Duration::from_secs(10));
        dump(ctx, v, shell, "after-esc", &s);
    }
    if !s.wait_for(Duration::from_secs(10), prompt_box) {
        push("startup", Some(false), "no prompt box (a dialog stays up); see dumps".into());
        s.close(false);
        return;
    }
    if let Some((pid, h)) = &s.host {
        if let Some(m) = procs::mem(h) {
            mem.push(format!(
                "| {} | claude first screen | {} pid {pid} | {:.1} | {:.1} |",
                v.name(), v.host_exe(), procs::mb(m.private), procs::mb(m.working_set)
            ));
        }
    }
    push("startup", Some(drawn), format!("first byte {} ms, prompt box drawn {drawn_ms} ms, quiet {settled_ms} ms", s.first_byte().map_or(0, |d| d.as_millis())));

    let (spec, idx, named) = s.with(|g| {
        let (c, r) = g.size();
        let (mut spec, mut idx, mut named) = (0, 0, 0);
        for row in 0..r {
            for col in 0..c {
                let cell = g.cell(row, col);
                for color in [cell.fg, cell.bg] {
                    match color {
                        Color::Spec(_) => spec += 1,
                        Color::Indexed(_) => idx += 1,
                        Color::Named(NamedColor::Foreground | NamedColor::Background) => {}
                        Color::Named(_) => named += 1,
                    }
                }
            }
        }
        (spec, idx, named)
    });
    push("colors", Some(spec + idx + named > 0), format!("cells coloured: rgb {spec}, 256-palette {idx}, 16-named {named}"));

    let mouse = s.with(host::Grid::mode).intersects(TermMode::MOUSE_MODE);
    push("mouse", None, format!("claude asked for mouse reports on its first screen: {mouse} (nothing to test otherwise)"));

    s.type_text("navak echo test");
    let echo = s.wait_for(Duration::from_secs(10), |g| g.contains("navak echo test"));
    push("echo (typed into prompt, not sent)", Some(echo), String::new());

    s.type_text(" привет ёж");
    let ru = s.wait_for(Duration::from_secs(10), |g| g.contains("привет ёж"));
    push("russian (typed)", Some(ru), String::new());

    s.type_text(" 中😀x");
    let wide_seen = s.wait_for(Duration::from_secs(10), |g| g.contains("中😀x"));
    s.wait_quiet(Duration::from_millis(500), Duration::from_secs(5));
    let wide = s.with(|g| {
        g.find("中😀x").map(|(r, c)| {
            let a = g.cell(r, c);
            let b = g.cell(r, c + 2);
            let x = g.cell(r, c + 4);
            format!("中 wide={} at col {c}; next cell `{}` wide={}; `x` at +4 = `{}`", a.flags.contains(Flags::WIDE_CHAR), b.c, b.flags.contains(Flags::WIDE_CHAR), x.c)
        })
    });
    dump(ctx, v, shell, "typed", &s);
    let wide_ok = wide_seen && wide.as_deref().is_some_and(|w| w.contains("wide=true") && w.ends_with("= `x`"));
    push("wide chars + emoji (typed)", Some(wide_ok), wide.unwrap_or_else(|| "not found on grid".into()));

    let mut details = Vec::new();
    let mut all = true;
    for (cols, rows) in [(80_u16, 24_u16), (140, 40)] {
        if s.resize(cols, rows).is_err() {
            all = false;
            continue;
        }
        s.wait_quiet(Duration::from_millis(800), Duration::from_secs(10));
        let (rule, kept, size) = s.with(|g| (longest_rule(g), g.contains("navak echo test"), g.size()));
        // The prompt box's rule spans the width (Claude Code draws it edge to edge).
        let fits = rule <= usize::from(cols) && rule + 6 >= usize::from(cols);
        all &= fits && kept && size == (usize::from(cols), usize::from(rows));
        details.push(format!("{cols}x{rows}: longest ─ rule {rule}, typed text kept {kept}"));
        dump(ctx, v, shell, &format!("resize-{cols}x{rows}"), &s);
    }
    push("resize 120x30→80x24→140x40", Some(all), details.join("; "));

    // Ctrl+C clears the input, the next two exit.
    for _ in 0..3 {
        s.write(b"\x03");
        std::thread::sleep(Duration::from_millis(600));
    }
    let exited = s.child_exited(Duration::from_secs(10));
    dump(ctx, v, shell, "exit", &s);
    let c = s.close(exited);
    push("close (Ctrl+C ×3)", Some(exited && close_ok(&c)), close_text(&c));
}

// ---------------------------------------------------------------- main

fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(name)).find(|f| f.is_file()))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("emit") {
        let code = emit::run(args.get(2).map_or("", String::as_str), args.get(3).map(String::as_str));
        std::process::exit(code);
    }
    // Children should see what a real terminal gives them: colours allowed, truecolor declared.
    // SAFETY: single-threaded here, before any thread is started.
    unsafe {
        std::env::remove_var("NO_COLOR");
        std::env::set_var("COLORTERM", "truecolor");
    }
    let which = args.get(2).map_or("both", String::as_str);
    let shells: Vec<Shell> = args.get(3).map_or("cmd,powershell,claude", String::as_str)
        .split(',')
        .filter_map(|s| match s {
            "cmd" => Some(Shell::Cmd),
            "powershell" => Some(Shell::PowerShell),
            "claude" => Some(Shell::Claude),
            _ => None,
        })
        .collect();
    let exe = std::env::current_exe().expect("current exe");
    let exe_dir = exe.parent().expect("exe dir").to_path_buf();
    // target/release/terminal-proto.exe → prototypes/terminal
    let proto_dir = exe_dir.parent().and_then(Path::parent).expect("prototype dir").to_path_buf();
    let dll = proto_dir.join("vendor").join("x64").join("conpty.dll");
    let out_dir = proto_dir.join("out");
    std::fs::create_dir_all(out_dir.join("dumps")).expect("out dir");
    let ctx = Ctx {
        exe_dir,
        out_dir: out_dir.clone(),
        claude: std::env::var_os("TERMPROTO_CLAUDE").map(PathBuf::from).or_else(|| find_on_path("claude.exe")),
        claude_cwd: std::env::var_os("TERMPROTO_CLAUDE_CWD").map_or_else(|| proto_dir.clone(), PathBuf::from),
    };

    let mut variants = Vec::new();
    if which != "bundled" {
        variants.push(Api::load(None).expect("system ConPTY"));
    }
    if which != "system" {
        variants.push(Api::load(Some(&dll)).expect("bundled conpty.dll"));
    }

    let mut rows = Vec::new();
    let mut mem = Vec::new();
    for api in variants {
        for &shell in &shells {
            match shell {
                Shell::Claude => claude_scenarios(api, &ctx, &mut rows, &mut mem),
                _ => shell_scenarios(api, &ctx, shell, &mut rows, &mut mem),
            }
        }
    }

    let mut md = String::from("| вариант | программа | сценарий | итог | подробности |\n|---|---|---|---|---|\n");
    for r in &rows {
        let _ = writeln!(
            md,
            "| {} | {} | {} | {} | {} |",
            r.variant.name(), r.shell.name(), r.scenario,
            r.pass.map_or("—", |p| if p { "да" } else { "НЕТ" }),
            r.detail.replace('|', "\\|")
        );
    }
    md.push_str("\n| вариант | когда | процесс | private, МБ | working set, МБ |\n|---|---|---|---|---|\n");
    for m in &mem {
        md.push_str(m);
        md.push('\n');
    }
    let leftover = procs::our_hosts();
    let _ = writeln!(md, "\nconsole hosts still alive under this process at the end: {}", leftover.len());
    let name = format!("results-{which}-{}.md", args.get(3).map_or("all", String::as_str).replace(',', "+"));
    std::fs::write(out_dir.join(&name), &md).expect("write results");
    println!("\n{md}");
}
