//! Drawing the panes: one pane fills the place between the session panel
//! and the right-hand panel as before; two or more stand on resizable rows
//! and columns (`h_resizable`, `v_resizable`). The pane in front carries a
//! line in the focus colour along its top; the others are dimmed under a
//! veil that lets every click and wheel through, and a press anywhere in a
//! pane brings it to the front before the press does anything else.
//!
//! Also here: putting the saved layout back after a restart
//! ([`Restore`]) and the share of picture memory each pane keeps
//! ([`media_share`]).

use std::path::PathBuf;

use gpui_kit::component::{ResizableState, h_resizable, resizable_panel, v_flex, v_resizable};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, StyleRefinement, Styled as _, WeakEntity, Window, div, px,
};

use super::layout::Layout;
use super::pane::Pane;
use crate::i18n::Strings;
use crate::sidebar::row::PANEL_PX;
use crate::theme::{NavakTokens, px_rems};
use crate::window::MainWindow;

/// How much a pane behind is veiled: enough to tell at a glance which
/// pane the keys go to, little enough to read a stream in it.
const VEIL: f32 = 0.38;
/// Room the title bar and the status bar take from the window's height,
/// roughly: only the first sizes of the rows are read from it.
const CHROME_PX: f32 = 64.;

/// The share of the window's picture memory (`crate::media::MEMORY_LIMIT`)
/// a pane keeps: all of it alone; in a split, half for the pane in front
/// and the rest shared among the others, so the window as a whole never
/// keeps more than one feed did.
pub fn media_share(in_front: bool, panes: usize) -> usize {
    let limit = crate::media::MEMORY_LIMIT;
    match panes {
        0 | 1 => limit,
        _ if in_front => limit / 2,
        n => limit / 2 / (n - 1),
    }
}

/// The resizable states of the dividers, made again when the number of
/// rows or of panes in a row changes, so new panes start from the saved
/// shares.
#[derive(Default)]
pub struct Dividers {
    rows: Option<(usize, Entity<ResizableState>)>,
    columns: [Option<(usize, Entity<ResizableState>)>; 2],
}

impl Dividers {
    fn state(
        slot: &mut Option<(usize, Entity<ResizableState>)>,
        count: usize,
        cx: &mut Context<MainWindow>,
    ) -> Entity<ResizableState> {
        match slot {
            Some((made_for, state)) if *made_for == count => state.clone(),
            _ => {
                let state = cx.new(|_| ResizableState::default());
                *slot = Some((count, state.clone()));
                state
            }
        }
    }
}

/// The panes between the session panel and the right-hand panel.
#[allow(clippy::too_many_arguments)]
pub fn render_panes(
    layout: &Layout,
    panes: &[Pane],
    dividers: &mut Dividers,
    strings: &'static Strings,
    tokens: &NavakTokens,
    owner: WeakEntity<MainWindow>,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let by_position: Vec<&Pane> = layout
        .panes()
        .iter()
        .filter_map(|entry| panes.iter().find(|pane| pane.slot == entry.slot))
        .collect();
    let front = layout.focused_slot();
    if by_position.len() <= 1 {
        let Some(pane) = by_position.first().copied().or(panes.first()) else {
            return div().flex_1().into_any_element();
        };
        // Alone, the pane is laid out exactly as the window always did.
        return pane_column(pane, true, false, strings, tokens, owner)
            .flex_1()
            .min_w_0()
            .h_full()
            .into_any_element();
    }
    let rem = window.rem_size();
    let viewport = window.viewport_size();
    let width = (viewport.width - px_rems(PANEL_PX).to_pixels(rem)).max(px(200.));
    let height = (viewport.height - px(CHROME_PX)).max(px(200.));
    let shares = layout.shares();
    let rows = layout.rows();
    let mut row_elements: Vec<AnyElement> = Vec::new();
    for (row, positions) in rows.iter().enumerate() {
        let columns: Vec<AnyElement> = positions
            .iter()
            .filter_map(|position| by_position.get(*position).copied())
            .map(|pane| {
                pane_column(
                    pane,
                    pane.slot == front,
                    true,
                    strings,
                    tokens,
                    owner.clone(),
                )
                .size_full()
                .into_any_element()
            })
            .collect();
        let element = if columns.len() == 1 {
            columns
                .into_iter()
                .next()
                .unwrap_or_else(|| div().into_any_element())
        } else {
            let state = Dividers::state(&mut dividers.columns[row.min(1)], columns.len(), cx);
            let left = shares.left[row.min(1)];
            let sizes = [width * left, width * (1. - left)];
            let owner = owner.clone();
            h_resizable(("split-row", row))
                .with_state(&state)
                .children(
                    columns
                        .into_iter()
                        .zip(sizes)
                        .map(|(column, size)| resizable_panel().size(size).child(column)),
                )
                .on_resize(move |state, _, cx| {
                    if let Some(share) = first_share(state.read(cx).sizes()) {
                        let _ = owner.update(cx, |this, cx| this.set_share(Some(row), share, cx));
                    }
                })
                .into_any_element()
        };
        row_elements.push(element);
    }
    let body = if row_elements.len() == 1 {
        row_elements
            .into_iter()
            .next()
            .unwrap_or_else(|| div().into_any_element())
    } else {
        let state = Dividers::state(&mut dividers.rows, row_elements.len(), cx);
        let sizes = [height * shares.top, height * (1. - shares.top)];
        v_resizable("split-rows")
            .with_state(&state)
            .children(
                row_elements
                    .into_iter()
                    .zip(sizes)
                    .map(|(row, size)| resizable_panel().size(size).child(row)),
            )
            .on_resize(move |state, _, cx| {
                if let Some(share) = first_share(state.read(cx).sizes()) {
                    let _ = owner.update(cx, |this, cx| this.set_share(None, share, cx));
                }
            })
            .into_any_element()
    };
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .child(body)
        .into_any_element()
}

