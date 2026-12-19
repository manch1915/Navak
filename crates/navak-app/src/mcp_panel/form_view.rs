//! The MCP editor in the panel: the form's fields, the presses that reach
//! the model ([`super::edit`]) and what it draws: the server form, the
//! profile form, the held servers and the last refusal.

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use navak_core::mcp::ServerName;

use super::edit::{
    DraftProblem, Form, Keep, McpRefusal, Refused, Removal, SECRET_SLOTS, ServerDraft,
    TransportKind, Write,
};
use super::strings::EditStrings;
use crate::panel_frame as look;
use crate::side_panel::view::{SidePanelView, reason};
use crate::theme::{NavakTokens, px_rems};

/// Key context of the panel while a form is open: its one-letter keys are
/// off, so letters reach the fields.
pub const FORM_CONTEXT: &str = "SidePanelForm";

/// Opens a filled sample form off screen, for pictures.
pub const SAMPLE_FORM_ENV: &str = "NAVAK_TEST_MCP_FORM";

/// The fields of the MCP forms. The secret values are masked and emptied
/// whenever a form closes.
pub struct McpInputs {
    name: Entity<InputState>,
    command: Entity<InputState>,
    args: Entity<InputState>,
    cwd: Entity<InputState>,
    env: Entity<InputState>,
    url: Entity<InputState>,
    headers: Entity<InputState>,
    secret_names: Vec<Entity<InputState>>,
    secret_values: Vec<Entity<InputState>>,
}

impl McpInputs {
    fn new(s: &EditStrings, window: &mut Window, cx: &mut Context<SidePanelView>) -> Self {
        let mut field = |placeholder: &'static str, masked: bool| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(masked)
            })
        };
        let name = field(s.profile_name, false);
        let command = field("npx", false);
        let args = field("-y @scope/server", false);
        let cwd = field("C:\\…", false);
        let env = field("KEY=value", false);
        let url = field("https://", false);
        let headers = field("Name: value", false);
        let secret_names = (0..SECRET_SLOTS)
            .map(|_| field(s.secret_name, false))
            .collect();
        let secret_values = (0..SECRET_SLOTS)
            .map(|_| field(s.secret_value, true))
            .collect();
        Self {
            name,
            command,
            args,
            cwd,
            env,
            url,
            headers,
            secret_names,
            secret_values,
        }
    }

    fn fill(&self, draft: &ServerDraft, window: &mut Window, cx: &mut App) {
        let set = |input: &Entity<InputState>, text: &str, window: &mut Window, cx: &mut App| {
            input.update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
        };
        set(&self.name, &draft.name, window, cx);
        set(&self.command, &draft.command, window, cx);
        set(&self.args, &draft.args, window, cx);
        set(&self.cwd, &draft.cwd, window, cx);
        set(&self.env, &draft.env, window, cx);
        set(&self.url, &draft.url, window, cx);
        set(&self.headers, &draft.headers, window, cx);
        for (input, text) in self.secret_names.iter().zip(&draft.secret_names) {
            set(input, text, window, cx);
        }
        for (input, text) in self.secret_values.iter().zip(&draft.secret_values) {
            set(input, text, window, cx);
        }
    }

    fn draft(&self, cx: &App) -> ServerDraft {
        let text = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let mut draft = ServerDraft {
            name: text(&self.name),
            command: text(&self.command),
            args: text(&self.args),
            cwd: text(&self.cwd),
            env: text(&self.env),
            url: text(&self.url),
            headers: text(&self.headers),
            ..ServerDraft::default()
        };
        for (slot, input) in draft.secret_names.iter_mut().zip(&self.secret_names) {
            *slot = text(input);
        }
        for (slot, input) in draft.secret_values.iter_mut().zip(&self.secret_values) {
            *slot = text(input);
        }
        draft
    }
}

