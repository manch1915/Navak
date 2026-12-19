use super::*;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::{App, RenderOnce, TestSupportExt as _};
use navak_core::desktop::permissions::AccessLevel;
use navak_ipc::{DesktopCard, DesktopDecision};

fn levels(maximum: AccessLevel) -> impl Iterator<Item = Option<AccessLevel>> {
    [
        Some(AccessLevel::Full),
        Some(AccessLevel::Click),
        Some(AccessLevel::View),
        None,
    ]
    .into_iter()
    .filter(move |level| level.is_none_or(|l| l <= maximum))
}

#[derive(IntoElement)]
struct ExecutablePath {
    id: SharedString,
    path: SharedString,
    label: &'static str,
}

impl RenderOnce for ExecutablePath {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id, cx, |window, cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 4)
                .default_value(self.path)
        });
        Textarea::new(&state)
            .small()
            .readonly(true)
            .aria_label(self.label)
    }
}

fn card_line(id: &'static str, text: String) -> impl IntoElement {
    let text = SharedString::from(text);
    div()
        .id(id)
        .role(gpui_kit::Role::Label)
        .aria_label(text.clone())
        .aria_value(text.clone())
        .child(text)
        .test_support()
}

impl MainWindow {
    fn desktop_decide(
        &mut self,
        card: &DesktopCard,
        level: Option<AccessLevel>,
        cx: &mut Context<Self>,
    ) {
        if self.desktop_deciding
            || self.desktop_card.as_ref() != Some(card)
            || !levels(card.maximum).any(|l| l == level)
        {
            return;
        }
        let decision = DesktopDecision {
            id: card.id.clone(),
            revision: card.revision,
            session_id: card.session_id.clone(),
            level,
        };
        self.desktop_problem = !self.send_command(Command::Panel(crate::engine::PanelRequest {
            request: crate::engine::RequestId(u64::MAX),
            op: crate::engine::PanelOp::DesktopDecide(decision),
        }));
        if !self.desktop_problem {
            self.desktop_deciding = true;
            self.desktop_card = None;
        }
        cx.notify();
    }

