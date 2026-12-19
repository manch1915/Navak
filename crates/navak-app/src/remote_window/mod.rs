//! Dedicated viewer of one paired engine. It has no local engine bridge.
mod client;
mod lifetime;
use lifetime::Lifetime;
#[cfg(test)]
mod scene;
mod words;
pub(super) use client::Server;
use client::{Connection, Job, PAGE_SIZE, Problem, Screen, Update};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Sizable as _, TitleBar, h_flex, v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
    Task, Window, div,
};
use navak_app::i18n::Language;
use navak_app::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _};
use navak_win::credential::Secret;

pub(super) struct RemoteWindow {
    server: Server,
    words: words::Words,
    code: Entity<InputState>,
    screen: Option<Result<Screen, Problem>>,
    active: bool,
    open: Arc<Lifetime>,
    timer: Option<Task<()>>,
    rows: Vec<FocusHandle>,
    refresh: FocusHandle,
    next_focus: Option<FocusHandle>,
    scroll: ScrollHandle,
}

impl RemoteWindow {
    pub(super) fn new(
        server: Server,
        language: Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let words = words::Words::for_language(language);
        let code = cx.new(|cx| InputState::new(window, cx).masked(true));
        cx.subscribe_in(&code, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.pair(window, cx);
            }
        })
        .detach();
        let open = Lifetime::new();
        cx.set_quit_mode(gpui_kit::QuitMode::Explicit);
        let exiting = open.clone();
        let server_window = window.window_handle().window_id();
        cx.on_window_closed(move |cx, closed| {
            if closed == server_window {
                exiting.clone().quit_after_save(cx);
            }
        })
        .detach();
        let close = open.clone();
        window.on_window_should_close(cx, move |_, _| {
            close.close();
            true
        });
        let scroll = ScrollHandle::new();
        let rows = (0..PAGE_SIZE as usize)
            .map(|index| {
                let handle = cx.focus_handle().tab_stop(true);
                let scroll = scroll.clone();
                cx.on_focus(&handle, window, move |_, _, cx| {
                    scroll.scroll_to_item(index);
                    cx.notify();
                })
                .detach();
                handle
            })
            .collect();
        let viewer = Self {
            scroll,
            rows,
            refresh: cx.focus_handle().tab_stop(true),
            next_focus: None,
            open,
            server,
            words,
            code,
            screen: None,
            active: false,
            timer: None,
        };
        let view = cx.entity().downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = view.update(cx, |this, cx| this.start(Job::Read(0), cx));
        });
        viewer
    }

    fn pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active || !matches!(self.screen, Some(Err(_))) {
            return;
        }
        let code = Secret::from(self.code.read(cx).value().trim().to_owned());
        self.code.update(cx, |f, cx| f.set_value("", window, cx));
        self.start(Job::Claim(code), cx);
    }

    fn start(&mut self, job: Job, cx: &mut Context<Self>) {
        if self.active || !self.open.open() {
            return;
        }
        self.timer = None;
        if matches!(self.screen, Some(Err(_))) {
            self.screen = None;
        }
        self.active = true;
        let server = self.server.clone();
        let open = self.open.clone();
        let work = cx.background_spawn(async move {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| Problem::Offline)?;
            let result = rt.block_on(async { Connection::open(server)?.run(job, &open).await });
            rt.shutdown_background();
            result
        });
        cx.spawn(async move |view, cx| {
            let result = work.await;
            let _ = view.update(cx, |this, cx| match result {
                Ok(Update::Save(approved)) => {
                    this.active = false;
                    this.start(Job::Save(approved), cx);
                }
                Ok(Update::Show(screen)) => this.completed(Ok(screen), cx),
                Err(error) => this.completed(Err(error), cx),
            });
        })
        .detach();
        cx.notify();
    }

    fn completed(&mut self, result: Result<Screen, Problem>, cx: &mut Context<Self>) {
        self.active = false;
        // The previous editor or status can disappear. Anchor keyboard dispatch
        // in a control of the newly painted page even on an inactive window.
        self.next_focus = match &result {
            Ok(Screen::Sessions(page)) if !matches!(self.screen, Some(Ok(Screen::Sessions(_)))) => {
                Some(if page.items.is_empty() {
                    self.refresh.clone()
                } else {
                    self.rows[0].clone()
                })
            }
            Err(problem) if offers_pairing(*problem) => {
                Some(gpui_kit::Focusable::focus_handle(self.code.read(cx), cx))
            }
            Err(_) => Some(self.refresh.clone()),
            _ => None,
        };
        let next = match &result {
            Ok(Screen::Sessions(page)) => Some((Duration::from_secs(15), Job::Read(page.offset))),
            Ok(Screen::Compare(p)) => Some((Duration::from_secs(2), Job::Check(p.clone()))),
            Err(_) => None,
        };
        self.screen = Some(result);
        if let Some((delay, job)) = next {
            let delay = cx.background_executor().timer(delay);
            self.timer = Some(cx.spawn(async move |view, cx| {
                delay.await;
                let _ = view.update(cx, |this, cx| this.start(job, cx));
            }));
        }
        cx.notify();
    }
}

