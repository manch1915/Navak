//! A check of keyboard selection (`navak-app --select=last,first,next-waiting`).
//!
//! Once the first full list is in, each step runs the same handler its key
//! runs (`End`, `Home`, `Ctrl+Alt+A`, …), waits until the list has laid out
//! the new position, and prints one line:
//!
//! `SELECT step=last selected=5004 visible=4990..5005 rows=5005 inside=true`
//!
//! `inside` says whether the selected row is wholly within the visible rows.
//! No input is synthesised and the window takes no focus. The window stays
//! open afterwards, so it can be photographed; the caller closes it.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, Entity, Window};

use crate::sidebar::{
    NextWaitingSession, SelectFirstSession, SelectLastSession, SelectNextSession,
    SelectPreviousSession, Sidebar,
};

/// Frames after a step before its result is read: one for the handler's
/// notify, one more for a layout that settles the scroll position.
const SETTLE_FRAMES: u32 = 3;

/// One keyboard command of the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectStep {
    /// `Home`.
    First,
    /// `End`.
    Last,
    /// `Down`.
    Next,
    /// `Up`.
    Previous,
    /// `Ctrl+Alt+A`.
    NextWaiting,
}

impl SelectStep {
    /// Parses `first`, `last`, `next`, `previous` or `next-waiting`.
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "first" => Self::First,
            "last" => Self::Last,
            "next" => Self::Next,
            "previous" => Self::Previous,
            "next-waiting" => Self::NextWaiting,
            _ => return None,
        })
    }

    /// Parses a comma-separated chain of steps.
    pub fn parse_chain(text: &str) -> Option<Vec<Self>> {
        text.split(',').map(Self::parse).collect()
    }

    fn name(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Last => "last",
            Self::Next => "next",
            Self::Previous => "previous",
            Self::NextWaiting => "next-waiting",
        }
    }

    fn run(self, sidebar: &mut Sidebar, window: &mut Window, cx: &mut gpui_kit::Context<Sidebar>) {
        match self {
            Self::First => sidebar.select_first(&SelectFirstSession, window, cx),
            Self::Last => sidebar.select_last(&SelectLastSession, window, cx),
            Self::Next => sidebar.select_next(&SelectNextSession, window, cx),
            Self::Previous => sidebar.select_previous(&SelectPreviousSession, window, cx),
            Self::NextWaiting => sidebar.next_waiting(&NextWaitingSession, window, cx),
        }
    }
}

struct State {
    steps: Vec<SelectStep>,
    next: usize,
    started: bool,
}

/// The check; cheap to clone, shared with its frame callbacks.
#[derive(Clone)]
pub struct SelectProbe(Rc<RefCell<State>>);

impl SelectProbe {
    /// A check that runs `steps` in order.
    pub fn new(steps: Vec<SelectStep>) -> Self {
        Self(Rc::new(RefCell::new(State {
            steps,
            next: 0,
            started: false,
        })))
    }

    /// Starts the steps once; later calls do nothing.
    pub fn start(&self, sidebar: Entity<Sidebar>, window: &Window) {
        if std::mem::replace(&mut self.0.borrow_mut().started, true) {
            return;
        }
        self.after_frames(SETTLE_FRAMES, sidebar, window, Self::run_step);
    }

    fn after_frames(
        &self,
        frames: u32,
        sidebar: Entity<Sidebar>,
        window: &Window,
        then: fn(&Self, Entity<Sidebar>, &mut Window, &mut App),
    ) {
        let this = self.clone();
        window.on_next_frame(move |window, cx| {
            // Keep frames coming while waiting: nothing else may redraw.
            sidebar.update(cx, |_, cx| cx.notify());
            if frames == 0 {
                then(&this, sidebar, window, cx);
            } else {
                this.after_frames(frames - 1, sidebar, window, then);
            }
        });
    }

    fn run_step(&self, sidebar: Entity<Sidebar>, window: &mut Window, cx: &mut App) {
        let step = {
            let state = self.0.borrow();
            state.steps.get(state.next).copied()
        };
        let Some(step) = step else {
            println!("SELECT done");
            return;
        };
        sidebar.update(cx, |sidebar, cx| step.run(sidebar, window, cx));
        self.after_frames(SETTLE_FRAMES, sidebar, window, Self::report_step);
    }

    fn report_step(&self, sidebar: Entity<Sidebar>, window: &mut Window, cx: &mut App) {
        let step = {
            let mut state = self.0.borrow_mut();
            let step = state.steps.get(state.next).copied();
            state.next += 1;
            step
        };
        if let Some(step) = step {
            let panel = sidebar.read(cx);
            let visible = panel.visible_rows();
            let selected = panel.selected_row();
            let inside = selected.is_some_and(|row| visible.contains(&row));
            println!(
                "SELECT step={} selected={} visible={}..{} rows={} inside={inside}",
                step.name(),
                selected.map_or_else(|| "none".to_owned(), |row| row.to_string()),
                visible.start,
                visible.end,
                panel.row_count(),
            );
        }
        self.run_step(sidebar, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chains_parse_and_unknown_steps_are_refused() {
        assert_eq!(
            SelectStep::parse_chain("last,first,next-waiting"),
            Some(vec![
                SelectStep::Last,
                SelectStep::First,
                SelectStep::NextWaiting
            ])
        );
        assert_eq!(SelectStep::parse_chain("last,bottom"), None);
    }
}
