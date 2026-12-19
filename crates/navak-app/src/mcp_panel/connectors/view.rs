use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use navak_ipc::ConnectorPhase as Phase;

use super::Operation;
use crate::panel_frame as look;
use crate::side_panel::view::{PanelCommand, SidePanelView};
use crate::theme::{NavakTokens, TextRoleStyle as _, px_rems};
use gpui_kit::{
    AppContext as _,
    component::input::{Input, InputState},
};
use navak_ipc::{Connector, SecretValue, SlackApplication};

#[derive(Debug)]
pub(crate) struct Words {
    title: &'static str,
    back: &'static str,
    sign_in: &'static str,
    resume: &'static str,
    saved: &'static str,
    login_required: &'static str,
    reopen: &'static str,
    cancel: &'static str,
    refresh: &'static str,
    loading: &'static str,
    read_access: &'static str,
    waiting: &'static str,
    finishing: &'static str,
    connected: &'static str,
    denied: &'static str,
    cancelled: &'static str,
    expired: &'static str,
    failed: &'static str,
    status_failed: &'static str,
    slack_sign_in: &'static str,
    client_id: &'static str,
    client_secret: &'static str,
    configure: &'static str,
    save: &'static str,
    slack_access: &'static str,
    slack_connected: &'static str,
    slack_setup: &'static str,
}

pub(crate) const EN: Words = Words {
    title: "Connections",
    back: "Back to MCP servers",
    sign_in: "Sign in to Linear",
    resume: "Resume connection",
    saved: "Account saved on this computer",
    login_required: "Sign in again to reconnect",
    reopen: "Open sign-in page",
    cancel: "Cancel sign-in",
    refresh: "Refresh connection status",
    loading: "Checking connection…",
    read_access: "Read access",
    waiting: "Waiting for sign-in",
    finishing: "Completing sign-in…",
    connected: "Connected · Read access",
    denied: "Access declined",
    cancelled: "Sign-in cancelled",
    expired: "Sign-in expired",
    failed: "Couldn’t connect",
    status_failed: "Connection status unavailable",
    configure: "Set up Slack app",
    save: "Save application",
    slack_sign_in: "Sign in to Slack",
    client_id: "Client ID",
    client_secret: "Client secret",
    slack_access: "Search public channels",
    slack_connected: "Connected · Public channel search",
    slack_setup: "Register http://127.0.0.1 as the app redirect URL",
};
pub(crate) const RU: Words = Words {
    title: "Подключения",
    back: "К серверам MCP",
    sign_in: "Войти в Linear",
    resume: "Возобновить подключение",
    saved: "Аккаунт сохранён на этом компьютере",
    login_required: "Для подключения войдите снова",
    reopen: "Открыть страницу входа",
    cancel: "Отменить вход",
    refresh: "Обновить статус подключения",
    loading: "Проверяем подключение…",
    read_access: "Только чтение",
    waiting: "Ожидаем входа",
    finishing: "Завершаем вход…",
    connected: "Подключено · Только чтение",
    denied: "В доступе отказано",
    cancelled: "Вход отменён",
    expired: "Время входа истекло",
    failed: "Не удалось подключиться",
    status_failed: "Статус подключения недоступен",
    configure: "Настроить приложение Slack",
    save: "Сохранить приложение",
    slack_sign_in: "Войти в Slack",
    client_id: "ID клиента",
    client_secret: "Секрет клиента",
    slack_access: "Поиск по публичным каналам",
    slack_connected: "Подключено · Поиск по публичным каналам",
    slack_setup: "Адрес перенаправления приложения — http://127.0.0.1",
};

#[derive(Clone, Copy)]
enum Action {
    Open,
    Back,
    Start(Connector),
    Resume,
    Reopen,
    Cancel,
    Refresh,
    Select(Connector),
    Configure,
    Save,
}