impl SidePanelView {
    fn fill_form(&mut self, draft: &ServerDraft, window: &mut Window, cx: &mut Context<Self>) {
        if self.mcp_inputs.is_none() {
            self.mcp_inputs = Some(McpInputs::new(&self.strings.panels.edit, window, cx));
        }
        if let Some(inputs) = &self.mcp_inputs {
            inputs.fill(draft, window, cx);
            inputs.name.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Opens the form for a new server.
    pub(crate) fn mcp_new_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.mcp.open_new_server();
        self.fill_form(&draft, window, cx);
    }

    /// Opens the form of `server`.
    pub(crate) fn mcp_edit_server(
        &mut self,
        server: &ServerName,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.mcp.open_server(server) {
            self.fill_form(&draft, window, cx);
        }
    }

    /// Off screen with `NAVAK_TEST_MCP_FORM=1` (pictures only): the form of
    /// a new server, filled with made-up values, the first time MCP shows.
    pub(crate) fn mcp_sample_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = std::env::var("NAVAK_TEST_OFFSCREEN").ok().as_deref() == Some("1")
            && std::env::var(SAMPLE_FORM_ENV).ok().as_deref() == Some("1");
        if !wanted || self.mcp_inputs.is_some() {
            return;
        }
        let mut draft = self.mcp.open_new_server();
        draft.name = "docs-search".to_owned();
        draft.command = "npx".to_owned();
        draft.args = "-y @example/docs-mcp --port 0".to_owned();
        draft.env = "LOG_LEVEL=warn".to_owned();
        draft.secret_names[0] = "DOCS_TOKEN".to_owned();
        draft.secret_values[0] = "sample-not-a-real-token".to_owned();
        self.fill_form(&draft, window, cx);
        window.focus(&self.focus_handle, cx);
    }

    /// Opens the form for a new profile.
    pub(crate) fn mcp_new_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mcp.open_new_profile();
        self.fill_form(&ServerDraft::default(), window, cx);
    }

    /// Opens the form of profile `name`.
    pub(crate) fn mcp_edit_profile(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(name) = self.mcp.open_profile(name) {
            let draft = ServerDraft {
                name,
                ..ServerDraft::default()
            };
            self.fill_form(&draft, window, cx);
        }
    }

    /// Saves the open form.
    pub(crate) fn mcp_save(&mut self, cx: &mut Context<Self>) {
        let Some(inputs) = &self.mcp_inputs else {
            return;
        };
        let draft = inputs.draft(cx);
        let ask = match self.mcp.form() {
            Some(Form::Server { .. }) => self.mcp.save_server(&draft),
            Some(Form::Profile { .. }) => self.mcp.save_profile(&draft.name),
            None => None,
        };
        self.mcp_emit(ask, cx);
    }

    /// Closes the form; its fields, the secret values among them, empty.
    pub(crate) fn mcp_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mcp.close_form();
        if let Some(inputs) = &self.mcp_inputs {
            inputs.fill(&ServerDraft::default(), window, cx);
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn mcp_emit(&mut self, ask: Option<crate::engine::PanelRequest>, cx: &mut Context<Self>) {
        if let Some(ask) = ask {
            cx.emit(crate::side_panel::view::PanelCommand(ask));
        }
        cx.notify();
    }

    fn mcp_press(
        &mut self,
        press: impl FnOnce(&mut super::McpPanel) -> Option<crate::engine::PanelRequest>,
        cx: &mut Context<Self>,
    ) {
        let ask = press(&mut self.mcp);
        self.mcp_emit(ask, cx);
    }
}

fn problem_text(s: &EditStrings, problem: DraftProblem) -> &'static str {
    s.problems[match problem {
        DraftProblem::Name => 0,
        DraftProblem::Command => 1,
        DraftProblem::Url => 2,
        DraftProblem::Env => 3,
        DraftProblem::Headers => 4,
        DraftProblem::Secret => 5,
    }]
}