    pub(super) fn desktop_access_view(&self, cx: &mut Context<Self>) -> Option<gpui_kit::Div> {
        let words = &self.strings.desktop_card;
        let t = *cx.tokens();
        let root = v_flex()
            .px_3()
            .py_1()
            .bg(t.surface.canvas)
            .text_color(t.text.primary);
        if self.desktop_problem && self.desktop_card.is_none() {
            return Some(root.child(words.expired));
        }
        let card = self.desktop_card.as_ref()?;
        let category = words.category(card.category)?;
        let session = card.session_id.as_str();
        let requested = words.level(card.requested);
        let cap = words.level(card.category.ceiling()?);
        let heading = format!("{} {session} {} {requested}", words.session, words.requests);
        let details = format!("{category} · {}: {cap} · {}", words.limit, words.publisher);
        let executable = card.path.rsplit(['/', '\\']).next().unwrap_or(&card.path);
        let path = ExecutablePath {
            id: format!("desktop-permission-path-{}-{}", card.id, card.revision).into(),
            path: card.path.clone().into(),
            label: words.path,
        };
        let mut buttons = h_flex().gap_2();
        for (index, level) in levels(card.maximum).enumerate() {
            let card = card.clone();
            let label = level
                .map(|l| format!("{} {}", words.allow, words.level(l)))
                .unwrap_or_else(|| words.deny.into());
            buttons = buttons.child(
                Button::new(SharedString::from(format!(
                    "desktop-permission-{}-{}-{index}",
                    card.id, card.revision
                )))
                .small()
                .ghost()
                .border_2()
                .border_color(gpui_kit::transparent_black())
                .focus_visible(move |style| style.border_color(t.border.focus))
                .tab_stop(true)
                .disabled(self.desktop_deciding)
                .label(label.clone())
                .accessibility_label(label)
                .on_click(cx.listener(move |this, _, _, cx| this.desktop_decide(&card, level, cx))),
            );
        }
        Some(
            root.child(card_line("desktop-access-heading", heading))
                .child(card_line(
                    "desktop-access-process",
                    format!("{executable} · PID {}", card.process_id),
                ))
                .child(path)
                .child(card_line("desktop-access-limits", details))
                .children(self.desktop_problem.then_some(words.retry))
                .child(buttons),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::desktop::permissions::Category;

    #[gpui_kit::test]
    fn an_open_card_sends_the_rendered_revision_through_its_button(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        for (choice, level) in [
            (theme::ThemeChoice::Light, Some(AccessLevel::Full)),
            (theme::ThemeChoice::Dark, Some(AccessLevel::View)),
            (theme::ThemeChoice::Light, None),
        ] {
            let card = DesktopCard {
                id: "fixture-card".into(),
                revision: 7,
                session_id: SessionId("fixture-session".into()),
                path: r"C:\Fixture\card-target.exe".into(),
                process_id: 12,
                category: Category::Other,
                requested: AccessLevel::Full,
                maximum: AccessLevel::Full,
            };
            let decision = choose(cx, choice, &card, level);
            assert_eq!(
                decision,
                DesktopDecision {
                    id: card.id,
                    revision: 7,
                    session_id: card.session_id,
                    level,
                }
            );
        }
    }

    #[gpui_kit::test]
    fn a_long_executable_path_keeps_terminal_denial_visible(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let card = DesktopCard {
            id: "long-path-card".into(),
            revision: 8,
            session_id: SessionId("fixture-session".into()),
            path: format!(r"C:\Fixture\{}terminal.exe", "directory\\".repeat(340)),
            process_id: 12,
            category: Category::TerminalOrIde,
            requested: AccessLevel::Full,
            maximum: AccessLevel::Click,
        };
        let decision = choose(cx, theme::ThemeChoice::Dark, &card, None);
        assert_eq!(decision.level, None);
    }

    fn choose(
        cx: &mut gpui_kit::TestAppContext,
        choice: theme::ThemeChoice,
        card: &DesktopCard,
        level: Option<AccessLevel>,
    ) -> DesktopDecision {
        use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
        use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};
        let label = level
            .map(|l| format!("Allow {}", l.as_str()))
            .unwrap_or_else(|| "Deny".into());
        let index = levels(card.maximum).position(|l| l == level).unwrap();
        let (bridge, mut commands) = Bridge::command_sink();
        let (window, _) = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Default::default(),
                    size: size(px(900.), px(600.)),
                })),
                ..WindowOptions::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                theme::install(
                    theme::embedded_themes().unwrap(),
                    choice,
                    theme::Density::default(),
                    window.appearance(),
                    cx,
                );
                let colors = cx.tokens();
                let ratio = theme::color::contrast(colors.text.primary, colors.surface.canvas);
                assert!(ratio >= 4.5, "card text contrast {ratio}");
                println!("desktop card {choice:?} text contrast {ratio:.2}");
                cx.new(|cx| {
                    let mut view = MainWindow::new(
                        crate::i18n::Language::English.strings(),
                        None,
                        false,
                        false,
                        window,
                        cx,
                    );
                    view.bridge = Some(bridge);
                    view.apply(
                        Update::Panel {
                            request: crate::engine::RequestId(u64::MAX - 1),
                            outcome: Ok(crate::engine::PanelReply::DesktopCard(Some(card.clone()))),
                        },
                        window,
                        cx,
                    );
                    view
                })
            })
            .unwrap()
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let executable = card.path.rsplit(['/', '\\']).next().unwrap();
            let process_label = format!("{executable} · PID {}", card.process_id);
            let process = window.find_by_label(&process_label);
            assert_eq!(process.value(), Some(process_label.as_str()));
            assert_eq!(process.role(), Some(gpui_kit::Role::Label));
            let button = window.find_by_label(&label);
            let bounds = button.bounds();
            let viewport = window.viewport_size();
            assert!(button.visible());
            assert!(bounds.left() >= px(0.) && bounds.right() <= viewport.width);
            assert!(bounds.top() >= px(0.) && bounds.bottom() <= viewport.height);
            if choice == theme::ThemeChoice::Dark {
                for _ in 0..64 {
                    window.focus_next(cx);
                    window.render_frame(cx);
                    if window.find_by_label(&label).focused() == Some(true) {
                        window.press("enter", cx);
                        return;
                    }
                }
                panic!("view permission button not reachable from the tab order");
            }
            window.click(
                SharedString::from(format!(
                    "desktop-permission-{}-{}-{index}",
                    card.id, card.revision
                )),
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();
        let Command::Panel(sent) = commands.try_recv().unwrap() else {
            panic!("missing owner decision")
        };

        let crate::engine::PanelOp::DesktopDecide(d) = sent.op else {
            panic!("unexpected operation")
        };
        d
    }

    // Run by the engine fixture after copying this binary into its isolated installation.
    #[gpui_kit::test]
    fn registered_card_window_fixture(cx: &mut gpui_kit::TestAppContext) {
        let Some(pipe) = std::env::var_os("NAVAK_CARD_OWNER_PIPE") else {
            return;
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut config = navak_ipc::ClientConfig::new("owner fixture", "0");
        config.pipe_name = pipe.into_string().unwrap();
        let client = std::sync::Arc::new(
            runtime
                .block_on(navak_ipc::Client::connect_with(config))
                .unwrap(),
        );
        let card = runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                loop {
                    if let Some(card) = client.desktop_card().await.unwrap() {
                        break card;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                }
            })
            .await
            .unwrap()
        });
        assert_eq!(
            card.process_id.to_string(),
            std::env::var("NAVAK_CARD_PID").unwrap()
        );
        cx.update(gpui_kit::init);
        let decision = choose(
            cx,
            theme::ThemeChoice::Light,
            &card,
            Some(AccessLevel::View),
        );
        let sent = crate::engine::PanelOp::DesktopDecide(decision.clone());
        assert_eq!(
            runtime
                .block_on(crate::engine::perform_panel_fixture(client.clone(), sent))
                .unwrap(),
            crate::engine::PanelReply::Done
        );
        assert!(runtime.block_on(client.desktop_decide(decision)).is_err());
    }
    #[test]
    fn a_terminal_card_offers_click_view_and_denial() {
        assert_eq!(
            levels(AccessLevel::Click).collect::<Vec<_>>(),
            [Some(AccessLevel::Click), Some(AccessLevel::View), None]
        );
    }
}
