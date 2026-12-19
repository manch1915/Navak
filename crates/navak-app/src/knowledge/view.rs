//! The skills, memory and instructions screens as GPUI draws them: one card beside the
//! feed shows one screen at a time. The models are in the sibling modules; keys and
//! clicks here only call them and pass what they ask of the engine out as
//! [`KnowledgeCommand`]s.
//!
//! Keys (`docs/KEYS.md`): `Ctrl+Alt+K` skills, `Ctrl+Alt+N` memory, `Ctrl+Alt+I` the
//! instruction files; each shows its screen or hides it, and every key of a screen is
//! written in its foot.

mod artifact_diagram;
mod artifact_panel;
mod artifact_publication;
mod artifact_save;

use std::ops::Range;

use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable as _, InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    UniformListScrollHandle, Window, div, uniform_list,
};
use navak_core::model::{AgentKind, SessionId};
use navak_ipc::{InstructionsFile, SkillRisk, SkillScope, SkillSource};

use super::instructions::{InstructionsModel, Notice, Place};
use super::memory::{self, MemoryModel};
use super::skills::{self, Face, SkillsModel};
use super::{INSTRUCTIONS_REQUESTS, NOTES_REQUESTS, Problem, Refusal, Screen};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::panel_frame as frame;
use crate::panel_frame::ActionKind;
use crate::sidebar::WINDOW_CONTEXT;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, mono_font, px_rems};

gpui_kit::actions!(
    knowledge,
    [
        /// Shows the artifact library.
        ShowArtifacts,
        /// Shows the skills, or hides them.
        ShowSkills,
        /// Shows the notes (the memory), or hides them.
        ShowMemory,
        /// Shows the editor of `CLAUDE.md` and `AGENTS.md`, or hides it.
        ShowInstructions,
        /// Closes the screen, or goes back a step.
        KnowledgeClose,
        /// The next row.
        KnowledgeNext,
        /// The previous row.
        KnowledgePrevious,
        /// Searches, opens the row, or switches the skill.
        KnowledgeEnter,
        /// The other face of the skills: installed or the catalog.
        KnowledgeTab,
        /// Switches the highlighted skill on or off.
        SkillsToggle,
        /// Installs into the other agent's folder.
        SkillsAgent,
        /// Installs into the personal folder or the project's.
        SkillsScope,
        /// Accepts the findings of the check.
        SkillsAccept,
        /// Installs the previewed skill.
        SkillsInstall,
        /// Writes a quick note from the session in front.
        MemoryQuickNote,
        /// Saves the quick note.
        MemorySave,
        /// Saves the instruction file.
        InstructionsSave,
        /// Reads the instruction file again.
        InstructionsReload,
        /// The other file: `CLAUDE.md` or `AGENTS.md`.
        InstructionsSwitchFile,
        /// The project's file or the global one.
        InstructionsSwitchPlace,
    ]
);

/// Key context of the skills screen.
pub const SKILLS_CONTEXT: &str = "KnowledgeSkills";
/// Key context of the memory screen.
pub const MEMORY_CONTEXT: &str = "KnowledgeMemory";
/// Key context of the instructions editor.
pub const INSTRUCTIONS_CONTEXT: &str = "KnowledgeInstructions";
/// The one-line search field: its keys win over the text input's.
const SEARCH: &str = "KnowledgeSearch > Input";
/// The text areas: only the keys a text area has no use for.
const TEXT: &str = "KnowledgeText > Input";

/// Every binding of the three screens.
pub fn bindings() -> Vec<KeyBinding> {
    let w = Some(WINDOW_CONTEXT);
    let mut all = vec![
        KeyBinding::new("ctrl-alt-k", ShowSkills, w),
        KeyBinding::new("ctrl-alt-n", ShowMemory, w),
        KeyBinding::new("ctrl-alt-i", ShowInstructions, w),
    ];
    for context in [SKILLS_CONTEXT, MEMORY_CONTEXT, SEARCH] {
        let at = Some(context);
        all.extend([
            KeyBinding::new("escape", KnowledgeClose, at),
            KeyBinding::new("down", KnowledgeNext, at),
            KeyBinding::new("up", KnowledgePrevious, at),
            KeyBinding::new("enter", KnowledgeEnter, at),
        ]);
    }
    let skills = Some(SKILLS_CONTEXT);
    all.extend([
        KeyBinding::new("tab", KnowledgeTab, skills),
        KeyBinding::new("tab", KnowledgeTab, Some(SEARCH)),
        KeyBinding::new("space", SkillsToggle, skills),
        KeyBinding::new("alt-t", SkillsToggle, skills),
        KeyBinding::new("alt-g", SkillsAgent, skills),
        KeyBinding::new("alt-p", SkillsScope, skills),
        KeyBinding::new("alt-a", SkillsAccept, skills),
        KeyBinding::new("ctrl-enter", SkillsInstall, skills),
        KeyBinding::new("alt-n", MemoryQuickNote, Some(MEMORY_CONTEXT)),
        KeyBinding::new("ctrl-enter", MemorySave, Some(MEMORY_CONTEXT)),
    ]);
    for context in [INSTRUCTIONS_CONTEXT, TEXT] {
        let at = Some(context);
        all.extend([
            KeyBinding::new("escape", KnowledgeClose, at),
            KeyBinding::new("ctrl-s", InstructionsSave, at),
            KeyBinding::new("ctrl-r", InstructionsReload, at),
            KeyBinding::new("alt-f", InstructionsSwitchFile, at),
            KeyBinding::new("alt-g", InstructionsSwitchPlace, at),
        ]);
    }
    all
}

/// Registers the screens' keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
    cx.bind_keys(
        [
            "left", "right", "home", "end", "enter", "space", "down", "escape",
        ]
        .map(|key| KeyBinding::new(key, gpui_kit::NoAction, Some("ArtifactCategoryTab"))),
    );
}

/// The screens' window-wide commands on `element`, the window's root.
pub fn window_keys(view: &Entity<KnowledgeView>, element: Div) -> Div {
    let artifacts = view.clone();
    let (skills, memory, instructions) = (view.clone(), view.clone(), view.clone());
    element
        .on_action(move |_: &ShowArtifacts, window, cx| {
            artifacts.update(cx, |this, cx| this.toggle(Screen::Artifacts, window, cx));
        })
        .on_action(move |_: &ShowSkills, window, cx| {
            skills.update(cx, |this, cx| this.toggle(Screen::Skills, window, cx));
        })
        .on_action(move |_: &ShowMemory, window, cx| {
            memory.update(cx, |this, cx| this.toggle(Screen::Memory, window, cx));
        })
        .on_action(move |_: &ShowInstructions, window, cx| {
            instructions.update(cx, |this, cx| {
                this.toggle(Screen::Instructions, window, cx);
            });
        })
}