/// The words of a refusal.
pub fn refusal_text(this: &SidePanelView, refused: &Refused) -> String {
    let s = &this.strings.panels.edit;
    let message = &refused.message;
    match refused.refusal {
        McpRefusal::Unsupported => s.unsupported.to_owned(),
        McpRefusal::Changed => s.changed.to_owned(),
        McpRefusal::ConfirmationRequired => match refused.keeps() {
            Some(Keep::Rules) => s.keep_rules.to_owned(),
            _ => s.keep_secrets.to_owned(),
        },
        McpRefusal::Conflict => s.conflict.replace("{message}", message),
        McpRefusal::BadRequest => s.bad_request.replace("{message}", message),
        McpRefusal::NotFound => s.not_found.replace("{message}", message),
        McpRefusal::Failed(error) => s
            .failed
            .replace("{reason}", reason(&this.strings.panels, error)),
    }
}

fn label(t: &NavakTokens, text: &'static str) -> gpui_kit::Div {
    look::quiet(t, text).pt(px_rems(2))
}

fn button(
    t: &NavakTokens,
    id: impl Into<gpui_kit::ElementId>,
    text: impl Into<SharedString>,
    kind: look::ActionKind,
    stance: look::Stance,
    cx: &mut Context<SidePanelView>,
    on: impl Fn(&mut SidePanelView, &mut Window, &mut Context<SidePanelView>) + 'static,
) -> AnyElement {
    let view = cx.entity();
    look::action(t, id, text, None, kind, stance)
        .when(!stance.disabled, |b| {
            b.on_click(move |_, window, cx| {
                view.update(cx, |this, cx| on(this, window, cx));
            })
        })
        .into_any_element()
}

/// The refusal under the form or the list, with what it lets the owner do.
pub fn refusal(
    this: &SidePanelView,
    t: &NavakTokens,
    cx: &mut Context<SidePanelView>,
) -> Option<AnyElement> {
    let refused = this.mcp.refused()?.clone();
    let s = &this.strings.panels.edit;
    let tone = match refused.refusal {
        McpRefusal::ConfirmationRequired | McpRefusal::Changed => look::Tone::Attention,
        _ => look::Tone::Failure,
    };
    let mut block =
        v_flex()
            .gap(px_rems(8))
            .child(look::notice(t, tone, refusal_text(this, &refused)));
    if refused.refusal == McpRefusal::ConfirmationRequired && !refused.message.is_empty() {
        block = block.child(look::quiet(t, refused.message.clone()).px(px_rems(4)));
    }
    let mut actions = h_flex().gap(px_rems(8)).flex_wrap();
    match (refused.refusal, refused.keeps()) {
        (McpRefusal::Changed, _) => {
            actions = actions.child(button(
                t,
                "mcp-reload",
                s.reload,
                look::ActionKind::Primary,
                look::Stance::default(),
                cx,
                |this, _, cx| this.mcp_press(super::McpPanel::reload_file, cx),
            ));
        }
        (_, Some(keep)) => {
            actions = actions.child(button(
                t,
                "mcp-keep",
                s.keep,
                look::ActionKind::Primary,
                look::Stance::default(),
                cx,
                move |this, _, cx| this.mcp_press(|mcp| mcp.keep(keep), cx),
            ));
        }
        _ => {}
    }
    actions = actions.child(button(
        t,
        "mcp-dismiss",
        s.cancel,
        look::ActionKind::Quiet,
        look::Stance::default(),
        cx,
        |this, _, cx| {
            this.mcp.dismiss_refusal();
            cx.notify();
        },
    ));
    Some(block.child(actions).into_any_element())
}

