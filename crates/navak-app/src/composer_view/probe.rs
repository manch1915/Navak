//! A check of the message field without live input
//! (`navak-app --composer-act=…`).
//!
//! Once a session is open (`--act=pick:<title>` opens one), the steps run
//! one after another and a `COMPOSER` line after each says what the field
//! holds (counts, never the text), how the session looks to it, whether a
//! message is on its way and where focus is. Steps: `focus` (focus into the
//! field), `type:<text>` (inserted at the caret; `\n` is a line break),
//! `paste:<bytes>` (that many bytes of mixed Cyrillic and Latin lines in one
//! insertion), `key:<keys>` (a real keystroke through the window's keymap:
//! `enter`, `shift-enter`, `ctrl-enter`, `escape`, `ctrl-a`, `ctrl-c`, `f6`,
//! `shift-f6`, and for the menu at the caret `up`, `down`, `pagedown`,
//! `pageup`, `tab`), `state:<idle|turn|asleep|failed>` (the session's state as
//! the field sees it), `link:<down|up>`, `clear`, `clipboard:seed` (puts a
//! known text of [`CLIPBOARD_SEED`] characters on the clipboard, so a copy
//! that did nothing shows), `expect:<key>=<value>` (the next state line must
//! say so; a miss prints `COMPOSER expect_failed`), `wait:<frames>`, `dump`
//! and `quit`. The state line names the menu (`menu=command|mention|-`), its
//! status, its rows and items, the selected item (`menu_pick`, spaces as
//! `_`), the chips in the text and the file index's size. `\,` in a step is a comma, `\n` a line break. Before it
//! ends the check prints `COMPOSER failed=<misses>`. The window takes no
//! focus from the desktop.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::input::RopeExt as _;
use gpui_kit::{App, Entity, Keystroke, Window};
use navak_core::model::SessionState;

use super::ComposerView;
use crate::feed_view::FeedView;

/// Keys a `key:` step may press.
pub const KEYS: [&str; 14] = [
    "enter",
    "shift-enter",
    "ctrl-enter",
    "escape",
    "ctrl-a",
    "ctrl-c",
    "f6",
    "shift-f6",
    "up",
    "down",
    "pageup",
    "pagedown",
    "tab",
    "ctrl-shift-backspace",
];

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerStep {
    /// Focus into the field.
    Focus,
    /// Insert text at the caret.
    Type(String),
    /// Insert so many bytes at once.
    Paste(usize),
    /// Attach a file from disk, as a drop does.
    Attach(String),
    /// Paste a screen picture of `width`×`height` from the clipboard.
    PasteImage(u32, u32),
    /// Paste so many bytes of text from the clipboard: a long one becomes
    /// an attachment.
    PasteText(usize),
    /// Press keys (one of [`KEYS`]).
    Key(&'static str),
    /// The session's state as the field sees it.
    State(SessionState),
    /// The link to the engine down (`true`) or back.
    Link(bool),
    /// Empty the field.
    Clear,
    /// Put [`CLIPBOARD_SEED`] on the clipboard.
    SeedClipboard,
    /// The state line must hold `key=value`.
    Expect(String, String),
    /// Let frames pass.
    Wait(u32),
    /// Print the state.
    Dump,
    /// Close the window.
    Quit,
}

/// A text the `clipboard:seed` step puts on the clipboard.
pub const CLIPBOARD_SEED: &str = "navak-clipboard-seed";

/// A chain of steps with a step that is not one. Names its place only: a
/// `type:` step may carry text that has no business in a log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("step {0} is not a known step")]
pub struct ChainError(pub usize);

impl ComposerStep {
    /// Parses `focus,type:привет,key:enter,dump`; the error names the
    /// first bad step, counted from 1.
    pub fn parse_chain(chain: &str) -> Result<Vec<Self>, ChainError> {
        split_steps(chain)
            .iter()
            .enumerate()
            .map(|(index, step)| Self::parse(step).ok_or(ChainError(index + 1)))
            .collect()
    }

    fn parse(step: &str) -> Option<Self> {
        let (name, value) = match step.split_once(':') {
            Some((name, value)) => (name, Some(value)),
            None => (step, None),
        };
        Some(match (name, value) {
            ("focus", None) => Self::Focus,
            ("clear", None) => Self::Clear,
            ("dump", None) => Self::Dump,
            ("quit", None) => Self::Quit,
            ("type", Some(text)) => Self::Type(text.replace("\\n", "\n")),
            ("clipboard", Some("seed")) => Self::SeedClipboard,
            ("expect", Some(pair)) => {
                let (key, value) = pair.split_once('=')?;
                Self::Expect(key.to_owned(), value.to_owned())
            }
            ("paste", Some(bytes)) => Self::Paste(bytes.parse().ok()?),
            ("attach", Some(path)) => Self::Attach(path.to_owned()),
            ("paste-image", Some(size)) => {
                let (w, h) = size.split_once('x')?;
                Self::PasteImage(w.parse().ok()?, h.parse().ok()?)
            }
            ("paste-text", Some(bytes)) => Self::PasteText(bytes.parse().ok()?),
            ("key", Some(keys)) => Self::Key(KEYS.into_iter().find(|k| *k == keys)?),
            ("state", Some("idle")) => Self::State(SessionState::Idle),
            ("state", Some("turn")) => Self::State(SessionState::Active),
            ("state", Some("asleep")) => Self::State(SessionState::Asleep),
            ("state", Some("failed")) => Self::State(SessionState::Failed),
            ("link", Some("down")) => Self::Link(true),
            ("link", Some("up")) => Self::Link(false),
            ("wait", Some(n)) => Self::Wait(n.parse().ok()?),
            _ => return None,
        })
    }
}

/// Steps split on commas; `\,` is a comma inside a step.
fn split_steps(chain: &str) -> Vec<String> {
    let mut steps = vec![String::new()];
    let mut chars = chain.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&',') => {
                chars.next();
                if let Some(step) = steps.last_mut() {
                    step.push(',');
                }
            }
            ',' => steps.push(String::new()),
            c => {
                if let Some(step) = steps.last_mut() {
                    step.push(c);
                }
            }
        }
    }
    steps
}