fn control(action: Action, words: &Words, label: bool, cx: &mut Context<SidePanelView>) -> Button {
    let (id, icon, text) = match action {
        Action::Open => ("mcp-connections", IconName::Globe, words.title),
        Action::Back => ("mcp-connections-back", IconName::ArrowLeft, words.back),
        Action::Start(Connector::Slack) => {
            ("slack-connect", IconName::ExternalLink, words.slack_sign_in)
        }
        Action::Configure => ("slack-setup", IconName::Globe, words.configure),
        Action::Save => ("slack-save", IconName::Check, words.save),
        Action::Select(Connector::Slack) => ("select-slack", IconName::Globe, "Slack"),
        Action::Select(Connector::Linear) => ("select-linear", IconName::Globe, "Linear"),
        Action::Start(Connector::Linear) => {
            ("linear-connect", IconName::ExternalLink, words.sign_in)
        }
        Action::Resume => ("linear-resume", IconName::RefreshCw, words.resume),
        Action::Reopen => ("linear-reopen", IconName::ExternalLink, words.reopen),
        Action::Cancel => ("linear-cancel", IconName::Close, words.cancel),
        Action::Refresh => ("linear-refresh", IconName::RefreshCw, words.refresh),
    };
    let view = cx.entity();
    Button::new(id)
        .small()
        .ghost()
        .icon(icon)
        .accessibility_label(text)
        .tooltip(text)
        .when(label, |button| button.outline().label(text))
        .on_click(move |_, window, cx| {
            view.update(cx, |this, cx| {
                let request = match action {
                    Action::Select(entry) => {
                        window.focus(&this.focus_handle(cx), cx);
                        this.mcp.select_connector(entry)
                    }
                    Action::Configure => {
                        let id = cx.new(|cx| InputState::new(window, cx));
                        let secret = cx.new(|cx| InputState::new(window, cx).masked(true));
                        window.focus(&id.read(cx).focus_handle(cx), cx);
                        this.mcp.connectors.fields = Some([id, secret]);
                        None
                    }
                    Action::Save => this.mcp.connectors.fields.take().and_then(|[id, secret]| {
                        let app = SlackApplication {
                            client_id: SecretValue::new(id.read(cx).value().to_string()),
                            client_secret: SecretValue::new(secret.read(cx).value().to_string()),
                        };
                        window.focus(&this.focus_handle(cx), cx);
                        this.mcp.configure_slack(app)
                    }),
                    Action::Open => {
                        window.focus(&this.focus_handle(cx), cx);
                        this.mcp.open_connectors()
                    }
                    Action::Back => {
                        this.mcp.close_connectors();
                        window.focus(&this.focus_handle(cx), cx);
                        None
                    }
                    Action::Start(_) | Action::Resume => {
                        let request = this.mcp.start_connector();
                        if request.is_some() {
                            this.login_window = Some(window.window_handle());
                        }
                        request
                    }
                    Action::Refresh => this.mcp.read_connector(),
                    Action::Cancel => this.mcp.cancel_connector(),
                    Action::Reopen => {
                        if let Some(address) = &this.mcp.connectors.address {
                            cx.open_url(address.expose());
                        }
                        None
                    }
                };
                if let Some(request) = request {
                    cx.emit(PanelCommand(request));
                }
                cx.notify();
            });
        })
}

pub(in crate::mcp_panel) fn button(
    this: &SidePanelView,
    label: bool,
    cx: &mut Context<SidePanelView>,
) -> Button {
    control(Action::Open, this.strings.panels.edit.connectors, label, cx)
}

