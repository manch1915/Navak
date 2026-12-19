//! The measured window: session sidebar, message feed and composer.

use std::{collections::HashSet, rc::Rc};

use gpui_kit::base::{VirtualListScrollHandle, v_virtual_list};
use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Textarea, TextareaState},
    message_scroller::{MessageScroller, MessageScrollerState},
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, Size, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, rems, size,
};

use crate::bench::Probe;
use crate::data::{self, Message, MessageKind, Session, SessionStatus};

/// Fixed geometry shared with the benchmark driver, which aims synthetic
/// scroll events at the centre of each pane.
pub const SIDEBAR_WIDTH: Pixels = px(280.);
pub const HEADER_HEIGHT: Pixels = px(40.);
pub const COMPOSER_HEIGHT: Pixels = px(120.);
const SESSION_ROW_HEIGHT: Pixels = px(28.);

/// Transcript data and per-row UI state, read by the feed's row renderer.
pub struct Feed {
    messages: Vec<Message>,
    expanded: HashSet<u64>,
    /// Retained state of the row that is currently streaming, if any.
    streaming: Option<(usize, Entity<TextViewState>)>,
}

impl Feed {
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// Append an empty assistant row whose text arrives through `state`.
    pub fn start_stream(&mut self, state: Entity<TextViewState>) -> usize {
        let ix = self.messages.len();
        self.messages.push(Message {
            id: ix as u64,
            kind: MessageKind::Assistant,
            body: SharedString::default(),
            detail: SharedString::default(),
        });
        self.streaming = Some((ix, state));
        ix
    }
}

pub struct Prototype {
    pub feed: Entity<Feed>,
    pub scroller: Entity<MessageScrollerState>,
    sessions: Rc<Vec<Session>>,
    session_sizes: Rc<Vec<Size<Pixels>>>,
    pub sessions_scroll: VirtualListScrollHandle,
    composer: Entity<TextareaState>,
    probe: Option<Rc<Probe>>,
}

impl Prototype {
    pub fn new(
        message_count: usize,
        session_count: usize,
        seed: u64,
        probe: Option<Rc<Probe>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let messages = data::messages(message_count, seed);
        let count = messages.len();
        let feed = cx.new(|_| Feed {
            messages,
            expanded: HashSet::new(),
            streaming: None,
        });
        let scroller = cx.new(|cx| MessageScrollerState::new(count, cx));
        let sessions = Rc::new(data::sessions(session_count, seed));
        let session_sizes = Rc::new(vec![size(px(0.), SESSION_ROW_HEIGHT); sessions.len()]);
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("Сообщение агенту… / Message the agent…")
        });
        Self {
            feed,
            scroller,
            sessions,
            session_sizes,
            sessions_scroll: VirtualListScrollHandle::new(),
            composer,
            probe,
        }
    }

    fn render_sessions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .w(SIDEBAR_WIDTH)
            .h_full()
            .flex_none()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .child(
                v_virtual_list(
                    cx.entity(),
                    "sessions",
                    self.session_sizes.clone(),
                    |this, range, _window, cx| {
                        range
                            .map(|ix| session_row(&this.sessions[ix], cx))
                            .collect::<Vec<_>>()
                    },
                )
                .track_scroll(&self.sessions_scroll)
                .size_full(),
            )
    }
}

fn status_glyph(status: SessionStatus, cx: &App) -> (&'static str, gpui_kit::Hsla) {
    let theme = cx.theme();
    match status {
        SessionStatus::Waiting => ("●", theme.primary),
        SessionStatus::Running => ("◐", theme.info),
        SessionStatus::Queued => ("◎", theme.warning),
        SessionStatus::Sleeping => ("○", theme.muted_foreground),
        SessionStatus::Failed => ("✕", theme.danger),
    }
}

fn session_row(session: &Session, cx: &App) -> impl IntoElement + use<> {
    let (glyph, color) = status_glyph(session.status, cx);
    h_flex()
        .id(ElementId::NamedInteger("session".into(), session.id))
        .h(SESSION_ROW_HEIGHT)
        .px_3()
        .gap_2()
        .text_sm()
        .child(div().w(px(14.)).text_color(color).child(glyph))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(session.title.clone()),
        )
}

fn feed_row(
    feed: &Entity<Feed>,
    scroller: &Entity<MessageScrollerState>,
    ix: usize,
    cx: &mut App,
) -> gpui_kit::AnyElement {
    let model = feed.read(cx);
    let Some(message) = model.messages.get(ix) else {
        return div().into_any_element();
    };
    let theme = cx.theme();
    let row = div().w_full().px_4().py_2();
    match message.kind {
        MessageKind::User => row
            .child(
                h_flex().w_full().justify_end().child(
                    div()
                        .max_w(rems(42.))
                        .px_3()
                        .py_2()
                        .rounded(theme.radius)
                        .bg(theme.secondary)
                        .child(message.body.clone()),
                ),
            )
            .into_any_element(),
        MessageKind::Assistant => {
            let text = match &model.streaming {
                Some((stream_ix, state)) if *stream_ix == ix => TextView::new(state),
                _ => TextView::markdown(
                    ElementId::NamedInteger("md".into(), message.id),
                    message.body.clone(),
                ),
            };
            row.child(text.selectable(true)).into_any_element()
        }
        MessageKind::Tool => {
            let id = message.id;
            let expanded = model.expanded.contains(&id);
            let feed = feed.clone();
            let scroller = scroller.clone();
            row.child(
                v_flex()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new(ElementId::NamedInteger("tool".into(), id))
                                    .ghost()
                                    .xsmall()
                                    .icon(if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .on_click(move |_, _, cx| {
                                        feed.update(cx, |feed, cx| {
                                            if !feed.expanded.remove(&id) {
                                                feed.expanded.insert(id);
                                            }
                                            cx.notify();
                                        });
                                        scroller.update(cx, |state, cx| {
                                            state.remeasure_items(ix..ix + 1, cx);
                                        });
                                    }),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(message.body.clone()),
                            ),
                    )
                    .when(expanded, |card| {
                        card.child(TextView::markdown(
                            ElementId::NamedInteger("tool-detail".into(), id),
                            message.detail.clone(),
                        ))
                    }),
            )
            .into_any_element()
        }
    }
}

impl Render for Prototype {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(probe) = &self.probe {
            probe.frame_begin(cx);
        }
        let feed = self.feed.clone();
        let scroller = self.scroller.clone();
        let theme = cx.theme();
        let (background, foreground, border) = (theme.background, theme.foreground, theme.border);

        h_flex()
            .size_full()
            .items_start()
            .bg(background)
            .text_color(foreground)
            .child(self.render_sessions(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        h_flex()
                            .h(HEADER_HEIGHT)
                            .flex_none()
                            .px_4()
                            .border_b_1()
                            .border_color(border)
                            .child("Прототип ленты · claude · auto"),
                    )
                    .child(
                        div().flex_1().min_h_0().child(
                            MessageScroller::new(
                                "feed",
                                self.scroller.clone(),
                                move |ix, _window, cx| feed_row(&feed, &scroller, ix, cx),
                            )
                            .size_full(),
                        ),
                    )
                    .child(
                        div()
                            .h(COMPOSER_HEIGHT)
                            .flex_none()
                            .p_2()
                            .border_t_1()
                            .border_color(border)
                            .child(Textarea::new(&self.composer).h(px(100.))),
                    ),
            )
    }
}