/// `bytes` bytes (or a few less, never splitting a character) of lines in
/// Cyrillic and Latin: what a pasted log looks like.
pub fn sample_text(bytes: usize) -> String {
    const LINE: &str = "Строка журнала 0042: build ok, тесты прошли — 12 из 12 ✓\n";
    let mut text = LINE.repeat(bytes / LINE.len() + 1);
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

/// Frames between steps, so layouts and answers settle.
const SETTLE_FRAMES: u32 = 12;

struct State {
    steps: Vec<ComposerStep>,
    next: usize,
    wait: u32,
    started: bool,
    feed: Option<Entity<FeedView>>,
    /// Characters on the clipboard after the last copy.
    clipboard_chars: Option<usize>,
    /// Expectations waiting for the next state line.
    expects: Vec<(String, String)>,
    /// Expectations missed.
    failed: u32,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct ComposerProbe(Rc<RefCell<State>>);

impl ComposerProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<ComposerStep>) -> Self {
        Self(Rc::new(RefCell::new(State {
            steps,
            next: 0,
            wait: SETTLE_FRAMES,
            started: false,
            feed: None,
            clipboard_chars: None,
            expects: Vec::new(),
            failed: 0,
        })))
    }

    /// The feed, for where focus is and its selection.
    pub fn with_feed(self, feed: Entity<FeedView>) -> Self {
        self.0.borrow_mut().feed = Some(feed);
        self
    }

    /// Starts once; later calls do nothing.
    pub fn start(&self, field: Entity<ComposerView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        self.schedule(field, window);
    }

    fn schedule(&self, field: Entity<ComposerView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(field, window, cx));
    }

    fn tick(&self, field: Entity<ComposerView>, window: &mut Window, cx: &mut App) {
        field.update(cx, |_, cx| cx.notify());
        let step = {
            let mut state = self.0.borrow_mut();
            if state.wait > 0 {
                state.wait -= 1;
                None
            } else {
                state.steps.get(state.next).cloned()
            }
        };
        let Some(step) = step else {
            let done = {
                let state = self.0.borrow();
                state.next >= state.steps.len() && state.wait == 0
            };
            if done {
                self.finish();
                return;
            }
            self.schedule(field, window);
            return;
        };
        match &step {
            ComposerStep::Focus => {
                let focused = field.update(cx, |view, cx| view.take_focus(window, cx));
                if !focused {
                    println!("COMPOSER note=\"no session to write to\"");
                }
            }
            ComposerStep::Type(text) => {
                field.update(cx, |view, cx| view.type_text(text, window, cx));
            }
            ComposerStep::Paste(bytes) => {
                let text = sample_text(*bytes);
                field.update(cx, |view, cx| view.type_text(&text, window, cx));
            }
            ComposerStep::Attach(path) => {
                field.update(cx, |view, cx| {
                    view.drop_paths(&[std::path::PathBuf::from(path)], cx);
                });
            }
            ComposerStep::PasteImage(width, height) => {
                let item = screen_picture(*width, *height);
                field.update(cx, |view, cx| view.paste(&item, cx));
            }
            ComposerStep::PasteText(bytes) => {
                let text = sample_text(*bytes);
                let item = gpui_kit::ClipboardItem::new_string(text.clone());
                let taken = field.update(cx, |view, cx| view.paste(&item, cx));
                if !taken {
                    field.update(cx, |view, cx| view.type_text(&text, window, cx));
                }
            }
            ComposerStep::Key(keys) => match Keystroke::parse(keys) {
                Ok(keystroke) => {
                    window.dispatch_keystroke(keystroke, cx);
                    if *keys == "ctrl-c" {
                        let chars = cx
                            .read_from_clipboard()
                            .and_then(|item| item.text())
                            .map_or(0, |text| text.chars().count());
                        self.0.borrow_mut().clipboard_chars = Some(chars);
                    }
                }
                Err(error) => println!("COMPOSER note=\"bad keys {keys}: {error}\""),
            },
            ComposerStep::State(state) => {
                field.update(cx, |view, cx| view.set_state(*state, window, cx));
            }
            ComposerStep::Link(down) => {
                field.update(cx, |view, cx| view.set_link_down(*down, window, cx));
            }
            ComposerStep::Clear => field.update(cx, |view, cx| view.clear(window, cx)),
            ComposerStep::SeedClipboard => {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                    CLIPBOARD_SEED.to_owned(),
                ));
            }
            ComposerStep::Expect(key, value) => {
                self.0
                    .borrow_mut()
                    .expects
                    .push((key.clone(), value.clone()));
            }
            ComposerStep::Wait(_) | ComposerStep::Dump | ComposerStep::Quit => {}
        }
        {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                ComposerStep::Wait(frames) => frames,
                ComposerStep::Expect(..) | ComposerStep::SeedClipboard => 0,
                _ => SETTLE_FRAMES,
            };
        }
        if !matches!(
            step,
            ComposerStep::Wait(_) | ComposerStep::Expect(..) | ComposerStep::SeedClipboard
        ) {
            let (feed, clipboard) = {
                let state = self.0.borrow();
                (state.feed.clone(), state.clipboard_chars)
            };
            let line = report(&field, feed.as_ref(), clipboard, window, cx);
            println!("COMPOSER step={} {line}", step_name(&step));
            self.check(&line);
        }
        if step == ComposerStep::Quit {
            self.finish();
            cx.quit();
            return;
        }
        self.schedule(field, window);
    }
}