/// The servers `mcp.toml` gives a program the owner has not approved: what
/// changed for each and one button to approve them as shown.
pub fn held(
    this: &SidePanelView,
    t: &NavakTokens,
    cx: &mut Context<SidePanelView>,
) -> Option<AnyElement> {
    let config = this.mcp.config()?;
    if config.held.is_empty() {
        return None;
    }
    let s = &this.strings.panels.edit;
    let mut block =
        v_flex()
            .gap(px_rems(6))
            .child(look::notice(t, look::Tone::Attention, s.held_title));
    for server in &config.held {
        let old = server
            .old_program
            .clone()
            .unwrap_or_else(|| s.held_none.to_owned());
        let new = server.new_program.clone().unwrap_or_default();
        block = block.child(
            look::body(
                t,
                s.held_change
                    .replace("{server}", server.server.as_str())
                    .replace("{old}", &old)
                    .replace("{new}", &new),
            )
            .px(px_rems(4)),
        );
        let mut keeps = Vec::new();
        if !server.rules.is_empty() {
            keeps.push(s.held_rules.replace("{ids}", &server.rules.join(", ")));
        }
        if !server.secrets.is_empty() {
            keeps.push(
                s.held_secrets
                    .replace("{names}", &server.secrets.join(", ")),
            );
        }
        if !keeps.is_empty() {
            block = block.child(
                look::quiet(t, s.held_keeps.replace("{what}", &keeps.join("; "))).px(px_rems(4)),
            );
        }
    }
    let busy = this.mcp.writing().is_some();
    block = block.child(h_flex().child(button(
        t,
        "mcp-held-confirm",
        s.held_confirm,
        look::ActionKind::Primary,
        look::Stance {
            loading: matches!(this.mcp.writing(), Some(Write::ConfirmHeld(_))),
            disabled: busy,
            ..look::Stance::default()
        },
        cx,
        |this, _, cx| this.mcp_press(super::McpPanel::confirm_held, cx),
    )));
    Some(block.into_any_element())
}

/// The confirmation of a removal waiting for its second press.
pub fn removal(
    this: &SidePanelView,
    t: &NavakTokens,
    cx: &mut Context<SidePanelView>,
) -> Option<AnyElement> {
    let removal = this.mcp.removing()?.clone();
    let s = &this.strings.panels.edit;
    let text = match &removal {
        Removal::Server(server) => s.remove_server_confirm.replace("{server}", server.as_str()),
        Removal::Profile(name) => s.remove_profile_confirm.replace("{profile}", name),
    };
    let again = removal;
    Some(
        super::view::confirm_frame(t)
            .child(look::body(t, text))
            .child(
                h_flex()
                    .gap(px_rems(8))
                    .justify_end()
                    .child(button(
                        t,
                        "mcp-remove-cancel",
                        s.cancel,
                        look::ActionKind::Quiet,
                        look::Stance::default(),
                        cx,
                        |this, _, cx| {
                            this.mcp.cancel_remove();
                            cx.notify();
                        },
                    ))
                    .child(button(
                        t,
                        "mcp-remove-confirm",
                        s.remove_confirm,
                        look::ActionKind::Danger,
                        look::Stance::default(),
                        cx,
                        move |this, _, cx| {
                            let removal = again.clone();
                            this.mcp_press(|mcp| mcp.remove(removal), cx);
                        },
                    )),
            )
            .into_any_element(),
    )
}

/// A labelled field.
fn field(t: &NavakTokens, text: &'static str, input: &Entity<InputState>) -> AnyElement {
    v_flex()
        .gap(px_rems(4))
        .child(label(t, text))
        .child(Input::new(input))
        .into_any_element()
}

