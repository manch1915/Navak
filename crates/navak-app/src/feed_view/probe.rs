//! A check of the feed without live input (`navak-app --feed-act=…`).
//!
//! Once a feed is open (`--act=pick:<title>` opens one), the steps run one
//! after another, each with the handler a key or a click would run, and a
//! `FEED` line after each says what the feed shows: rows, the rows drawn,
//! whether the view follows the end, the «to latest» button and its count.
//! Steps: `top` (scroll up until the whole history is in), `up:<px>`,
//! `down:<px>`, `latest` (the button), `card:<n>` (open or close the n-th
//! tool card, from the end when negative), `prev` (the Up key's keyboard
//! cursor step), `fold:<n>` (open the first fold of the n-th card's
//! diff), `image:<n>` (open the n-th picture large), `close` (close it),
//! `row:<n>` (put row n at the top), the keyboard's jumps `msg:prev`,
//! `msg:next`, `step:prev`, `step:next`, `turn` (start of the turn),
//! `toggle` (`Enter` on the cursor), `esc`, `copyblock` (`Ctrl+Shift+C`),
//! the selection `select:<n>.<a>-<m>.<b>` (row n character a to row m
//! character b; `end` for a row's end), `selectall` (`Ctrl+A`),
//! `extend:up` / `extend:down` (`Shift+Up` / `Shift+Down`), `copy`
//! (`Ctrl+C`: prints what went to the clipboard as a `FEED copied=` line),
//! `wait:<frames>`, `until:<kind>` (wait until a tool card of that kind,
//! as `tools=` names it, is loaded), `dump` and `quit`. Each line lists
//! the tool cards as `tools=<kind>:<subject>|…`, spaces of a subject as
//! `_`. The window takes no focus.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, Entity, Window};

use super::FeedView;
use super::copy::END;
use super::nav::Jump;
use crate::feed::Follow;

/// One step of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedStep {
    /// Scroll up until the start of the session is in and shown.
    Top,
    /// Scroll up by so many pixels.
    Up(u32),
    /// Scroll down by so many pixels.
    Down(u32),
    /// The «to latest» button.
    Latest,
    /// Open or close the n-th tool card (negative: from the end).
    Card(isize),
    /// Move the keyboard cursor one row up, as the Up key does.
    Previous,
    /// Open or close the first fold of the n-th card's diff.
    Fold(isize),
    /// Open the n-th picture large (negative: from the end).
    Image(isize),
    /// Close the large picture.
    Close,
    /// Put row n at the top of the view.
    Row(usize),
    /// A jump of the keyboard cursor.
    Jump(Jump),
    /// `Enter` on the keyboard cursor's card.
    Toggle,
    /// `Esc`.
    Escape,
    /// Copy the block under the keyboard cursor.
    CopyBlock,
    /// Select from (row, character) to (row, character).
    Select((usize, usize), (usize, usize)),
    /// Select everything loaded.
    SelectAll,
    /// Grow the selection by a row, down when `true`.
    Extend(bool),
    /// Copy the selection.
    Copy,
    /// Let frames pass.
    Wait(u32),
    /// Wait until a tool card of this kind (lower case) is loaded.
    UntilTool(String),
    /// Print the state.
    Dump,
    /// Close the window.
    Quit,
}

impl FeedStep {
    /// Parses `top,up:800,card:-1,quit`.
    pub fn parse_chain(chain: &str) -> Option<Vec<Self>> {
        chain.split(',').map(Self::parse).collect()
    }