/// What the screens ask of the window.
#[derive(Clone, Debug)]
pub enum KnowledgeCommand {
    /// A call for the engine.
    Call(PanelRequest),
    /// Show a screen: the window answers with the session in front.
    Open(Screen),
    /// Open the outbox to review an artifact publication.
    OpenOutbox,
}

impl EventEmitter<KnowledgeCommand> for KnowledgeView {}

/// The card. See the module documentation.
pub struct KnowledgeView {
    pub(crate) strings: &'static Strings,
    pub(crate) focus_handle: FocusHandle,
    screen: Option<Screen>,
    artifacts: super::artifacts::Library,
    publication: super::publication::Publication,
    publication_fields: Option<artifact_publication::Fields>,
    plugin_panel: Option<(
        super::publication::Selection,
        Entity<crate::plugin_panel::PluginPanel>,
    )>,
    artifact_scroll: gpui_kit::ScrollHandle,
    diagram_image: artifact_diagram::DiagramImage,
    artifact_shot: Option<artifact_panel::Shot>,
    pub(crate) skills: SkillsModel,
    pub(crate) memory: MemoryModel,
    pub(crate) instructions: InstructionsModel,
    filter: Entity<InputState>,
    search: Entity<InputState>,
    notes_search: Entity<InputState>,
    quick: Entity<TextareaState>,
    editor: Entity<TextareaState>,
    rendered: Entity<TextViewState>,
    list_scroll: UniformListScrollHandle,
    return_focus: Option<FocusHandle>,
    _watch: Vec<Subscription>,
}

impl KnowledgeView {
    /// Closed.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = &strings.knowledge;
        let field = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let filter = field(s.skills_filter, window, cx);
        let search = field(s.skills_search, window, cx);
        let notes_search = field(s.memory_search, window, cx);
        let quick = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(6, 14)
                .placeholder(s.memory_quick_placeholder)
        });
        let editor = cx.new(|cx| TextareaState::new(window, cx).auto_grow(24, 24));
        let rendered = cx.new(|cx| TextViewState::markdown("", cx));
        let typed = |state: &Entity<InputState>, cx: &App| state.read(cx).value().to_string();
        let watch = vec![
            cx.subscribe_in(
                &filter,
                window,
                move |this, state, event: &InputEvent, _, cx| {
                    if let InputEvent::Change = event {
                        let text = typed(state, cx);
                        this.skills.set_text(&text);
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &search,
                window,
                move |this, state, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        let text = typed(state, cx);
                        this.skills.set_text(&text);
                        cx.notify();
                    }
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => this.install(cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &notes_search,
                window,
                move |this, state, event: &InputEvent, _, cx| {
                    if let InputEvent::Change = event {
                        let text = typed(state, cx);
                        this.memory.set_query(&text);
                    }
                },
            ),
            cx.subscribe_in(&quick, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter {
                    secondary: true, ..
                } = event
                {
                    this.save_quick(window, cx);
                }
            }),
            cx.subscribe_in(
                &editor,
                window,
                |this, state: &Entity<TextareaState>, event: &InputEvent, _, cx| {
                    if let InputEvent::Change = event {
                        let text = state.read(cx).value().to_string();
                        this.instructions.set_draft(&text);
                        this.rendered
                            .update(cx, |rendered, cx| rendered.set_text(&text, cx));
                        cx.notify();
                    }
                },
            ),
        ];
        Self {
            strings,
            focus_handle: cx.focus_handle(),
            screen: None,
            artifacts: Default::default(),
            publication: Default::default(),
            publication_fields: None,
            plugin_panel: None,
            artifact_scroll: gpui_kit::ScrollHandle::new(),
            diagram_image: Default::default(),
            artifact_shot: artifact_panel::Shot::requested(),
            skills: SkillsModel::new(),
            memory: MemoryModel::new(),
            instructions: InstructionsModel::new(),
            filter,
            search,
            notes_search,
            quick,
            editor,
            rendered,
            list_scroll: UniformListScrollHandle::new(),
            return_focus: None,
            _watch: watch,
        }
    }

    /// The screen shown.
    pub fn screen(&self) -> Option<Screen> {
        self.screen
    }

    /// Whether the card shows.
    pub fn is_open(&self) -> bool {
        self.screen.is_some()
    }

    /// Whether an answer is the screens'.
    pub fn owns(request: RequestId) -> bool {
        super::owns(request)
    }

    fn emit_all(&mut self, asks: impl IntoIterator<Item = PanelRequest>, cx: &mut Context<Self>) {
        for ask in asks {
            if let Some(ask) = self.artifacts.admit(ask) {
                cx.emit(KnowledgeCommand::Call(ask));
            }
        }
    }

    // --- Showing -----------------------------------------------------------------

    /// The screen's key: shows it; from inside hides it; from elsewhere brings focus back.
    pub fn toggle(&mut self, screen: Screen, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Some(screen) {
            cx.emit(KnowledgeCommand::Open(screen));
        } else if self.focus_handle.contains_focused(window, cx) {
            self.hide(window, cx);
        } else {
            self.return_focus = window.focused(cx);
            self.focus_main(window, cx);
        }
    }

    /// Shows `screen` for the session in front and its folder.
    pub fn show(
        &mut self,
        screen: Screen,
        session: Option<SessionId>,
        folder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.focus_handle.contains_focused(window, cx) {
            self.return_focus = window.focused(cx);
        }
        self.dismiss_publication();
        if screen != Screen::Artifacts {
            self.artifacts.close();
        }
        self.plugin_panel = None;
        self.screen = Some(screen);
        let asks = match screen {
            Screen::Skills => {
                for field in [&self.filter, &self.search] {
                    field.update(cx, |field, cx| field.set_value("", window, cx));
                }
                self.skills.open(folder)
            }
            Screen::Artifacts => self.artifacts.open(session),
            Screen::Memory => self.memory.open(session),
            Screen::Instructions => {
                let text = self.instructions.draft().to_owned();
                self.rendered
                    .update(cx, |rendered, cx| rendered.set_text(&text, cx));
                self.instructions.open(session)
            }
        };
        self.emit_all(asks, cx);
        self.focus_main(window, cx);
        cx.notify();
    }

    /// Hides the card; focus goes back where it was. A draft stays in the editor.
    pub fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_diagram(window, cx);
        self.dismiss_publication();
        self.plugin_panel = None;
        self.screen = None;
        self.artifacts.close();
        if let Some(back) = self.return_focus.take() {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    fn focus_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = match self.screen {
            Some(Screen::Skills) => match self.skills.face() {
                Face::Installed => self.filter.read(cx).focus_handle(cx),
                Face::Catalog => self.search.read(cx).focus_handle(cx),
            },
            Some(Screen::Memory) => match self.memory.face() {
                memory::Face::Capture => self.quick.read(cx).focus_handle(cx),
                // The field is gone while a note shows: the card keeps the keys.
                memory::Face::Note => self.focus_handle.clone(),
                memory::Face::List => self.notes_search.read(cx).focus_handle(cx),
            },
            Some(Screen::Artifacts) => self.focus_handle.clone(),
            Some(Screen::Instructions) => self.editor.read(cx).focus_handle(cx),
            None => return,
        };
        window.focus(&handle, cx);
        cx.notify();
    }

    // --- Answers ------------------------------------------------------------------

    /// Gives an answer to the model it belongs to and sends what follows; what the
    /// fields must show is left to [`Self::on_answer`].
    fn route(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        let asks = if request.0 >= INSTRUCTIONS_REQUESTS {
            self.instructions.on_answer(request, outcome);
            Vec::new()
        } else if request.0 >= NOTES_REQUESTS {
            self.memory.on_answer(request, outcome)
        } else if request.0 >= super::publication::REQUESTS {
            self.publication.answer(request, outcome);
            Vec::new()
        } else if request.0 >= super::ARTIFACT_REQUESTS {
            let mut asks = self.artifacts.answer(request, outcome);
            if self.screen == Some(Screen::Artifacts) {
                self.advance_artifact_shot(&mut asks);
            }
            asks
        } else {
            self.skills.on_answer(request, outcome)
        };
        self.emit_all(asks, cx);
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_note = self.memory.note().map(|note| note.fingerprint.clone());
        let was_saved = self.memory.saved().map(str::to_owned);
        self.route(request, outcome, cx);
        if self.screen == Some(Screen::Artifacts) {
            self.show_initial_destination(request, window, cx);
        }
        if self.screen == Some(Screen::Artifacts) && self.publication.sheet.is_none() {
            self.decode_diagram(window, cx);
        }
        if self.screen == Some(Screen::Artifacts)
            && let Some(export) = self.artifacts.export.take()
        {
            self.save_artifact(export, window, cx);
        }
        if request.0 >= INSTRUCTIONS_REQUESTS {
            if let Some(text) = self.instructions.take_fresh() {
                self.editor
                    .update(cx, |editor, cx| editor.set_value(text.clone(), window, cx));
                self.rendered
                    .update(cx, |rendered, cx| rendered.set_text(&text, cx));
            }
        } else if request.0 >= NOTES_REQUESTS {
            if let Some(note) = self.memory.note()
                && was_note.as_ref() != Some(&note.fingerprint)
            {
                let text = note.text.clone();
                self.rendered
                    .update(cx, |rendered, cx| rendered.set_text(&text, cx));
                if self.screen == Some(Screen::Memory) {
                    self.focus_main(window, cx);
                }
            }
            let saved = self.memory.saved().map(str::to_owned);
            if saved.is_some() && saved != was_saved {
                self.quick
                    .update(cx, |quick, cx| quick.set_value("", window, cx));
                if self.screen == Some(Screen::Memory) {
                    self.focus_main(window, cx);
                }
            }
        }
        cx.notify();
    }

    // --- Acting -------------------------------------------------------------------

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.publication.sheet.is_some() {
            self.dismiss_publication();
            self.focus_main(window, cx);
            return;
        }
        let stepped_back = match self.screen {
            Some(Screen::Skills) => self.skills.drop_preview(),
            Some(Screen::Memory) => self.memory.back(),
            Some(Screen::Artifacts) => self.artifacts.back(),
            _ => false,
        };
        if stepped_back {
            self.focus_main(window, cx);
        } else {
            self.hide(window, cx);
        }
    }

    fn move_by(&mut self, by: isize, cx: &mut Context<Self>) {
        let cursor = match self.screen {
            Some(Screen::Skills) => {
                self.skills.move_by(by);
                self.skills.cursor()
            }
            Some(Screen::Artifacts) => {
                self.artifacts.move_by(by);
                self.artifacts.cursor
            }
            Some(Screen::Memory) => {
                self.memory.move_by(by);
                self.memory.cursor()
            }
            _ => return,
        };
        self.list_scroll
            .scroll_to_item(cursor, gpui_kit::ScrollStrategy::Center);
        cx.notify();
    }

    fn enter(&mut self, cx: &mut Context<Self>) {
        let ask = match self.screen {
            Some(Screen::Skills) => match self.skills.face() {
                Face::Installed => self.skills.toggle(),
                Face::Catalog => self.skills.enter(),
            },
            Some(Screen::Memory) => self.memory.enter(),
            _ => None,
        };
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.skills.switch_face();
        let field = match self.skills.face() {
            Face::Installed => &self.filter,
            Face::Catalog => &self.search,
        };
        let text = field.read(cx).value().to_string();
        self.skills.set_text(&text);
        self.focus_main(window, cx);
    }

    fn toggle_skill(&mut self, cx: &mut Context<Self>) {
        let ask = self.skills.toggle();
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        let ask = self.skills.install();
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn quick_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.memory.start_capture();
        self.focus_main(window, cx);
    }

    fn save_quick(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.quick.read(cx).value().to_string();
        let ask = self.memory.capture(&text);
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn instructions_call(
        &mut self,
        act: impl FnOnce(&mut InstructionsModel) -> Option<PanelRequest>,
        cx: &mut Context<Self>,
    ) {
        let ask = act(&mut self.instructions);
        self.emit_all(ask, cx);
        cx.notify();
    }
}