/// The first of two sizes as a share of both.
fn first_share(sizes: &[Pixels]) -> Option<f32> {
    let [first, second] = sizes else {
        return None;
    };
    let total = f32::from(*first) + f32::from(*second);
    (total > 0.).then(|| f32::from(*first) / total)
}

/// One pane: the feed, the request card, the queue and the field, with
/// the keys of the field's queue and switches.
fn pane_column(
    pane: &Pane,
    in_front: bool,
    split: bool,
    strings: &'static Strings,
    tokens: &NavakTokens,
    owner: WeakEntity<MainWindow>,
) -> gpui_kit::Div {
    let _ = strings;
    // Must match the feed's own root: the cached feed is laid out from it.
    let feed_style = StyleRefinement::default().flex_1().min_h_0().w_full();
    let slot = pane.slot;
    let column = crate::switches_view::field_keys(
        &pane.switches,
        crate::queue_view::field_keys(&pane.queue, v_flex()),
    )
    // A click in the feed takes focus out of the panel, which lets its
    // order follow the engine again.
    .child(pane.feed.clone().cached(feed_style))
    .child(pane.requests.clone())
    // The queue is drawn inside the field's card.
    .child(pane.composer.clone());
    if !split {
        return column;
    }
    let veil = tokens.surface.canvas.opacity(VEIL);
    column
        .relative()
        .min_w_0()
        .min_h_0()
        .border_t_2()
        .border_color(if in_front {
            tokens.border.focus
        } else {
            tokens.border.hairline
        })
        // Before anything in the pane handles the press: a button of a
        // pane behind acts for the pane it is in, which is in front by
        // then.
        .capture_any_mouse_down(move |_, window, cx| {
            let _ = owner.update(cx, |this, cx| this.pane_focused(slot, window, cx));
        })
        .when(!in_front, |column| {
            column.child(div().absolute().top_0().left_0().size_full().bg(veil))
        })
}

/// Where the saved layout stands: read after the first frame, next to the
/// bridge, and put back once the session list is in. Nothing is saved
/// before that, so a window that starts never writes over the layout it is
/// about to put back.
#[derive(Default)]
pub struct Restore {
    state: RestoreState,
    path: Option<PathBuf>,
}

#[derive(Default)]
enum RestoreState {
    /// The window has not looked yet.
    #[default]
    NotStarted,
    /// The file is being read.
    Reading,
    /// The file's bytes, or none: waiting for the session list.
    Arrived(Option<Vec<u8>>),
    /// Put back, or nothing to put back: changes are saved from now on.
    Done,
}