pub(in crate::mcp_panel) fn render(
    this: &SidePanelView,
    tokens: &NavakTokens,
    cx: &mut Context<SidePanelView>,
) -> AnyElement {
    let words = this.strings.panels.edit.connectors;
    let state = &this.mcp.connectors;
    let phase = state.status.as_ref().map(|s| s.phase);
    let status = if state.failed {
        words.status_failed
    } else if state
        .pending
        .is_some_and(|(_, kind)| kind == Operation::Start)
    {
        words.waiting
    } else {
        match phase {
            None => words.loading,
            Some(Phase::Idle) if state.selected == Connector::Slack => words.slack_access,
            Some(Phase::Idle) => words.read_access,
            Some(Phase::Preparing | Phase::Waiting) => words.waiting,
            Some(Phase::Finishing) => words.finishing,
            Some(Phase::Connected) if state.selected == Connector::Slack => words.slack_connected,
            Some(Phase::Connected) => words.connected,
            Some(Phase::Saved) => words.saved,
            Some(Phase::LoginRequired) => words.login_required,
            Some(Phase::Denied) => words.denied,
            Some(Phase::Cancelled) => words.cancelled,
            Some(Phase::Expired) => words.expired,
            Some(Phase::SetupRequired) => words.slack_setup,
            Some(Phase::Failed) => words.failed,
        }
    };
    let mut actions = h_flex().gap(px_rems(4));
    if state.failed {
        actions = actions.child(control(Action::Refresh, words, false, cx));
    } else if state.fields.is_none()
        && state
            .pending
            .is_none_or(|(_, kind)| kind == Operation::Read)
    {
        match phase {
            Some(
                Phase::Idle
                | Phase::Failed
                | Phase::Denied
                | Phase::Cancelled
                | Phase::Expired
                | Phase::LoginRequired,
            ) => {
                actions = actions.child(control(Action::Start(state.selected), words, true, cx));
            }
            Some(Phase::Preparing | Phase::Waiting) => {
                if state.address.is_some() {
                    actions = actions.child(control(Action::Reopen, words, true, cx));
                }
                if state.status.as_ref().is_some_and(|s| s.attempt.is_some()) {
                    actions = actions.child(control(Action::Cancel, words, false, cx));
                }
            }
            Some(Phase::Saved) => actions = actions.child(control(Action::Resume, words, true, cx)),
            _ => {}
        }
        if state.selected == Connector::Slack
            && matches!(
                phase,
                Some(
                    Phase::Idle
                        | Phase::SetupRequired
                        | Phase::Failed
                        | Phase::Denied
                        | Phase::Expired
                        | Phase::Cancelled
                        | Phase::LoginRequired
                        | Phase::Saved
                )
            )
        {
            actions = actions.child(control(Action::Configure, words, true, cx));
        }
    }
    v_flex()
        .id("mcp-connector-catalog")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p(px_rems(10))
        .gap(px_rems(10))
        .child(
            h_flex()
                .gap(px_rems(6))
                .child(control(Action::Back, words, false, cx))
                .child(
                    gpui_kit::div()
                        .text_role(tokens.font.title)
                        .text_color(tokens.text.primary)
                        .child(words.title),
                ),
        )
        .child(
            v_flex()
                .gap(px_rems(4))
                .child(
                    gpui_kit::div()
                        .text_role(tokens.font.body)
                        .font_weight(crate::theme::fonts::EMPHASIS)
                        .text_color(tokens.text.primary)
                        .child(if state.selected == Connector::Linear {
                            "Linear"
                        } else {
                            "Slack"
                        }),
                )
                .child(
                    look::quiet(tokens, status)
                        .id("mcp-connector-status")
                        .role(gpui_kit::Role::Status)
                        .aria_label(status)
                        .test_support(),
                )
                .when_some(state.fields.as_ref(), |row, [id, secret]| {
                    row.child(look::quiet(tokens, words.client_id))
                        .child(
                            Input::new(id)
                                .id("slack-client-id")
                                .aria_label(words.client_id),
                        )
                        .child(look::quiet(tokens, words.client_secret))
                        .child(
                            Input::new(secret)
                                .id("slack-client-secret")
                                .aria_label(words.client_secret)
                                .content_type(
                                    gpui_kit::component::input::InputContentType::Password,
                                ),
                        )
                        .child(control(Action::Save, words, true, cx))
                })
                .child(actions),
        )
        .child(crate::ui::divider(tokens))
        .child(control(
            Action::Select(if state.selected == Connector::Linear {
                Connector::Slack
            } else {
                Connector::Linear
            }),
            words,
            true,
            cx,
        ))
        .into_any_element()
}