    fn parse(step: &str) -> Option<Self> {
        let (name, value) = match step.split_once(':') {
            Some((name, value)) => (name, Some(value)),
            None => (step, None),
        };
        Some(match (name, value) {
            ("top", None) => Self::Top,
            ("latest", None) => Self::Latest,
            ("dump", None) => Self::Dump,
            ("quit", None) => Self::Quit,
            ("prev", None) => Self::Previous,
            ("close", None) => Self::Close,
            ("msg", Some("prev")) => Self::Jump(Jump::PreviousMessage),
            ("msg", Some("next")) => Self::Jump(Jump::NextMessage),
            ("step", Some("prev")) => Self::Jump(Jump::PreviousStep),
            ("step", Some("next")) => Self::Jump(Jump::NextStep),
            ("turn", None) => Self::Jump(Jump::TurnStart),
            ("toggle", None) => Self::Toggle,
            ("esc", None) => Self::Escape,
            ("copyblock", None) => Self::CopyBlock,
            ("selectall", None) => Self::SelectAll,
            ("extend", Some("up")) => Self::Extend(false),
            ("extend", Some("down")) => Self::Extend(true),
            ("copy", None) => Self::Copy,
            ("select", Some(range)) => {
                let (from, to) = range.split_once('-')?;
                Self::Select(place(from)?, place(to)?)
            }
            ("row", Some(n)) => Self::Row(n.parse().ok()?),
            ("fold", Some(n)) => Self::Fold(n.parse().ok()?),
            ("image", Some(n)) => Self::Image(n.parse().ok()?),
            ("up", Some(px)) => Self::Up(px.parse().ok()?),
            ("down", Some(px)) => Self::Down(px.parse().ok()?),
            ("card", Some(n)) => Self::Card(n.parse().ok()?),
            ("wait", Some(n)) => Self::Wait(n.parse().ok()?),
            ("until", Some(kind)) if !kind.is_empty() => Self::UntilTool(kind.to_owned()),
            _ => return None,
        })
    }
}

/// `<row>.<character>`, `end` for the end of the row.
fn place(text: &str) -> Option<(usize, usize)> {
    let (row, at) = text.split_once('.')?;
    let at = if at == "end" { END } else { at.parse().ok()? };
    Some((row.parse().ok()?, at))
}

/// `text` on one line, quoted and escaped, at most `limit` characters of
/// it.
fn quoted(text: &str, limit: usize) -> String {
    let shown: String = text.chars().take(limit).collect();
    format!("{shown:?}")
}

/// Characters of a copied text printed in a `FEED copied=` line.
const COPIED_SHOWN: usize = 4000;

/// Frames between steps, so pages and layouts settle.
const SETTLE_FRAMES: u32 = 12;
/// Pixels per frame on the way to the top.
const TOP_STEP_PX: f32 = 1200.;

struct State {
    steps: Vec<FeedStep>,
    next: usize,
    wait: u32,
    started: bool,
}

/// The check; cheap to clone.
#[derive(Clone)]
pub struct FeedProbe(Rc<RefCell<State>>);

impl FeedProbe {
    /// A check of `steps`.
    pub fn new(steps: Vec<FeedStep>) -> Self {
        Self(Rc::new(RefCell::new(State {
            steps,
            next: 0,
            wait: SETTLE_FRAMES,
            started: false,
        })))
    }

    /// Starts once; later calls do nothing.
    pub fn start(&self, feed: Entity<FeedView>, window: &Window) {
        {
            let mut state = self.0.borrow_mut();
            if state.started {
                return;
            }
            state.started = true;
        }
        self.schedule(feed, window);
    }