impl ComposerProbe {
    /// Checks the waiting expectations against a state line.
    fn check(&self, line: &str) {
        let mut state = self.0.borrow_mut();
        for (key, want) in std::mem::take(&mut state.expects) {
            let got = field_of(line, &key).unwrap_or("<none>");
            if got != want {
                state.failed += 1;
                println!("COMPOSER expect_failed key={key} want={want} got={got}");
            }
        }
    }

    fn finish(&self) {
        let mut state = self.0.borrow_mut();
        // Expectations no state line came for are misses too.
        let unchecked = std::mem::take(&mut state.expects).len() as u32;
        state.failed += unchecked;
        println!("COMPOSER failed={}", state.failed);
        println!("COMPOSER done");
    }
}

/// The value of `key` in a `key=value` state line.
pub fn field_of<'l>(line: &'l str, key: &str) -> Option<&'l str> {
    line.split(' ')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
}

/// The step without its text: the log carries counts only.
fn step_name(step: &ComposerStep) -> String {
    match step {
        ComposerStep::Type(text) => format!("type({})", text.chars().count()),
        // A path names the user's folders; the log keeps only that a file came.
        ComposerStep::Attach(_) => "attach".to_owned(),
        other => format!("{other:?}"),
    }
}

/// The state of the field in one line: counts and states, no text.
pub fn report(
    field: &Entity<ComposerView>,
    feed: Option<&Entity<FeedView>>,
    clipboard_chars: Option<usize>,
    window: &Window,
    cx: &mut App,
) -> String {
    let in_field = field.read(cx).has_focus(window, cx);
    // An inactive window gets no focus events (`Blur`): worth seeing when a
    // check behaves differently in the background.
    let active = window.is_window_active();
    let (in_feed, feed_selection, feed_rows) = feed.map_or((false, false, 0), |feed| {
        let view = feed.read(cx);
        (
            gpui_kit::Focusable::focus_handle(view, cx).contains_focused(window, cx),
            view.selection().is_some(),
            view.model().feed().len(),
        )
    });
    let focus = if in_field {
        "field"
    } else if in_feed {
        "feed"
    } else {
        "other"
    };
    let (input_selection, rows_shown) = {
        let input = field.read(cx).input().read(cx);
        (input.selected_range(), input.text().lines_len())
    };
    field.update(cx, |view, cx| {
        let phase = view.phase();
        let sending = view.is_sending();
        let sent = view.sent_count();
        let notice = view
            .notice()
            .map_or_else(|| "-".to_owned(), |notice| format!("{notice:?}").replace(' ', ""));
        let can_send = view.can_send();
        let frames = view.frames();
        let session = view.session().map(|id| id.0.clone()).unwrap_or_default();
        let clipboard = clipboard_chars.map_or_else(|| "-".to_owned(), |n| n.to_string());
        let menu = menu_state(view.popup());
        let saves = view.draft_saves();
        let (index_bytes, index_entries) = view.index_size();
        let model = view.model(cx);
        let text = model.buffer().text();
        let query = model
            .query()
            .map_or_else(|| "-".to_owned(), |q| format!("{:?}", q.kind));
        let chips = model.buffer().chips();
        let items = model.attachments().items();
        let count = |f: fn(&crate::composer::AttachmentStatus) -> bool| {
            items.iter().filter(|item| f(&item.status)).count()
        };
        let attach = format!(
            "attachments={} attach_ready={} attach_refused={} attach_waiting={} draft_saves={saves}",
            items.len(),
            count(|s| matches!(s, crate::composer::AttachmentStatus::Ready { .. })),
            count(|s| matches!(s, crate::composer::AttachmentStatus::Refused(_))),
            count(|s| matches!(
                s,
                crate::composer::AttachmentStatus::Waiting
                    | crate::composer::AttachmentStatus::Uploading { .. }
            )),
        );
        let chip_kinds: Vec<&str> = chips
            .iter()
            .map(|chip| match chip.kind {
                crate::composer::ChipKind::Path(_) => "path",
                crate::composer::ChipKind::Command(_) => "command",
                crate::composer::ChipKind::PageElement(_) => "page-element",
            })
            .collect();
        format!(
            "session={session} phase={phase:?} chars={} bytes={} lines={rows_shown} caret={} selection={}-{} sending={sending} sent={sent} can_send={can_send} notice={notice} query={query} {menu} {attach} chips={} chip_kinds={} index_entries={index_entries} index_bytes={index_bytes} focus={focus} feed_selection={feed_selection} feed_rows={feed_rows} clipboard_chars={clipboard} frames={frames} window_active={active}",
            text.chars().count(),
            text.len(),
            model.buffer().caret(),
            input_selection.start,
            input_selection.end,
            chips.len(),
            if chip_kinds.is_empty() { "-".to_owned() } else { chip_kinds.join("+") },
        )
    })
}

