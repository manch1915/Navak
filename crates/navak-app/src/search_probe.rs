//! A check of session search (`navak-app --search=<query>`).
//!
//! Once the first full list is in, the query is typed one character per
//! frame through the same path as the field's own edits, timing each
//! keystroke's handler on the window's thread; then it waits for the newest
//! search to answer and prints:
//!
//! ```text
//! SEARCH typed=8 handler_max_ms=0.21 handler_median_ms=0.05
//! SEARCH runs=8 applied=1 off_thread=8 compute_median_ms=1.10 compute_max_ms=2.31
//! SEARCH query="сборка" found=625 compute_ms=1.02 cursor=0 visible=0..14
//! SEARCH top 1: …
//! SEARCH done
//! ```
//!
//! `off_thread` counts the searches that ran on another thread than the
//! window's. No input is synthesised and the window takes no focus; it
//! stays open afterwards for a picture.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{App, Entity, Window};

use crate::sidebar::Sidebar;

/// How many result titles are printed.
const TOP: usize = 5;
/// Frames to let the results lay out before reading the visible rows.
const SETTLE_FRAMES: u32 = 3;
/// Frames to wait for the last search before giving up.
const WAIT_FRAMES: u32 = 600;

struct State {
    query: Vec<char>,
    typed: usize,
    handler: Vec<Duration>,
    started: bool,
    waited: u32,
}

/// The check; cheap to clone, shared with its frame callbacks.
#[derive(Clone)]
pub struct SearchProbe(Rc<RefCell<State>>);

impl SearchProbe {
    /// A check that types `query`.
    pub fn new(query: &str) -> Self {
        Self(Rc::new(RefCell::new(State {
            query: query.chars().collect(),
            typed: 0,
            handler: Vec::new(),
            started: false,
            waited: 0,
        })))
    }

    /// Starts typing once; later calls do nothing.
    pub fn start(&self, sidebar: Entity<Sidebar>, window: &Window) {
        if std::mem::replace(&mut self.0.borrow_mut().started, true) {
            return;
        }
        self.next_frame(sidebar, window, Self::type_one);
    }

    fn next_frame(
        &self,
        sidebar: Entity<Sidebar>,
        window: &Window,
        then: fn(&Self, Entity<Sidebar>, &mut Window, &mut App),
    ) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| {
            // Keep frames coming: nothing else may redraw.
            sidebar.update(cx, |_, cx| cx.notify());
            then(&this, sidebar, window, cx);
        });
    }

    fn type_one(&self, sidebar: Entity<Sidebar>, window: &mut Window, cx: &mut App) {
        let prefix = {
            let mut state = self.0.borrow_mut();
            if state.typed >= state.query.len() {
                None
            } else {
                state.typed += 1;
                Some(state.query[..state.typed].iter().collect::<String>())
            }
        };
        let Some(prefix) = prefix else {
            self.next_frame(sidebar, window, Self::wait);
            return;
        };
        let start = Instant::now();
        sidebar.update(cx, |sidebar, cx| sidebar.set_query(&prefix, window, cx));
        self.0.borrow_mut().handler.push(start.elapsed());
        self.next_frame(sidebar, window, Self::type_one);
    }

    fn wait(&self, sidebar: Entity<Sidebar>, window: &mut Window, cx: &mut App) {
        let settled = sidebar.read(cx).search_settled();
        let waited = {
            let mut state = self.0.borrow_mut();
            state.waited += 1;
            state.waited
        };
        if settled && waited > SETTLE_FRAMES {
            self.report(&sidebar, cx);
        } else if waited > WAIT_FRAMES {
            println!("SEARCH timeout: the last search did not answer");
            println!("SEARCH done");
        } else {
            self.next_frame(sidebar, window, Self::wait);
        }
    }

    fn report(&self, sidebar: &Entity<Sidebar>, cx: &mut App) {
        let state = self.0.borrow();
        let panel = sidebar.read(cx);
        let ms = |d: &Duration| d.as_secs_f64() * 1e3;
        let mut handler: Vec<f64> = state.handler.iter().map(ms).collect();
        handler.sort_by(f64::total_cmp);
        let runs = panel.search_runs();
        let mut compute: Vec<f64> = runs.iter().map(|run| ms(&run.took)).collect();
        compute.sort_by(f64::total_cmp);
        let median = |v: &[f64]| v.get(v.len() / 2).copied().unwrap_or(0.);
        let max = |v: &[f64]| v.last().copied().unwrap_or(0.);
        println!(
            "SEARCH typed={} handler_max_ms={:.2} handler_median_ms={:.2}",
            state.typed,
            max(&handler),
            median(&handler)
        );
        println!(
            "SEARCH runs={} applied={} off_thread={} compute_median_ms={:.2} compute_max_ms={:.2}",
            runs.len(),
            runs.iter().filter(|run| run.applied).count(),
            runs.iter().filter(|run| run.off_thread).count(),
            median(&compute),
            max(&compute)
        );
        let last = runs
            .iter()
            .rev()
            .find(|run| run.applied)
            .map_or(0., |run| ms(&run.took));
        let visible = panel.visible_rows();
        let query: String = state.query.iter().collect();
        println!(
            "SEARCH query={query:?} found={} compute_ms={last:.2} cursor={} visible={}..{}",
            panel
                .search_found()
                .map_or_else(|| "none".to_owned(), |n| n.to_string()),
            panel
                .search_cursor_row()
                .map_or_else(|| "none".to_owned(), |row| row.to_string()),
            visible.start,
            visible.end,
        );
        for (index, title) in panel.search_titles(TOP).iter().enumerate() {
            println!("SEARCH top {}: {title}", index + 1);
        }
        println!("SEARCH done");
    }
}