    fn schedule(&self, feed: Entity<FeedView>, window: &Window) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| this.tick(feed, window, cx));
    }

    fn tick(&self, feed: Entity<FeedView>, window: &mut Window, cx: &mut App) {
        // Keep frames coming while the check runs.
        feed.update(cx, |_, cx| cx.notify());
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
                println!("FEED done");
                return;
            }
            self.schedule(feed, window);
            return;
        };
        let finished = feed.update(cx, |view, cx| match &step {
            FeedStep::Fold(n) => {
                if !view.toggle_nth_fold(*n, cx) {
                    println!("FEED note=\"no card {n}\"");
                }
                true
            }
            FeedStep::Image(n) => {
                if !view.open_nth_image(*n, window, cx) {
                    println!("FEED note=\"no picture {n}\"");
                }
                true
            }
            FeedStep::Close => {
                view.close_viewer(window, cx);
                true
            }
            FeedStep::Row(n) => {
                view.show_row(*n, cx);
                true
            }
            FeedStep::Top => {
                let at_start = view.model().feed().older_cursor().is_none()
                    && view.list_state().logical_scroll_top().item_ix == 0
                    && view.list_state().logical_scroll_top().offset_in_item <= gpui_kit::px(0.);
                if !at_start {
                    view.scroll_by(-TOP_STEP_PX, cx);
                }
                at_start
            }
            FeedStep::Up(px) => {
                view.scroll_by(-(*px as f32), cx);
                true
            }
            FeedStep::Down(px) => {
                view.scroll_by(*px as f32, cx);
                true
            }
            FeedStep::Latest => {
                view.jump_to_latest(cx);
                true
            }
            FeedStep::Card(n) => {
                if !view.toggle_nth_card(*n, cx) {
                    println!("FEED note=\"no card {n}\"");
                }
                true
            }
            FeedStep::Previous => {
                view.cursor_up(cx);
                true
            }
            FeedStep::Jump(jump) => {
                if view.jump(*jump, cx).is_none() {
                    println!("FEED note=\"no rows\"");
                }
                true
            }
            FeedStep::Toggle => {
                if !view.toggle_cursor(cx) {
                    println!("FEED note=\"no cursor\"");
                }
                true
            }
            FeedStep::Escape => {
                if !view.clear_focus(window, cx) {
                    println!("FEED note=\"esc leaves the feed\"");
                }
                true
            }
            FeedStep::CopyBlock => {
                match view.copy_block(cx) {
                    Some(copy) => println!(
                        "FEED copied={} chars={} partial={}",
                        quoted(&copy.text, COPIED_SHOWN),
                        copy.text.chars().count(),
                        copy.partial
                    ),
                    None => println!("FEED note=\"nothing to copy\""),
                }
                true
            }
            FeedStep::Select(from, to) => {
                if !view.select_range(*from, *to, cx) {
                    println!("FEED note=\"no rows {from:?} {to:?}\"");
                }
                true
            }
            FeedStep::SelectAll => {
                view.select_all(window, cx);
                true
            }
            FeedStep::Extend(down) => {
                view.extend_selection(*down, cx);
                true
            }
            FeedStep::Copy => {
                match view.copy_selection(cx) {
                    Some(text) => {
                        let on_clipboard = cx
                            .read_from_clipboard()
                            .and_then(|item| item.text())
                            .is_some_and(|clip| clip == text);
                        println!(
                            "FEED copied={} chars={} lines={} clipboard_match={on_clipboard}",
                            quoted(&text, COPIED_SHOWN),
                            text.chars().count(),
                            text.lines().count()
                        );
                    }
                    None => println!("FEED note=\"no selection\""),
                }
                true
            }
            FeedStep::UntilTool(kind) => tools(view)
                .iter()
                .any(|tool| tool.split_once(':').is_some_and(|(k, _)| k == kind)),
            FeedStep::Wait(_) | FeedStep::Dump | FeedStep::Quit => true,
        });
        if finished {
            let mut state = self.0.borrow_mut();
            state.next += 1;
            state.wait = match step {
                FeedStep::Wait(frames) => frames,
                _ => SETTLE_FRAMES,
            };
        }
        if finished && !matches!(step, FeedStep::Wait(_)) {
            println!("FEED step={step:?} {}", report(feed.read(cx)));
        }
        if step == FeedStep::Quit {
            println!("FEED done");
            cx.quit();
            return;
        }
        self.schedule(feed, window);
    }
}

/// The tool cards loaded, each as `<kind>:<subject>` from its summary.
fn tools(view: &FeedView) -> Vec<String> {
    let feed = view.model().feed();
    (0..feed.len())
        .filter_map(|index| match feed.entry(index)? {
            crate::feed::EntryView::Tool(card) => {
                let summary = card.summary();
                let kind = format!("{:?}", summary.kind).to_lowercase();
                Some(format!("{kind}:{}", summary.subject.replace(' ', "_")))
            }
            _ => None,
        })
        .collect()
}