impl Render for KnowledgeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render(self, window, cx)
    }
}

/// The card of a new window, with the subscription that takes its calls to the bridge.
pub fn attach(
    strings: &'static Strings,
    window: &mut Window,
    cx: &mut Context<crate::window::MainWindow>,
) -> (Entity<KnowledgeView>, Subscription) {
    let view = cx.new(|cx| KnowledgeView::new(strings, window, cx));
    let subscription = cx.subscribe_in(
        &view,
        window,
        |this, view, command: &KnowledgeCommand, window, cx| match command {
            KnowledgeCommand::Call(request) => this.send_knowledge(request.clone(), cx),
            KnowledgeCommand::OpenOutbox => {
                this.outbox()
                    .update(cx, |outbox, cx| outbox.show(window, cx));
            }
            KnowledgeCommand::Open(screen) => {
                let session = if *screen == Screen::Artifacts {
                    this.layout().focused().session.clone()
                } else {
                    this.front().composer.read(cx).session().cloned()
                };
                let folder = session
                    .as_ref()
                    .and_then(|id| this.sidebar().read(cx).folder_of(id))
                    .map(str::to_owned);
                let screen = *screen;
                view.update(cx, |view, cx| {
                    view.show(screen, session, folder, window, cx)
                });
            }
        },
    );
    (view, subscription)
}

impl crate::window::MainWindow {
    /// Passes a call of the screens to the bridge; one that cannot go is answered
    /// "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_knowledge(&mut self, request: PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            let view = self.knowledge.clone();
            cx.defer(move |cx| {
                view.update(cx, |view, cx| {
                    view.route(id, Err(ActionError::Unavailable), cx);
                    cx.notify();
                });
            });
        }
    }
}

// --- Drawing ------------------------------------------------------------------------