/// The open form, if any.
pub fn form(
    this: &SidePanelView,
    t: &NavakTokens,
    cx: &mut Context<SidePanelView>,
) -> Option<AnyElement> {
    let form = this.mcp.form()?.clone();
    let inputs = this.mcp_inputs.as_ref()?;
    let s = &this.strings.panels.edit;
    let ink = look::ink(t);
    let mut block = v_flex()
        .id("mcp-form")
        .flex_shrink_0()
        .rounded(t.radius.lg)
        .border_1()
        .border_color(ink.line_strong)
        .px(px_rems(12))
        .py(px_rems(10))
        .gap(px_rems(10));
    let saving = this.mcp.writing().is_some();
    match &form {
        Form::Server {
            editing,
            transport,
            problem,
        } => {
            let heading = match editing {
                Some(name) => s.form_edit_server.replace("{server}", name.as_str()),
                None => s.form_new_server.to_owned(),
            };
            block = block.child(look::section(t, heading));
            if editing.is_none() {
                block = block.child(field(t, s.fields[0], &inputs.name));
            }
            let mut kinds = h_flex().gap(px_rems(8));
            for (index, kind) in [TransportKind::Stdio, TransportKind::Http]
                .into_iter()
                .enumerate()
            {
                let chosen = *transport == kind;
                kinds = kinds.child(button(
                    t,
                    SharedString::from(format!("mcp-transport-{index}")),
                    s.transports[index],
                    if chosen {
                        look::ActionKind::Primary
                    } else {
                        look::ActionKind::Quiet
                    },
                    look::Stance::default(),
                    cx,
                    move |this, _, cx| {
                        this.mcp.set_transport(kind);
                        cx.notify();
                    },
                ));
            }
            block = block.child(kinds);
            match transport {
                TransportKind::Stdio => {
                    block = block
                        .child(field(t, s.fields[1], &inputs.command))
                        .child(field(t, s.fields[2], &inputs.args))
                        .child(field(t, s.fields[3], &inputs.cwd))
                        .child(field(t, s.fields[4], &inputs.env));
                }
                TransportKind::Http => {
                    block = block.child(field(t, s.fields[5], &inputs.url)).child(field(
                        t,
                        s.fields[6],
                        &inputs.headers,
                    ));
                }
            }
            let mut secrets = v_flex().gap(px_rems(6)).child(label(t, s.secrets));
            for (name, value) in inputs.secret_names.iter().zip(&inputs.secret_values) {
                secrets = secrets.child(
                    h_flex()
                        .gap(px_rems(8))
                        .child(div().w(px_rems(130)).flex_none().child(Input::new(name)))
                        .child(div().flex_1().min_w_0().child(Input::new(value))),
                );
            }
            // Said once under the fields: a placeholder that long is cut.
            secrets = secrets.child(look::quiet(t, s.secrets_keep));
            block = block.child(secrets);
            if let Some(problem) = problem {
                block = block.child(look::notice(
                    t,
                    look::Tone::Failure,
                    problem_text(s, *problem),
                ));
            }
        }
        Form::Profile {
            editing,
            servers,
            bad_name,
        } => {
            let heading = match editing {
                Some(name) => s.form_profile.replace("{profile}", name),
                None => s.new_profile.to_owned(),
            };
            block = block.child(look::section(t, heading));
            if editing.is_none() {
                block = block.child(field(t, s.fields[0], &inputs.name));
            }
            let names: Vec<ServerName> = this
                .mcp
                .config()
                .map(|config| {
                    config
                        .servers
                        .iter()
                        .map(|spec| spec.name.clone())
                        .collect()
                })
                .unwrap_or_default();
            let mut list = h_flex().gap(px_rems(6)).flex_wrap();
            for name in names {
                let chosen = servers.contains(&name);
                let pick = name.clone();
                list = list.child(button(
                    t,
                    SharedString::from(format!("mcp-profile-server-{}", name.as_str())),
                    SharedString::from(name.as_str().to_owned()),
                    if chosen {
                        look::ActionKind::Primary
                    } else {
                        look::ActionKind::Quiet
                    },
                    look::Stance::default(),
                    cx,
                    move |this, _, cx| {
                        this.mcp.toggle_profile_server(&pick);
                        cx.notify();
                    },
                ));
            }
            block = block.child(list);
            if *bad_name {
                block = block.child(look::notice(t, look::Tone::Failure, s.bad_profile));
            }
        }
    }
    if this.mcp.rewrite_note() {
        block = block.child(look::quiet(t, s.rewrite_note));
    }
    if let Some(refused) = refusal(this, t, cx) {
        block = block.child(refused);
    }
    block = block.child(
        h_flex()
            .gap(px_rems(8))
            .justify_end()
            .child(button(
                t,
                "mcp-form-cancel",
                s.cancel,
                look::ActionKind::Quiet,
                look::Stance::default(),
                cx,
                |this, window, cx| this.mcp_cancel(window, cx),
            ))
            .child(button(
                t,
                "mcp-form-save",
                if saving { s.saving } else { s.save },
                look::ActionKind::Primary,
                look::Stance {
                    loading: saving,
                    disabled: saving,
                    ..look::Stance::default()
                },
                cx,
                |this, _, cx| this.mcp_save(cx),
            )),
    );
    Some(block.into_any_element())
}