impl Restore {
    /// Starts reading; returns the file to read, or `None` when there is no
    /// data folder (then nothing is read or saved).
    pub fn begin(&mut self) -> Option<PathBuf> {
        if !matches!(self.state, RestoreState::NotStarted) {
            return None;
        }
        self.path = navak_core::paths::Paths::from_env()
            .ok()
            .map(|paths| super::layout::path_in(paths.data_dir()));
        match &self.path {
            Some(path) => {
                self.state = RestoreState::Reading;
                Some(path.clone())
            }
            None => {
                self.state = RestoreState::Done;
                None
            }
        }
    }

    /// The file was read.
    pub fn arrived(&mut self, bytes: Option<Vec<u8>>) {
        if matches!(self.state, RestoreState::Reading) {
            self.state = RestoreState::Arrived(bytes);
        }
    }

    /// Whether the bytes wait for the session list.
    pub fn waiting(&self) -> bool {
        matches!(self.state, RestoreState::Arrived(_))
    }

    /// Whether the layout was put back (or there was none).
    pub fn done(&self) -> bool {
        matches!(self.state, RestoreState::Done)
    }

    /// The saved layout without the sessions `exists` does not know; ends
    /// the waiting either way.
    pub fn take(
        &mut self,
        exists: impl Fn(&navak_core::model::SessionId) -> bool,
    ) -> Option<Layout> {
        let RestoreState::Arrived(bytes) = std::mem::replace(&mut self.state, RestoreState::Done)
        else {
            return None;
        };
        Layout::decode(&bytes?, exists)
    }

    /// A job writing `layout` to the file, once the saved one was put back.
    pub fn save(&self, layout: &Layout) -> Option<impl Future<Output = ()> + use<>> {
        if !self.done() {
            return None;
        }
        let path = self.path.clone()?;
        let bytes = layout.encode();
        Some(async move {
            if let Err(error) = crate::composer::store::write(&path, &bytes) {
                tracing::warn!(%error, "cannot save the split layout");
            }
        })
    }
}

/// Reads the layout file; `None` when there is none or it is too large to
/// be a layout. Blocks.
pub fn read_file(path: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    const MAX_BYTES: u64 = 64 << 10;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_BYTES).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panes_together_keep_what_one_feed_kept() {
        let limit = crate::media::MEMORY_LIMIT;
        assert_eq!(media_share(true, 1), limit);
        for panes in 2..=4 {
            let total = media_share(true, panes) + (panes - 1) * media_share(false, panes);
            assert!(total <= limit, "{panes} panes keep {total}");
            assert!(media_share(true, panes) >= media_share(false, panes));
        }
    }

    #[test]
    fn every_feed_behind_lets_its_history_go_wherever_it_is_scrolled() {
        use crate::feed_view::{BACKGROUND_ROWS, trim_in_background};
        // A feed behind, scrolled up or not, keeps no more than the bound:
        // four feeds of 10,000 rows hold one history and three pages.
        assert!(trim_in_background(true, BACKGROUND_ROWS + 1));
        assert!(trim_in_background(true, 50_000));
        assert!(
            !trim_in_background(false, 50_000),
            "the feed in front keeps all"
        );
        assert!(!trim_in_background(true, BACKGROUND_ROWS));
    }

    #[test]
    fn the_parked_place_is_found_again_page_by_page() {
        use crate::feed_view::{WayBack, way_back};
        assert_eq!(way_back(None, true, false), WayBack::LoadOlder);
        assert_eq!(way_back(None, true, true), WayBack::Wait);
        assert_eq!(way_back(Some(12), true, true), WayBack::Found);
        assert_eq!(way_back(Some(0), false, false), WayBack::Found);
        // The whole history is in and the place is not: said, not hidden.
        assert_eq!(way_back(None, false, false), WayBack::Lost);
    }

    #[test]
    fn a_divider_gives_the_first_share() {
        assert_eq!(first_share(&[px(300.), px(100.)]), Some(0.75));
        assert_eq!(first_share(&[px(0.), px(0.)]), None);
        assert_eq!(first_share(&[px(1.)]), None);
    }

    #[test]
    fn nothing_is_saved_before_the_saved_layout_is_back() {
        let mut restore = Restore::default();
        assert!(restore.save(&Layout::new()).is_none());
        restore.state = RestoreState::Reading;
        restore.path = Some(PathBuf::from("split.json"));
        assert!(restore.save(&Layout::new()).is_none());
        restore.arrived(None);
        assert!(restore.waiting());
        assert_eq!(restore.take(|_| true), None);
        assert!(restore.done());
        assert!(restore.save(&Layout::new()).is_some());
    }
}