/// Width of the skills and memory card in a wide window and in a narrow one.
const PANEL_PX: (u16, u16) = (460, 380);
/// Least width of the editor's card.
const EDITOR_MIN_PX: u16 = 640;
/// Height of a two-line row.
const ROW_PX: u16 = 50;

fn problem_text(s: &super::strings::KnowledgeStrings, problem: &Problem) -> String {
    match problem {
        Problem::Refused(Refusal::Unsupported) => s.unsupported.to_owned(),
        Problem::Refused(Refusal::Changed) => s.changed.to_owned(),
        Problem::Refused(Refusal::Unavailable(words) | Refusal::Other(words)) => {
            if words.is_empty() {
                s.refused.to_owned()
            } else {
                words.clone()
            }
        }
        Problem::Failed(_) => s.failed.to_owned(),
    }
}

fn agent_name(s: &super::strings::KnowledgeStrings, agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Codex => s.codex,
        _ => s.claude,
    }
}

/// A one-line field in its well, its keys under [`SEARCH`].
fn search_field(t: &NavakTokens, state: &Entity<InputState>, busy: bool, s: &str) -> Div {
    div()
        .flex_none()
        .px(px_rems(frame::PAD_PX))
        .pt(px_rems(4))
        .child(
            div().key_context("KnowledgeSearch").child(
                crate::ui::field(t)
                    .child(crate::ui::icon(IconName::Search, 14, t.text.tertiary))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(state).appearance(false).small()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .min_w(px_rems(40))
                            .text_right()
                            .text_role(t.font.caption)
                            .text_color(t.text.tertiary)
                            .child(if busy { s.to_owned() } else { String::new() }),
                    ),
            ),
        )
}

/// The middle of a two-line row: the title and a quiet line under it.
fn two_lines(t: &NavakTokens, title: String, detail: String) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(px_rems(2))
        .child(
            div()
                .truncate()
                .text_role(t.font.body)
                .text_color(t.text.primary)
                .child(title),
        )
        .child(
            div()
                .truncate()
                .text_role(t.font.caption)
                .text_color(t.text.tertiary)
                .child(detail),
        )
}

/// The whole card; an empty element while it is closed.
pub fn render(
    this: &mut KnowledgeView,
    window: &mut Window,
    cx: &mut Context<KnowledgeView>,
) -> AnyElement {
    let Some(screen) = this.screen else {
        return div().id("knowledge-panel").into_any_element();
    };
    this.sync_diagram(window, cx);
    let t = *cx.tokens();
    let focused = this.focus_handle.contains_focused(window, cx);
    match screen {
        Screen::Artifacts if this.publication.sheet.is_some() => {
            this.signal_artifact_frame(window, cx);
            artifact_publication::render(this, &t, focused, window, cx)
        }
        Screen::Artifacts => artifact_panel::render(this, &t, focused, window, cx),
        Screen::Skills => render_skills(this, &t, focused, window, cx),
        Screen::Memory => render_memory(this, &t, focused, window, cx),
        Screen::Instructions => render_instructions(this, &t, focused, cx),
    }
}

fn card_width(window: &Window) -> u16 {
    frame::card_width(f32::from(window.viewport_size().width), PANEL_PX)
}

fn close_header(
    t: &NavakTokens,
    icon: IconName,
    title: &'static str,
    key: &str,
    cx: &mut Context<KnowledgeView>,
) -> Div {
    let close = cx.entity();
    frame::header(t, icon, title, key, "knowledge-close", move |window, cx| {
        close.update(cx, |this, cx| this.hide(window, cx));
    })
}

// --- Skills ---------------------------------------------------------------------------