fn focus_ring(color: gpui_kit::Hsla) -> Vec<gpui_kit::BoxShadow> {
    vec![
        gpui_kit::BoxShadow::new(gpui_kit::px(0.), gpui_kit::px(0.), color)
            .spread_radius(gpui_kit::px(2.))
            .inset(),
    ]
}

fn page_control(
    id: &'static str,
    name: &'static str,
    icon: IconName,
    tokens: &NavakTokens,
    disabled: bool,
) -> Button {
    let focus = tokens.border.focus;
    let ink = if disabled {
        tokens.text.disabled
    } else {
        tokens.text.primary
    };
    Button::new(id)
        .small()
        .ghost()
        .icon(Icon::new(icon).text_color(ink))
        .bg(tokens.surface.fill)
        .focus(move |style| style.shadow(focus_ring(focus)))
        .accessibility_label(name)
        .tooltip(name)
        .tab_stop(true)
        .disabled(disabled)
}

fn offers_pairing(problem: Problem) -> bool {
    matches!(
        problem,
        Problem::PairFirst
            | Problem::Revoked
            | Problem::Code
            | Problem::Expired
            | Problem::Refused
            | Problem::Rights
            | Problem::Store
    )
}

impl Drop for RemoteWindow {
    fn drop(&mut self) {
        self.open.close();
    }
}