/// A clipboard holding a screen picture, as Windows gives one: a BMP.
fn screen_picture(width: u32, height: u32) -> gpui_kit::ClipboardItem {
    let pixels = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([(x / 8 % 256) as u8, (y / 8 % 256) as u8, 128])
    });
    let mut bytes = std::io::Cursor::new(Vec::new());
    let _ = image::DynamicImage::ImageRgb8(pixels).write_to(&mut bytes, image::ImageFormat::Bmp);
    let picture = gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Bmp, bytes.into_inner());
    gpui_kit::ClipboardItem::new_image(&picture)
}

/// The menu's part of a state line.
pub fn menu_state(popup: &crate::composer::Popup) -> String {
    let Some(menu) = popup.menu() else {
        return "menu=- menu_status=- menu_rows=0 menu_items=0 menu_pick=-".to_owned();
    };
    let kind = match menu.kind() {
        crate::composer::TriggerKind::Command => "command",
        crate::composer::TriggerKind::Mention => "mention",
    };
    let pick = menu
        .selected()
        .map_or_else(|| "-".to_owned(), |item| item.label.replace(' ', "_"));
    format!(
        "menu={kind} menu_status={:?} menu_rows={} menu_items={} menu_pick={pick}",
        menu.status(),
        menu.rows().len(),
        menu.items().len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_names_neither_the_typed_text_nor_the_attached_path() {
        assert_eq!(
            step_name(&ComposerStep::Attach(r"C:\Users\someone\note.txt".into())),
            "attach"
        );
        assert_eq!(step_name(&ComposerStep::Type("секрет".into())), "type(6)");
    }

    #[test]
    fn a_chain_of_steps_parses() {
        assert_eq!(
            ComposerStep::parse_chain(
                "focus,type:Привет\\nмир,paste:1048576,key:shift-enter,key:enter,state:turn,link:down,clear,wait:5,dump,quit"
            ),
            Ok(vec![
                ComposerStep::Focus,
                ComposerStep::Type("Привет\nмир".to_owned()),
                ComposerStep::Paste(1_048_576),
                ComposerStep::Key("shift-enter"),
                ComposerStep::Key("enter"),
                ComposerStep::State(SessionState::Active),
                ComposerStep::Link(true),
                ComposerStep::Clear,
                ComposerStep::Wait(5),
                ComposerStep::Dump,
                ComposerStep::Quit,
            ])
        );
        assert_eq!(ComposerStep::parse_chain("key:ctrl-x"), Err(ChainError(1)));
        assert_eq!(
            ComposerStep::parse_chain("dump,state:busy"),
            Err(ChainError(2))
        );
        assert_eq!(ComposerStep::parse_chain("fly"), Err(ChainError(1)));
    }

    #[test]
    fn expectations_commas_and_the_clipboard_seed_parse() {
        assert_eq!(
            ComposerStep::parse_chain("type:a\\, b,expect:sent=1,clipboard:seed"),
            Ok(vec![
                ComposerStep::Type("a, b".to_owned()),
                ComposerStep::Expect("sent".to_owned(), "1".to_owned()),
                ComposerStep::SeedClipboard,
            ])
        );
        assert_eq!(ComposerStep::parse_chain("expect:sent"), Err(ChainError(1)));
    }

    #[test]
    fn a_state_line_is_read_by_key() {
        let line = "session=a phase=Idle chars=12 sent=1 feed_rows=61";
        assert_eq!(field_of(line, "sent"), Some("1"));
        assert_eq!(field_of(line, "chars"), Some("12"));
        assert_eq!(field_of(line, "feed"), None);
    }

    #[test]
    fn every_key_a_step_presses_parses_as_a_keystroke() {
        for keys in KEYS {
            assert!(Keystroke::parse(keys).is_ok(), "{keys}");
        }
    }

    #[test]
    fn sample_text_is_as_long_as_asked_and_whole_characters() {
        for bytes in [0, 1, 7, 1000, 1_048_576] {
            let text = sample_text(bytes);
            assert!(text.len() <= bytes && bytes - text.len() < 4, "{bytes}");
        }
    }
}