fn render_skills(
    this: &mut KnowledgeView,
    t: &NavakTokens,
    focused: bool,
    window: &mut Window,
    cx: &mut Context<KnowledgeView>,
) -> AnyElement {
    let s = &this.strings.knowledge;
    let face = this.skills.face();
    let (to_installed, to_catalog) = (cx.entity(), cx.entity());
    let tabs = h_flex()
        .flex_none()
        .px(px_rems(frame::PAD_PX))
        .gap(px_rems(4))
        .child(
            frame::tab(
                t,
                "skills-tab-installed",
                s.skills_installed,
                face == Face::Installed,
            )
            .on_click(move |_, window, cx| {
                to_installed.update(cx, |this, cx| {
                    if this.skills.face() != Face::Installed {
                        this.tab(window, cx);
                    }
                });
            }),
        )
        .child(
            frame::tab(
                t,
                "skills-tab-catalog",
                s.skills_catalog,
                face == Face::Catalog,
            )
            .on_click(move |_, window, cx| {
                to_catalog.update(cx, |this, cx| {
                    if this.skills.face() != Face::Catalog {
                        this.tab(window, cx);
                    }
                });
            }),
        )
        .child(div().flex_1())
        .child(crate::ui::key(t, "Tab"));
    let field = match face {
        Face::Installed => &this.filter,
        Face::Catalog => &this.search,
    };
    let field = search_field(t, field, this.skills.busy(), s.loading);
    let mut notes = v_flex().flex_none().gap(px_rems(6)).pt(px_rems(8));
    if let Some(problem) = this.skills.problem() {
        notes = notes.child(frame::notice_row(
            t,
            "skills-problem",
            frame::Tone::Failure,
            problem_text(s, problem),
        ));
    }
    match this.skills.done() {
        Some(skills::Done::Switched) => {
            notes = notes.child(frame::notice_row(
                t,
                "skills-done",
                frame::Tone::Note,
                s.skills_switched,
            ));
        }
        Some(skills::Done::Installed(dir)) => {
            notes = notes.child(frame::notice_row(
                t,
                "skills-done",
                frame::Tone::Note,
                s.skills_installed_at.replace("{dir}", dir),
            ));
        }
        None => {}
    }
    if face == Face::Installed && !this.skills.problems().is_empty() {
        notes = notes.child(frame::notice_row(
            t,
            "skills-folders",
            frame::Tone::Attention,
            this.skills.problems().join(" · "),
        ));
    }
    let (middle, keys): (AnyElement, &str) = if let Some(pending) = this.skills.pending() {
        (skill_preview(this, t, pending.clone(), cx), s.preview_keys)
    } else {
        match face {
            Face::Installed => (installed_list(this, t, cx), s.skills_keys),
            Face::Catalog => (catalog_list(this, t, cx), s.catalog_keys),
        }
    };
    let keyed = div()
        .id("skills-main")
        .key_context(SKILLS_CONTEXT)
        .track_focus(&this.focus_handle)
        .on_action(cx.listener(|this, _: &KnowledgeClose, window, cx| this.close(window, cx)))
        .on_action(cx.listener(|this, _: &KnowledgeNext, _, cx| this.move_by(1, cx)))
        .on_action(cx.listener(|this, _: &KnowledgePrevious, _, cx| this.move_by(-1, cx)))
        .on_action(cx.listener(|this, _: &KnowledgeEnter, _, cx| this.enter(cx)))
        .on_action(cx.listener(|this, _: &KnowledgeTab, window, cx| this.tab(window, cx)))
        .on_action(cx.listener(|this, _: &SkillsToggle, _, cx| this.toggle_skill(cx)))
        .on_action(cx.listener(|this, _: &SkillsAgent, _, cx| {
            this.skills.cycle_agent();
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &SkillsScope, _, cx| {
            this.skills.cycle_scope();
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &SkillsAccept, _, cx| {
            this.skills.accept_risks();
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &SkillsInstall, _, cx| this.install(cx)))
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(tabs)
        .child(div().h(px_rems(8)))
        .child(field)
        .child(notes)
        .child(v_flex().flex_1().min_h_0().child(middle))
        .child(frame::key_bar(t, keys, &[]));
    let header = close_header(t, IconName::Bot, s.skills_title, "Ctrl+Alt+K", cx);
    let (outer, card) = frame::frame(
        t,
        "knowledge-panel",
        s.skills_title,
        card_width(window),
        focused,
        true,
    );
    outer
        .child(card.child(header).child(keyed))
        .into_any_element()
}

fn source_name(s: &super::strings::KnowledgeStrings, source: SkillSource) -> &'static str {
    match source {
        SkillSource::User | SkillSource::Synced | SkillSource::Admin => s.source_user,
        SkillSource::Project => s.source_project,
        SkillSource::Plugin => s.source_plugin,
        SkillSource::Other => s.source_other,
    }
}

fn installed_list(
    this: &KnowledgeView,
    t: &NavakTokens,
    cx: &mut Context<KnowledgeView>,
) -> AnyElement {
    let s = &this.strings.knowledge;
    if !this.skills.loaded() {
        return frame::middle(t, IconName::LoaderCircle, s.loading, "");
    }
    let count = this.skills.rows().len();
    if count == 0 {
        let title = if this.skills.problem().is_some() {
            ""
        } else {
            s.skills_none_match
        };
        return frame::middle(t, IconName::Bot, title, "");
    }
    let view = cx.entity();
    let tokens = *t;
    div()
        .id("skills-list")
        .flex_1()
        .min_h_0()
        .pt(px_rems(6))
        .child(
            uniform_list("skills-rows", count, move |range: Range<usize>, _, cx| {
                let this = view.read(cx);
                let s = &this.strings.knowledge;
                let rows = this.skills.rows();
                let cursor = this.skills.cursor();
                range
                    .filter_map(|at| rows.get(at).map(|skill| (at, *skill)))
                    .map(|(at, skill)| {
                        let on = SkillsModel::is_on(skill);
                        let detail = format!(
                            "{} · {} · {}",
                            agent_name(s, skill.agent),
                            source_name(s, skill.source),
                            skill.description
                        );
                        let pick = view.clone();
                        div().h(px_rems(ROW_PX)).pb(px_rems(2)).child(
                            frame::row_frame(&tokens, ("skills-row", at), at == cursor)
                                .h_full()
                                .child(crate::agent_mark::mark(&tokens, skill.agent))
                                .child(two_lines(&tokens, skill.name.clone(), detail))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_role(tokens.font.caption)
                                        .text_color(if on {
                                            tokens.text.secondary
                                        } else {
                                            tokens.text.faint
                                        })
                                        .child(if on { s.state_on } else { s.state_off }),
                                )
                                .on_click(move |_, _, cx| {
                                    pick.update(cx, |this, cx| {
                                        this.skills.select(at);
                                        cx.notify();
                                    });
                                }),
                        )
                    })
                    .collect()
            })
            .track_scroll(&this.list_scroll)
            .size_full(),
        )
        .into_any_element()
}

fn catalog_list(
    this: &KnowledgeView,
    t: &NavakTokens,
    cx: &mut Context<KnowledgeView>,
) -> AnyElement {
    let s = &this.strings.knowledge;
    let Some(entries) = this.skills.entries() else {
        return if this.skills.busy() {
            frame::middle(t, IconName::LoaderCircle, s.loading, "")
        } else {
            frame::middle(t, IconName::Search, s.skills_catalog_hint, "")
        };
    };
    if entries.is_empty() {
        return frame::middle(t, IconName::Search, s.skills_catalog_empty, "");
    }
    let count = entries.len();
    let view = cx.entity();
    let tokens = *t;
    div()
        .id("skills-catalog")
        .flex_1()
        .min_h_0()
        .pt(px_rems(6))
        .child(
            uniform_list(
                "skills-catalog-rows",
                count,
                move |range: Range<usize>, _, cx| {
                    let this = view.read(cx);
                    let s = &this.strings.knowledge;
                    let entries = this.skills.entries().unwrap_or_default();
                    let cursor = this.skills.cursor();
                    range
                        .filter_map(|at| entries.get(at).map(|entry| (at, entry)))
                        .map(|(at, entry)| {
                            let detail = format!(
                                "{} · {}",
                                entry.repo,
                                s.skills_installs
                                    .replace("{count}", &entry.installs.to_string())
                            );
                            let pick = view.clone();
                            div().h(px_rems(ROW_PX)).pb(px_rems(2)).child(
                                frame::row_frame(&tokens, ("skills-entry", at), at == cursor)
                                    .h_full()
                                    .child(two_lines(&tokens, entry.name.clone(), detail))
                                    .on_click(move |_, _, cx| {
                                        pick.update(cx, |this, cx| {
                                            this.skills.select(at);
                                            this.enter(cx);
                                        });
                                    }),
                            )
                        })
                        .collect()
                },
            )
            .track_scroll(&this.list_scroll)
            .size_full(),
        )
        .into_any_element()
}

fn risk_tone(risk: SkillRisk) -> frame::Tone {
    match risk {
        SkillRisk::High => frame::Tone::Failure,
        SkillRisk::Medium => frame::Tone::Attention,
        _ => frame::Tone::Note,
    }
}

fn skill_preview(
    this: &KnowledgeView,
    t: &NavakTokens,
    pending: skills::Pending,
    cx: &mut Context<KnowledgeView>,
) -> AnyElement {
    let s = &this.strings.knowledge;
    let preview = &pending.preview;
    let short_commit: String = preview.commit.chars().take(10).collect();
    let mut body = frame::scroll_body("skills-preview")
        .gap(px_rems(8))
        .pt(px_rems(6))
        .child(
            v_flex()
                .px(px_rems(frame::PAD_PX))
                .gap(px_rems(2))
                .child(frame::body(t, preview.name.clone()))
                .child(frame::quiet(t, preview.description.clone()))
                .child(frame::quiet(
                    t,
                    format!(
                        "{}/{} · {}",
                        preview.repo,
                        preview.path,
                        s.preview_commit.replace("{commit}", &short_commit)
                    ),
                )),
        )
        .child(frame::notice_row(
            t,
            "skills-preview-caption",
            frame::Tone::Attention,
            s.preview_caption,
        ));
    if !preview.replaces.is_empty() {
        body = body.child(frame::notice_row(
            t,
            "skills-preview-replaces",
            frame::Tone::Attention,
            s.preview_replaces
                .replace("{dirs}", &preview.replaces.join(", ")),
        ));
    }
    body = body.child(frame::caption_row(t, s.preview_findings));
    if preview.findings.is_empty() {
        body = body.child(
            div()
                .px(px_rems(frame::PAD_PX))
                .child(frame::quiet(t, s.preview_clean)),
        );
    }
    for (at, finding) in preview.findings.iter().enumerate() {
        let place = match finding.line {
            Some(line) => format!("{}:{line}", finding.file),
            None => finding.file.clone(),
        };
        let mut text = format!("{} — {place}", finding.message);
        if let Some(excerpt) = &finding.excerpt {
            text.push_str(&format!("\n{excerpt}"));
        }
        body = body.child(
            frame::notice(t, risk_tone(finding.severity), text)
                .id(("skills-finding", at))
                .mx(px_rems(frame::PAD_PX)),
        );
    }
    body = body.child(frame::caption_row(t, s.preview_files));
    for (at, file) in preview.files.iter().enumerate() {
        let content: SharedString = if file.binary {
            s.preview_binary.into()
        } else if file.text_omitted {
            file.sha256.as_deref().map_or_else(
                || s.preview_omitted.into(),
                |hash| format!("{}\nSHA-256 {hash}", s.preview_omitted).into(),
            )
        } else {
            file.text.clone().unwrap_or_default().into()
        };
        body = body.child(
            v_flex()
                .id(("skills-file", at))
                .mx(px_rems(frame::PAD_PX))
                .gap(px_rems(4))
                .child(frame::quiet(t, format!("{} · {} B", file.path, file.size)))
                .child(
                    div()
                        .p(px_rems(8))
                        .rounded(t.radius.md)
                        .bg(t.surface.well)
                        .border_1()
                        .border_color(t.border.hairline)
                        .font_family(mono_font())
                        .text_role(t.font.caption)
                        .text_color(t.text.secondary)
                        .child(content),
                ),
        );
    }
    let ready = pending.ready(this.skills.cwd());
    let scope = match pending.scope {
        SkillScope::User => s.scope_user,
        SkillScope::Project => s.scope_project,
    };
    let target = s
        .preview_target
        .replace("{agent}", agent_name(s, pending.agent))
        .replace("{scope}", scope);
    let mut foot = v_flex()
        .flex_none()
        .px(px_rems(frame::PAD_PX))
        .pt(px_rems(8))
        .pb(px_rems(10))
        .gap(px_rems(8));
    if preview.needs_risk_consent {
        let accept = cx.entity();
        foot = foot
            .child(frame::notice(
                t,
                frame::Tone::Failure,
                s.preview_needs_consent,
            ))
            .child(
                frame::chip(
                    t,
                    "skills-accept",
                    if pending.accepted {
                        s.preview_accepted
                    } else {
                        s.preview_accept
                    }
                    .to_owned(),
                    pending.accepted,
                )
                .child(crate::ui::key(t, "Alt+A"))
                .on_click(move |_, _, cx| {
                    accept.update(cx, |this, cx| {
                        this.skills.accept_risks();
                        cx.notify();
                    });
                }),
            );
    }
    let (agent, place, install, back) = (cx.entity(), cx.entity(), cx.entity(), cx.entity());
    foot = foot
        .child(
            h_flex()
                .gap(px_rems(6))
                .child(
                    frame::chip(
                        t,
                        "skills-agent",
                        agent_name(s, pending.agent).to_owned(),
                        true,
                    )
                    .child(crate::ui::key(t, "Alt+G"))
                    .on_click(move |_, _, cx| {
                        agent.update(cx, |this, cx| {
                            this.skills.cycle_agent();
                            cx.notify();
                        });
                    }),
                )
                .child(
                    frame::chip(t, "skills-scope", scope.to_owned(), true)
                        .child(crate::ui::key(t, "Alt+P"))
                        .on_click(move |_, _, cx| {
                            place.update(cx, |this, cx| {
                                this.skills.cycle_scope();
                                cx.notify();
                            });
                        }),
                ),
        )
        .child(frame::quiet(t, target))
        .child(
            h_flex()
                .gap(px_rems(8))
                .child(frame::key_button(
                    t,
                    "skills-install",
                    ActionKind::Primary,
                    s.install,
                    Some("Ctrl+Enter"),
                    ready && !this.skills.busy(),
                    move |_, cx| install.update(cx, |this, cx| this.install(cx)),
                ))
                .child(frame::key_button(
                    t,
                    "skills-back",
                    ActionKind::Quiet,
                    s.back,
                    Some("Esc"),
                    true,
                    move |window, cx| back.update(cx, |this, cx| this.close(window, cx)),
                )),
        );
    v_flex()
        .flex_1()
        .min_h_0()
        .child(body)
        .child(crate::ui::divider(t))
        .child(foot)
        .into_any_element()
}

// --- Memory ---------------------------------------------------------------------------

fn render_memory(
    this: &mut KnowledgeView,
    t: &NavakTokens,
    focused: bool,
    window: &mut Window,
    cx: &mut Context<KnowledgeView>,
) -> AnyElement {
    let s = &this.strings.knowledge;
    let face = this.memory.face();
    let mut notes = v_flex().flex_none().gap(px_rems(6)).pt(px_rems(8));
    if let Some(problem) = this.memory.problem() {
        let tone = match problem {
            Problem::Refused(Refusal::Unavailable(_)) => frame::Tone::Attention,
            _ => frame::Tone::Failure,
        };
        notes = notes.child(frame::notice_row(
            t,
            "memory-problem",
            tone,
            problem_text(s, problem),
        ));
    }
    if let Some(path) = this.memory.saved() {
        notes = notes.child(frame::notice_row(
            t,
            "memory-saved",
            frame::Tone::Note,
            s.memory_saved.replace("{path}", path),
        ));
    }
    let (middle, keys): (AnyElement, &str) = match face {
        memory::Face::List => (notes_list(this, t, cx), s.memory_keys),
        memory::Face::Note => (note_view(this, t), s.note_keys),
        memory::Face::Capture => (quick_form(this, t, cx), s.quick_keys),
    };
    let quick = cx.entity();
    let actions = (face == memory::Face::List).then(|| {
        h_flex()
            .flex_none()
            .px(px_rems(frame::PAD_PX))
            .pt(px_rems(8))
            .child(frame::key_button(
                t,
                "memory-quick",
                ActionKind::Quiet,
                s.memory_quick,
                Some("Alt+N"),
                true,
                move |window, cx| quick.update(cx, |this, cx| this.quick_note(window, cx)),
            ))
    });
    let keyed = div()
        .id("memory-main")
        .key_context(MEMORY_CONTEXT)
        .track_focus(&this.focus_handle)
        .on_action(cx.listener(|this, _: &KnowledgeClose, window, cx| this.close(window, cx)))
        .on_action(cx.listener(|this, _: &KnowledgeNext, _, cx| this.move_by(1, cx)))
        .on_action(cx.listener(|this, _: &KnowledgePrevious, _, cx| this.move_by(-1, cx)))
        .on_action(cx.listener(|this, _: &KnowledgeEnter, _, cx| this.enter(cx)))
        .on_action(cx.listener(|this, _: &MemoryQuickNote, window, cx| {
            this.quick_note(window, cx);
        }))
        .on_action(cx.listener(|this, _: &MemorySave, window, cx| this.save_quick(window, cx)))
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .when(face == memory::Face::List, |main| {
            main.child(search_field(
                t,
                &this.notes_search,
                this.memory.busy(),
                s.loading,
            ))
        })
        .children(actions)
        .child(notes)
        .child(v_flex().flex_1().min_h_0().child(middle))
        .child(frame::key_bar(t, keys, &["Alt+N"]));
    let header = close_header(t, IconName::Inbox, s.memory_title, "Ctrl+Alt+N", cx);
    let (outer, card) = frame::frame(
        t,
        "knowledge-panel",
        s.memory_title,
        card_width(window),
        focused,
        true,
    );
    outer
        .child(card.child(header).child(keyed))
        .into_any_element()
}

fn notes_list(
    this: &KnowledgeView,
    t: &NavakTokens,
    cx: &mut Context<KnowledgeView>,
) -> AnyElement {
    let s = &this.strings.knowledge;
    let Some(rows) = this.memory.rows() else {
        return if this.memory.problem().is_some() {
            div().into_any_element()
        } else {
            frame::middle(t, IconName::LoaderCircle, s.loading, "")
        };
    };
    if rows.is_empty() {
        return frame::middle(t, IconName::Inbox, s.memory_empty, "");
    }
    let caption = match this.memory.searched() {
        Some(query) => s
            .memory_hits
            .replace("{count}", &rows.len().to_string())
            .replace("{query}", query),
        None => s
            .memory_count
            .replace("{count}", &this.memory.total().to_string()),
    };
    let count = rows.len();
    let view = cx.entity();
    let tokens = *t;
    v_flex()
        .flex_1()
        .min_h_0()
        .child(frame::caption_row(t, caption))
        .child(
            div().id("memory-list").flex_1().min_h_0().child(
                uniform_list("memory-rows", count, move |range: Range<usize>, _, cx| {
                    let this = view.read(cx);
                    let rows = this.memory.rows().unwrap_or_default();
                    let cursor = this.memory.cursor();
                    range
                        .filter_map(|at| rows.get(at).map(|row| (at, row)))
                        .map(|(at, row): (usize, &memory::Row)| {
                            let pick = view.clone();
                            let detail = if row.detail.is_empty() {
                                row.path.clone()
                            } else {
                                row.detail.clone()
                            };
                            div().h(px_rems(ROW_PX)).pb(px_rems(2)).child(
                                frame::row_frame(&tokens, ("memory-row", at), at == cursor)
                                    .h_full()
                                    .child(two_lines(&tokens, row.title.clone(), detail))
                                    .on_click(move |_, _, cx| {
                                        pick.update(cx, |this, cx| {
                                            this.memory.select(at);
                                            this.enter(cx);
                                        });
                                    }),
                            )
                        })
                        .collect()
                })
                .track_scroll(&this.list_scroll)
                .size_full(),
            ),
        )
        .into_any_element()
}

fn note_view(this: &KnowledgeView, t: &NavakTokens) -> AnyElement {
    let Some(note) = this.memory.note() else {
        return div().into_any_element();
    };
    let mut detail = note.path.clone();
    if !note.tags.is_empty() {
        detail.push_str(" · #");
        detail.push_str(&note.tags.join(" #"));
    }
    frame::scroll_body("memory-note")
        .px(px_rems(frame::PAD_PX))
        .pt(px_rems(8))
        .gap(px_rems(8))
        .child(
            v_flex()
                .gap(px_rems(2))
                .child(
                    div()
                        .text_role(t.font.strong)
                        .text_color(t.text.primary)
                        .child(note.title.clone()),
                )
                .child(frame::quiet(t, detail)),
        )
        .child(crate::ui::divider(t))
        .child(
            TextView::new(&this.rendered)
                .text_size(px_rems(14))
                .line_height(px_rems(21))
                .text_color(t.text.primary),
        )
        .into_any_element()
}

fn quick_form(
    this: &KnowledgeView,
    t: &NavakTokens,
    cx: &mut Context<KnowledgeView>,
) -> AnyElement {
    let s = &this.strings.knowledge;
    let (save, back) = (cx.entity(), cx.entity());
    v_flex()
        .px(px_rems(frame::PAD_PX))
        .pt(px_rems(4))
        .gap(px_rems(8))
        .child(frame::quiet(
            t,
            if this.memory.session().is_some() {
                s.memory_quick_session
            } else {
                s.memory_quick_plain
            },
        ))
        .child(
            div()
                .key_context("KnowledgeText")
                .rounded(t.radius.md)
                .border_1()
                .border_color(t.border.control)
                .bg(t.surface.well)
                .child(
                    Textarea::new(&this.quick)
                        .appearance(false)
                        .px(t.space.sm)
                        .py(t.space.xs)
                        .text_role(t.font.body),
                ),
        )
        .child(
            h_flex()
                .gap(px_rems(8))
                .child(frame::key_button(
                    t,
                    "memory-save",
                    ActionKind::Primary,
                    s.memory_save,
                    Some("Ctrl+Enter"),
                    !this.memory.busy(),
                    move |window, cx| save.update(cx, |this, cx| this.save_quick(window, cx)),
                ))
                .child(frame::key_button(
                    t,
                    "memory-back",
                    ActionKind::Quiet,
                    s.back,
                    Some("Esc"),
                    true,
                    move |window, cx| back.update(cx, |this, cx| this.close(window, cx)),
                )),
        )
        .into_any_element()
}

// --- Instructions ---------------------------------------------------------------------

fn render_instructions(
    this: &mut KnowledgeView,
    t: &NavakTokens,
    focused: bool,
    cx: &mut Context<KnowledgeView>,
) -> AnyElement {
    let s = &this.strings.knowledge;
    let model = &this.instructions;
    let file = model.file();
    let place = model.place();
    let (claude, agents, project, global) = (cx.entity(), cx.entity(), cx.entity(), cx.entity());
    let switch_file = move |want: InstructionsFile, view: Entity<KnowledgeView>| {
        move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
            view.update(cx, |this, cx| {
                if this.instructions.file() != want {
                    this.instructions_call(InstructionsModel::switch_file, cx);
                }
            });
        }
    };
    let switch_place = move |want: Place, view: Entity<KnowledgeView>| {
        move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
            view.update(cx, |this, cx| {
                if this.instructions.place() != want {
                    this.instructions_call(InstructionsModel::switch_place, cx);
                }
            });
        }
    };
    let tabs = h_flex()
        .flex_none()
        .px(px_rems(frame::PAD_PX))
        .gap(px_rems(4))
        .items_center()
        .child(
            frame::tab(
                t,
                "instructions-claude",
                "CLAUDE.md",
                file == InstructionsFile::ClaudeMd,
            )
            .on_click(switch_file(InstructionsFile::ClaudeMd, claude)),
        )
        .child(
            frame::tab(
                t,
                "instructions-agents",
                "AGENTS.md",
                file == InstructionsFile::AgentsMd,
            )
            .on_click(switch_file(InstructionsFile::AgentsMd, agents)),
        )
        .child(crate::ui::key(t, "Alt+F"))
        .child(div().w(px_rems(12)))
        .when(model.has_session(), |row| {
            row.child(
                frame::tab(
                    t,
                    "instructions-project",
                    s.place_project,
                    place == Place::Project,
                )
                .on_click(switch_place(Place::Project, project)),
            )
        })
        .child(
            frame::tab(
                t,
                "instructions-global",
                s.place_global,
                place == Place::Global,
            )
            .on_click(switch_place(Place::Global, global)),
        )
        .child(crate::ui::key(t, "Alt+G"))
        .child(div().flex_1())
        .when(model.dirty(), |row| {
            row.child(
                div()
                    .flex_none()
                    .text_role(t.font.caption)
                    .text_color(t.attention.text)
                    .child(s.unsaved),
            )
        });
    let mut notes = v_flex().flex_none().gap(px_rems(6)).pt(px_rems(8));
    if model.loaded() {
        notes = notes.child(
            div()
                .px(px_rems(frame::PAD_PX))
                .child(frame::quiet(t, model.path().to_owned())),
        );
        if !model.exists() {
            notes = notes.child(frame::notice_row(
                t,
                "instructions-missing",
                frame::Tone::Note,
                s.missing,
            ));
        }
    }
    if let Some(problem) = model.problem() {
        notes = notes.child(frame::notice_row(
            t,
            "instructions-problem",
            frame::Tone::Failure,
            problem_text(s, problem),
        ));
    }
    match model.notice() {
        Some(Notice::Saved(Some(backup))) => {
            notes = notes.child(frame::notice_row(
                t,
                "instructions-notice",
                frame::Tone::Note,
                s.saved_backup.replace("{backup}", backup),
            ));
        }
        Some(Notice::Saved(None)) => {
            notes = notes.child(frame::notice_row(
                t,
                "instructions-notice",
                frame::Tone::Note,
                s.saved,
            ));
        }
        Some(Notice::Unsaved) => {
            notes = notes.child(frame::notice_row(
                t,
                "instructions-notice",
                frame::Tone::Attention,
                s.leave_unsaved,
            ));
        }
        Some(Notice::NoSession) => {
            notes = notes.child(frame::notice_row(
                t,
                "instructions-notice",
                frame::Tone::Note,
                s.no_session,
            ));
        }
        None => {}
    }
    let editor = v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .gap(px_rems(4))
        .child(frame::section(t, s.editor))
        .child(
            div()
                .id("instructions-editor")
                .key_context("KnowledgeText")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .rounded(t.radius.md)
                .border_1()
                .border_color(t.border.control)
                .bg(t.surface.well)
                .child(
                    Textarea::new(&this.editor)
                        .appearance(false)
                        .px(t.space.sm)
                        .py(t.space.xs)
                        .font_family(mono_font())
                        .text_role(t.font.caption),
                ),
        );
    let preview = v_flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .gap(px_rems(4))
        .child(frame::section(t, s.preview))
        .child(
            div()
                .id("instructions-preview")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px_rems(10))
                .py(px_rems(6))
                .rounded(t.radius.md)
                .border_1()
                .border_color(t.border.hairline)
                .child(
                    TextView::new(&this.rendered)
                        .text_size(px_rems(14))
                        .line_height(px_rems(21))
                        .text_color(t.text.primary),
                ),
        );
    let (save, reload) = (cx.entity(), cx.entity());
    let can_save = model.loaded() && !model.busy() && (model.dirty() || !model.exists());
    let buttons = h_flex()
        .flex_none()
        .px(px_rems(frame::PAD_PX))
        .pt(px_rems(10))
        .pb(px_rems(10))
        .gap(px_rems(8))
        .child(frame::key_button(
            t,
            "instructions-save",
            ActionKind::Primary,
            s.save,
            Some("Ctrl+S"),
            can_save,
            move |_, cx| {
                save.update(cx, |this, cx| {
                    this.instructions_call(InstructionsModel::save, cx);
                });
            },
        ))
        .child(frame::key_button(
            t,
            "instructions-reload",
            ActionKind::Quiet,
            s.reload,
            Some("Ctrl+R"),
            !model.busy(),
            move |_, cx| {
                reload.update(cx, |this, cx| {
                    this.instructions_call(InstructionsModel::reload, cx);
                });
            },
        ));
    let keyed = div()
        .id("instructions-main")
        .key_context(INSTRUCTIONS_CONTEXT)
        .track_focus(&this.focus_handle)
        .on_action(cx.listener(|this, _: &KnowledgeClose, window, cx| this.close(window, cx)))
        .on_action(cx.listener(|this, _: &InstructionsSave, _, cx| {
            this.instructions_call(InstructionsModel::save, cx);
        }))
        .on_action(cx.listener(|this, _: &InstructionsReload, _, cx| {
            this.instructions_call(InstructionsModel::reload, cx);
        }))
        .on_action(cx.listener(|this, _: &InstructionsSwitchFile, _, cx| {
            this.instructions_call(InstructionsModel::switch_file, cx);
        }))
        .on_action(cx.listener(|this, _: &InstructionsSwitchPlace, _, cx| {
            this.instructions_call(InstructionsModel::switch_place, cx);
        }))
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(tabs)
        .child(notes)
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .px(px_rems(frame::PAD_PX))
                .pt(px_rems(8))
                .gap(px_rems(12))
                .items_stretch()
                .child(editor)
                .child(preview),
        )
        .child(buttons)
        .child(frame::key_bar(
            t,
            s.instructions_keys,
            &["Ctrl+S", "Ctrl+R", "Alt+F", "Alt+G"],
        ));
    let header = close_header(
        t,
        IconName::FileText,
        s.instructions_title,
        "Ctrl+Alt+I",
        cx,
    );
    let (outer, card) = frame::frame_wide(
        t,
        "knowledge-panel",
        s.instructions_title,
        EDITOR_MIN_PX,
        focused,
    );
    outer
        .child(card.child(header).child(keyed))
        .into_any_element()
}