impl Render for RemoteWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(focus) = self.next_focus.take() {
            window.on_next_frame(move |window, cx| focus.focus(window, cx));
        }
        #[cfg(test)]
        scene::frame(self, window, cx);
        let t = *cx.tokens();
        let s = &self.words;
        let connection_state = match self.screen.as_ref() {
            None => s.loading,
            Some(Err(p)) => s.error(*p),
            Some(Ok(Screen::Compare(_))) => s.compare,
            Some(Ok(Screen::Sessions(_))) => s.connected,
        };
        let mut body = v_flex().p_6().gap_3().flex_1().min_h_0().child(
            div()
                .id("remote-heading")
                .role(Role::Heading)
                .aria_label(s.sessions)
                .text_lg()
                .child(s.sessions),
        );
        match self.screen.as_ref() {
            None => {
                body = body.child(
                    div()
                        .id("remote-loading")
                        .role(Role::Status)
                        .aria_label(s.loading)
                        .child(s.loading),
                );
            }
            Some(Err(p)) => {
                let reason = s.error(*p);
                body = body.child(
                    div()
                        .id("remote-error")
                        .role(Role::Alert)
                        .aria_label(reason)
                        .child(reason),
                );
                if offers_pairing(*p) {
                    body = body.child(
                        v_flex()
                            .w_80()
                            .gap_2()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .id("remote-code-label")
                                            .role(Role::Label)
                                            .aria_label(s.code)
                                            .aria_value(s.code)
                                            .text_color(t.text.primary)
                                            .child(s.code),
                                    )
                                    .child(Input::new(&self.code).aria_label(s.code)),
                            )
                            .child(Button::new("pair").primary().label(s.pair).on_click(
                                cx.listener(|this, _, window, cx| this.pair(window, cx)),
                            )),
                    );
                }
                if *p != Problem::PairFirst {
                    body = body.child(
                        h_flex().child(
                            page_control("retry", s.refresh, IconName::RefreshCw, &t, self.active)
                                .track_focus(&self.refresh)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.start(Job::Read(0), cx)),
                                ),
                        ),
                    );
                }
            }
            Some(Ok(Screen::Compare(p))) => {
                body = body.child(s.compare).child(
                    div()
                        .id("remote-comparison")
                        .role(Role::Status)
                        .aria_label(format!("{} {}", s.comparison_code, p.digits))
                        .aria_description(s.compare)
                        .text_xl()
                        .child(p.digits.clone()),
                );
            }
            Some(Ok(Screen::Sessions(page))) => {
                let offset = page.offset;
                let mut list = v_flex()
                    .id("remote-sessions")
                    .role(Role::List)
                    .aria_label(s.sessions)
                    .track_scroll(&self.scroll)
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll();
                if page.items.is_empty() {
                    list = list.child(
                        div()
                            .id("remote-empty")
                            .role(Role::Status)
                            .aria_label(s.empty)
                            .child(s.empty),
                    );
                }
                let count = page.items.len();
                list = list.on_key_down(cx.listener(
                    move |this, event: &gpui_kit::KeyDownEvent, window, cx| {
                        let Some(i) = this
                            .rows
                            .iter()
                            .take(count)
                            .position(|row| row.is_focused(window))
                        else {
                            return;
                        };
                        let dest = match event.keystroke.key.as_str() {
                            "home" => 0,
                            "end" => count - 1,
                            "up" => i.saturating_sub(1),
                            "down" => (i + 1).min(count - 1),
                            _ => return,
                        };
                        this.scroll.scroll_to_item(dest);
                        this.rows[dest].focus(window, cx);
                        cx.notify();
                        cx.stop_propagation();
                    },
                ));
                for (index, (title, state)) in page.items.iter().enumerate() {
                    let title = if title.is_empty() {
                        s.untitled.to_owned()
                    } else {
                        title.clone()
                    };
                    list = list.child(
                        h_flex()
                            .id(("remote-row", index))
                            .role(Role::ListItem)
                            .aria_label(format!("{} · {}", title, s.state(*state)))
                            .track_focus(&self.rows[index])
                            .tab_stop(true)
                            .focus(|style| {
                                style
                                    .bg(t.surface.selected)
                                    .shadow(focus_ring(t.border.focus))
                            })
                            .w_full()
                            .justify_between()
                            .gap_4()
                            .p_2()
                            .border_b_1()
                            .border_color(t.border.hairline)
                            .child(div().flex_1().truncate().child(title))
                            .child(div().text_color(t.text.secondary).child(s.state(*state))),
                    );
                }
                let mut bar = h_flex().gap_1().child(
                    page_control("refresh", s.refresh, IconName::RefreshCw, &t, self.active)
                        .track_focus(&self.refresh)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.start(Job::Read(offset), cx)),
                        ),
                );
                if offset > 0 {
                    bar = bar.child(
                        page_control("previous", s.prev, IconName::ChevronLeft, &t, self.active)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.rows[0].focus(window, cx);
                                this.start(Job::Read(offset.saturating_sub(PAGE_SIZE)), cx)
                            })),
                    );
                }
                if let Some(next) = page.next {
                    bar = bar.child(
                        page_control("next", s.next, IconName::ChevronRight, &t, self.active)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.rows[0].focus(window, cx);
                                this.start(Job::Read(next), cx)
                            })),
                    );
                }
                body = body.child(list).child(bar);
            }
        }
        v_flex()
            .tab_group()
            .size_full()
            .bg(t.surface.app)
            .text_color(t.text.primary)
            .text_role(t.font.body)
            .child(
                TitleBar::new().child(
                    h_flex()
                        .id("remote-server")
                        .role(Role::Status)
                        .aria_label(format!(
                            "{} · {} · {}",
                            s.server,
                            self.server.address(),
                            connection_state
                        ))
                        .gap_3()
                        .child(s.server)
                        .child(
                            div()
                                .text_color(t.text.secondary)
                                .child(self.server.address().to_owned()),
                        ),
                ),
            )
            .child(body)
    }
}