/// The state of the feed in one line.
pub fn report(view: &FeedView) -> String {
    let feed = view.model().feed();
    let top = view.list_state().logical_scroll_top();
    let drawn = view.drawn_rows().map_or_else(
        || "-".to_owned(),
        |rows| format!("{}..{}", rows.start, rows.end),
    );
    let (follow, button) = match view.follow() {
        Follow::Following => ("following", "none".to_owned()),
        Follow::Jumping => ("jumping", "none".to_owned()),
        Follow::Reading { unseen, .. } => ("reading", format!("{unseen}")),
    };
    let cursor = view.cursor_row();
    let viewport = view.list_state().viewport_bounds();
    let cursor_visible = cursor
        .and_then(|row| view.list_state().bounds_for_item(row))
        .is_some_and(|row| row.bottom() > viewport.top() && row.top() < viewport.bottom());
    let cursor = cursor.map_or_else(|| "-".to_owned(), |row| row.to_string());
    let selection = view
        .selection()
        .and_then(|selection| selection.bounds(feed))
        .map_or_else(
            || "-".to_owned(),
            |b| {
                let end = |at: usize| {
                    if at == END {
                        "end".to_owned()
                    } else {
                        at.to_string()
                    }
                };
                format!(
                    "{}.{}-{}.{}",
                    b.first,
                    b.first_offset,
                    b.last,
                    end(b.last_offset)
                )
            },
        );
    let tools = match tools(view).join("|") {
        none if none.is_empty() => "-".to_owned(),
        some => some,
    };
    let (code_blocks, code_jobs, code_lines) = view.code_counts();
    let (diffs, (diff_jobs, _, diff_stopped)) = view.diff_counts();
    let (thumb_bytes, (asked, decoded, evicted)) = view.media_counts();
    format!(
        "rows={} top_row={} drawn={drawn} follow={follow} list_follows_tail={} to_latest={button} older_left={} loading_older={} text_states={} text_ops={} phase={:?} cursor={cursor} cursor_visible={cursor_visible} selection={selection} tools={tools} code_blocks={code_blocks} code_jobs={code_jobs} code_lines={code_lines} diffs={diffs} diff_jobs={diff_jobs} diff_stopped={diff_stopped} thumb_bytes={thumb_bytes} asked={asked} decoded={decoded} evicted={evicted} held: {}",
        feed.len(),
        top.item_ix,
        view.list_state().is_following_tail(),
        feed.older_cursor().is_some(),
        view.model().loading_older(),
        view.text_states(),
        view.text_ops(),
        view.model().phase(),
        view.owners(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_of_steps_parses() {
        assert_eq!(
            FeedStep::parse_chain("until:command,dump"),
            Some(vec![
                FeedStep::UntilTool("command".to_owned()),
                FeedStep::Dump
            ])
        );
        assert_eq!(FeedStep::parse_chain("until:"), None);
        assert_eq!(
            FeedStep::parse_chain("top,up:800,card:-1,latest,fold:-2,image:0,close,wait:30,quit"),
            Some(vec![
                FeedStep::Top,
                FeedStep::Up(800),
                FeedStep::Card(-1),
                FeedStep::Latest,
                FeedStep::Fold(-2),
                FeedStep::Image(0),
                FeedStep::Close,
                FeedStep::Wait(30),
                FeedStep::Quit,
            ])
        );
        assert_eq!(
            FeedStep::parse_chain(
                "msg:prev,msg:next,step:prev,step:next,turn,toggle,esc,copyblock,select:3.0-40.end,selectall,extend:up,extend:down,copy"
            ),
            Some(vec![
                FeedStep::Jump(Jump::PreviousMessage),
                FeedStep::Jump(Jump::NextMessage),
                FeedStep::Jump(Jump::PreviousStep),
                FeedStep::Jump(Jump::NextStep),
                FeedStep::Jump(Jump::TurnStart),
                FeedStep::Toggle,
                FeedStep::Escape,
                FeedStep::CopyBlock,
                FeedStep::Select((3, 0), (40, END)),
                FeedStep::SelectAll,
                FeedStep::Extend(false),
                FeedStep::Extend(true),
                FeedStep::Copy,
            ])
        );
        assert_eq!(FeedStep::parse_chain("select:3-4"), None);
        assert_eq!(FeedStep::parse_chain("msg:up"), None);
        assert_eq!(FeedStep::parse_chain("top,fly"), None);
        assert_eq!(FeedStep::parse_chain("up:x"), None);
    }
}
