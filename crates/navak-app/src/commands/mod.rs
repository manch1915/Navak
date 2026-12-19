//! The command registry: every action the window declares with
//! `gpui_kit::actions!`, either as a command of the palette ([`COMMANDS`])
//! or as a service action that only makes sense under its own key
//! ([`SERVICE`]: the cursor of a list, the buttons of a confirmation).
//!
//! A command carries its group, the condition under which the palette
//! offers it ([`When`]) and where the palette sends it ([`Target`]); its
//! names and search words in both languages are in [`strings`]. The test
//! of this module reads the sources of the window and fails when an
//! action is declared that is in neither list.
//!
//! [`keymap`] gathers the bindings of every module: the palette's key
//! hints, the keys screen and `docs/KEYS.md` read the same table.

pub mod keymap;
pub mod model;
pub mod strings;
pub mod usage;

use gpui_kit::Action;

use crate::i18n::Strings;

gpui_kit::actions!(
    palette,
    [
        /// Opens the command palette, or closes it.
        OpenPalette,
        /// Shows the table of keys, or closes it.
        ShowKeys,
        /// Closes the table of keys.
        CloseKeys,
        /// Moves focus to the status bar.
        FocusStatusBar,
        /// Stop browser operations across all connected hosts.
        StopBrowser,
        /// Scrolls the keys screen up a row.
        KeysPrevious,
        /// Scrolls the keys screen down a row.
        KeysNext,
    ]
);

/// Key context of the palette's frame.
pub const PALETTE_CONTEXT: &str = "Palette";
/// Key context of the keys screen.
pub const KEYS_CONTEXT: &str = "KeysScreen";
/// Key context of the status bar while it holds focus.
pub const STATUS_CONTEXT: &str = "StatusBar";

/// What a command is about; the palette shows a group per value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    /// Something done to the selected session.
    Session,
    /// Moving focus and the selection.
    Navigation,
    /// What the window shows: grouping, archive, panels, keys.
    View,
    /// The open session's feed.
    Feed,
    /// The message field, its queue and switches.
    Field,
    /// The highlighted row of the right-hand panel.
    Panel,
    /// Commands from locally installed packages.
    Plugins,
}

impl Group {
    /// Every group, in the order the palette shows them with no query.
    pub const ALL: [Group; 7] = [
        Group::Session,
        Group::Navigation,
        Group::View,
        Group::Feed,
        Group::Field,
        Group::Panel,
        Group::Plugins,
    ];

    /// Position in [`Self::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }
}

/// When the palette offers a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// Always.
    Always,
    /// A session is selected in the panel.
    Selected,
    /// A session is open: its feed and field show.
    Open,
    /// This tab of the right-hand panel is visible.
    SideTab(crate::side_panel::Tab),
    /// At least this many panes stand side by side.
    Panes(usize),
}

/// Where the window sends a command chosen in the palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Wherever focus was before the palette opened: the window's own
    /// commands, whose handlers sit on the window's root.
    Focused,
    /// The session panel's node, focus staying where it was: the panel's
    /// own commands.
    Sidebar,
    /// Focus into the feed first, then the feed's node.
    Feed,
    /// Focus into the message field first, then the field.
    Field,
    /// Focus into the right-hand panel first, then the panel.
    SidePanel,
}

/// What the window knows when the palette opens: the conditions of
/// [`When`] are read from it, without GPUI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Situation {
    /// A session is selected in the panel.
    pub selected: bool,
    /// A session is open.
    pub open: bool,
    /// The visible tab of the right-hand panel.
    pub side_tab: Option<crate::side_panel::Tab>,
    /// Panes standing side by side.
    pub panes: usize,
}

impl Situation {
    /// Whether `when` holds.
    pub fn allows(&self, when: When) -> bool {
        match when {
            When::Always => true,
            When::Selected => self.selected,
            When::Open => self.open,
            When::SideTab(tab) => self.side_tab == Some(tab),
            When::Panes(n) => self.panes >= n,
        }
    }
}

/// One action type, as the registry knows it without an instance.
#[derive(Clone, Copy)]
pub struct ActionType {
    name: fn() -> &'static str,
    make: fn() -> Box<dyn Action>,
}

impl ActionType {
    /// The action's name, `namespace::Name`.
    pub fn name(&self) -> &'static str {
        (self.name)()
    }

    /// A new instance of the action.
    pub fn make(&self) -> Box<dyn Action> {
        (self.make)()
    }
}

impl std::fmt::Debug for ActionType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

fn make<A: Action + Default>() -> Box<dyn Action> {
    Box::new(A::default())
}

const fn of<A: Action + Default>() -> ActionType {
    ActionType {
        name: A::name_for_type,
        make: make::<A>,
    }
}

/// A command of the palette.
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    /// The action it runs.
    pub action: ActionType,
    /// Its group.
    pub group: Group,
    /// When the palette offers it.
    pub when: When,
    /// Where it is sent.
    pub target: Target,
}

impl Spec {
    /// The command's id: its action's name.
    pub fn id(&self) -> &'static str {
        self.action.name()
    }
}

const fn spec<A: Action + Default>(group: Group, when: When, target: Target) -> Spec {
    Spec {
        action: of::<A>(),
        group,
        when,
        target,
    }
}

use crate::composer_view as composer;
use crate::feed_view as feed;
use crate::queue_view as queue;
use crate::side_panel::Tab::{Browser, Mcp, Resources};
use crate::side_panel::view as panel;
use crate::sidebar::{self, session_actions};
use crate::switches_view as switches;
use Group::{Feed, Field, Navigation, Panel, Session, View};
use Target::{Focused, Sidebar};
use When::{Always, Open, Selected, SideTab};

/// Every command of the palette, in the order shown within a group.
pub const COMMANDS: &[Spec] = &[
    spec::<session_actions::TogglePin>(Session, Selected, Sidebar),
    spec::<session_actions::RenameSession>(Session, Selected, Sidebar),
    spec::<session_actions::ToggleArchive>(Session, Selected, Sidebar),
    spec::<session_actions::MarkSessionRead>(Session, Selected, Sidebar),
    spec::<session_actions::OpenSessionMenu>(Session, Selected, Sidebar),
    spec::<session_actions::UndoArchive>(Session, Always, Sidebar),
    spec::<sidebar::NextWaitingSession>(Navigation, Always, Focused),
    spec::<sidebar::FocusSearch>(Navigation, Always, Focused),
    spec::<feed::FocusFeed>(Navigation, Always, Focused),
    spec::<composer::FocusPreviousRegion>(Navigation, Always, Focused),
    spec::<StopBrowser>(View, Always, Focused),
    spec::<FocusStatusBar>(Navigation, Always, Focused),
    spec::<crate::requests_view::FocusRequest>(Navigation, Always, Focused),
    spec::<sidebar::SelectNextSession>(Navigation, Always, Focused),
    spec::<sidebar::SelectPreviousSession>(Navigation, Always, Focused),
    spec::<sidebar::SelectFirstSession>(Navigation, Always, Focused),
    spec::<sidebar::SelectLastSession>(Navigation, Always, Focused),
    spec::<crate::new_session::view::StartNewSession>(View, Always, Focused),
    spec::<session_actions::ToggleGrouping>(View, Always, Sidebar),
    spec::<session_actions::ToggleArchiveView>(View, Always, Sidebar),
    spec::<session_actions::ToggleHiddenFolders>(View, Always, Sidebar),
    spec::<panel::TogglePanel>(View, Always, Focused),
    spec::<panel::ShowMcpPanel>(View, Always, Focused),
    spec::<panel::ShowResourcesPanel>(View, Always, Focused),
    spec::<panel::ShowBrowserPanel>(View, Always, Focused),
    spec::<crate::changes_view::ShowChanges>(View, Always, Focused),
    spec::<crate::changes_view::ShowGitPanel>(View, Always, Focused),
    spec::<crate::changes_view::RemoveWorktree>(Session, Open, Focused),
    spec::<crate::review::view::CheckWithTwoAgents>(Session, Open, Focused),
    spec::<crate::review::view::CancelCheck>(Session, Open, Focused),
    spec::<crate::files_view::ShowFiles>(View, Always, Focused),
    spec::<crate::terminal_view::ShowTerminal>(View, Always, Focused),
    spec::<crate::outbox::view::ShowOutbox>(View, Always, Focused),
    spec::<crate::schedule::view::ShowSchedule>(View, Always, Focused),
    spec::<crate::history_search::view::ShowHistorySearch>(View, Always, Focused),
    spec::<crate::history_search::view::RebuildSearchIndex>(View, Always, Focused),
    spec::<crate::limits::view::ShowLimits>(View, Always, Focused),
    spec::<crate::rules::view::ShowRules>(View, Always, Focused),
    spec::<crate::knowledge::view::ShowSkills>(View, Always, Focused),
    spec::<crate::knowledge::view::ShowArtifacts>(View, Always, Focused),
    spec::<crate::knowledge::view::ShowMemory>(View, Always, Focused),
    spec::<crate::knowledge::view::ShowInstructions>(View, Always, Focused),
    spec::<crate::replies::view::ShowReplies>(View, Always, Focused),
    spec::<crate::replies::view::ShowSessionReplies>(Session, Open, Focused),
    spec::<crate::changes_view::GhViewPr>(Session, Open, Focused),
    spec::<crate::changes_view::GhCreatePr>(Session, Open, Focused),
    spec::<crate::changes_view::GhPush>(Session, Open, Focused),
    spec::<crate::compat::view::CheckCompat>(View, Always, Focused),
    spec::<crate::terminal_view::NewTerminal>(View, Open, Focused),
    spec::<crate::terminal_view::CloseTerminal>(View, Open, Focused),
    spec::<crate::handoff::view::HandOff>(Session, Open, Focused),
    spec::<crate::handoff::view::OpenHandoffSource>(Session, Open, Focused),
    spec::<crate::tasks_view::ToggleTasks>(View, Open, Focused),
    spec::<ShowKeys>(View, Always, Focused),
    spec::<crate::split::OpenBeside>(View, Selected, Focused),
    spec::<crate::split::FocusPane1>(View, When::Panes(2), Focused),
    spec::<crate::split::FocusPane2>(View, When::Panes(2), Focused),
    spec::<crate::split::FocusPane3>(View, When::Panes(3), Focused),
    spec::<crate::split::FocusPane4>(View, When::Panes(4), Focused),
    spec::<crate::split::SwapPanes>(View, When::Panes(2), Focused),
    spec::<crate::split::ClosePane>(View, When::Panes(2), Focused),
    spec::<crate::split::LeaveSplit>(View, When::Panes(2), Focused),
    spec::<crate::look::ThemeDark>(View, Always, Focused),
    spec::<crate::look::ThemeLight>(View, Always, Focused),
    spec::<crate::look::ThemeSystem>(View, Always, Focused),
    spec::<crate::look::AccentIris>(View, Always, Focused),
    spec::<crate::look::AccentTeal>(View, Always, Focused),
    spec::<crate::look::AccentViolet>(View, Always, Focused),
    spec::<crate::look::AccentGreen>(View, Always, Focused),
    spec::<crate::look::AccentRose>(View, Always, Focused),
    spec::<crate::look::AccentSystem>(View, Always, Focused),
    spec::<crate::look::TintGraphite>(View, Always, Focused),
    spec::<crate::look::TintNeutral>(View, Always, Focused),
    spec::<crate::look::TintWarm>(View, Always, Focused),
    spec::<crate::update::view::CheckForUpdates>(View, Always, Focused),
    spec::<crate::update::view::RestartAndUpdate>(View, Always, Focused),
    spec::<crate::update::view::RevertUpdate>(View, Always, Focused),
    spec::<crate::settings_view::ShowSettings>(View, Always, Focused),
    spec::<crate::settings_view::ShowProviders>(View, Always, Focused),
    spec::<crate::welcome::CheckAgents>(View, Always, Focused),
    spec::<feed::FeedLatest>(Feed, Open, Target::Feed),
    spec::<feed::FeedTop>(Feed, Open, Target::Feed),
    spec::<feed::FeedPreviousMessage>(Feed, Open, Target::Feed),
    spec::<feed::FeedNextMessage>(Feed, Open, Target::Feed),
    spec::<feed::FeedPreviousStep>(Feed, Open, Target::Feed),
    spec::<feed::FeedNextStep>(Feed, Open, Target::Feed),
    spec::<feed::FeedTurnStart>(Feed, Open, Target::Feed),
    spec::<feed::FeedToggle>(Feed, Open, Target::Feed),
    spec::<feed::FeedCopyBlock>(Feed, Open, Target::Feed),
    spec::<feed::FeedSelectAll>(Feed, Open, Target::Feed),
    spec::<feed::FeedRevealSecret>(Feed, Open, Target::Feed),
    spec::<feed::FeedCopySecret>(Feed, Open, Target::Feed),
    spec::<feed::FeedHideSecrets>(Feed, Open, Target::Feed),
    spec::<feed::FeedToggleRedaction>(Feed, Open, Target::Feed),
    spec::<feed::agent::ToggleSandboxHelp>(Feed, Open, Target::Feed),
    spec::<switches::OpenAgentSwitch>(Field, Open, Target::Field),
    spec::<switches::OpenModelSwitch>(Field, Open, Target::Field),
    spec::<switches::OpenEffortSwitch>(Field, Open, Target::Field),
    spec::<switches::OpenModeSwitch>(Field, Open, Target::Field),
    spec::<switches::OpenMcpSwitch>(Field, Open, Target::Field),
    spec::<queue::ToggleEnterDuringTurn>(Field, Open, Target::Field),
    spec::<queue::QueueFocus>(Field, Open, Target::Field),
    spec::<queue::QueueResume>(Field, Open, Target::Field),
    spec::<queue::QueueTakeBack>(Field, Open, Target::Field),
    spec::<composer::RemoveLastAttachment>(Field, Open, Target::Field),
    spec::<composer::ToggleDictation>(Field, Open, Target::Field),
    spec::<panel::PanelRestart>(Panel, SideTab(Mcp), Target::SidePanel),
    spec::<panel::PanelStop>(Panel, SideTab(Mcp), Target::SidePanel),
    spec::<panel::PanelRelease>(Panel, SideTab(Mcp), Target::SidePanel),
    spec::<panel::PanelPreviewImport>(Panel, SideTab(Mcp), Target::SidePanel),
    spec::<panel::PanelConnections>(Panel, SideTab(Mcp), Target::SidePanel),
    spec::<panel::PickPreviewElement>(Panel, SideTab(Browser), Target::SidePanel),
    spec::<panel::PanelSleep>(Panel, SideTab(Resources), Target::SidePanel),
    spec::<panel::PanelKill>(Panel, SideTab(Resources), Target::SidePanel),
    spec::<panel::PanelSort>(Panel, SideTab(Resources), Target::SidePanel),
];

/// Actions the palette does not offer: each works only under its key in
/// one place (a list's cursor, a field's `Enter`, a confirmation's
/// buttons), or is the palette itself.
pub const SERVICE: &[ActionType] = &[
    of::<OpenPalette>(),
    of::<CloseKeys>(),
    of::<KeysPrevious>(),
    of::<KeysNext>(),
    of::<sidebar::CollapseGroup>(),
    of::<sidebar::ExpandGroup>(),
    of::<sidebar::ApplyOrder>(),
    of::<sidebar::SearchNext>(),
    of::<sidebar::SearchPrevious>(),
    of::<sidebar::SearchConfirm>(),
    of::<sidebar::SearchEscape>(),
    of::<session_actions::OpenSession>(),
    of::<session_actions::RenameConfirm>(),
    of::<session_actions::RenameCancel>(),
    of::<feed::FeedPageUp>(),
    of::<feed::FeedPageDown>(),
    of::<feed::FeedPrevious>(),
    of::<feed::FeedNext>(),
    of::<feed::FeedLeave>(),
    of::<feed::FeedCloseImage>(),
    of::<feed::FeedViewerTab>(),
    of::<feed::FeedSelectPrevious>(),
    of::<feed::FeedSelectNext>(),
    of::<queue::QueuePrevious>(),
    of::<queue::QueueNext>(),
    of::<queue::QueueMoveUp>(),
    of::<queue::QueueMoveDown>(),
    of::<queue::QueueEdit>(),
    of::<queue::QueueRemove>(),
    of::<queue::QueueSteer>(),
    of::<queue::QueueBack>(),
    of::<switches::SwitchNext>(),
    of::<switches::SwitchPrevious>(),
    of::<switches::SwitchPick>(),
    of::<switches::SwitchClose>(),
    of::<crate::tasks_view::TasksPrevious>(),
    of::<crate::tasks_view::TasksNext>(),
    of::<crate::tasks_view::TasksOpenRow>(),
    of::<crate::tasks_view::TasksClose>(),
    of::<panel::PanelNext>(),
    of::<panel::PanelPrevious>(),
    of::<panel::PanelOpenRow>(),
    of::<panel::PanelCollapseRow>(),
    of::<panel::PanelToggleRow>(),
    of::<panel::PanelClose>(),
    of::<panel::ConfirmSwitch>(),
    of::<panel::ConfirmChoose>(),
    of::<panel::ConfirmCancel>(),
    of::<crate::changes_view::ChangesNext>(),
    of::<crate::changes_view::ChangesPrevious>(),
    of::<crate::changes_view::ChangesPageDown>(),
    of::<crate::changes_view::ChangesPageUp>(),
    of::<crate::changes_view::ChangesNextFile>(),
    of::<crate::changes_view::ChangesPreviousFile>(),
    of::<crate::changes_view::ChangesNextHunk>(),
    of::<crate::changes_view::ChangesPreviousHunk>(),
    of::<crate::changes_view::AcceptHunk>(),
    of::<crate::changes_view::AcceptFile>(),
    of::<crate::changes_view::CommentLine>(),
    of::<crate::changes_view::RemoveComment>(),
    of::<crate::changes_view::SendComments>(),
    of::<crate::changes_view::ToggleIndex>(),
    of::<crate::changes_view::ReloadChanges>(),
    of::<crate::changes_view::OtherTab>(),
    of::<crate::changes_view::CloseChanges>(),
    of::<crate::changes_view::BranchNext>(),
    of::<crate::changes_view::BranchPrevious>(),
    of::<crate::changes_view::SwitchBranch>(),
    of::<crate::changes_view::NewBranch>(),
    of::<crate::changes_view::FocusMessage>(),
    of::<crate::changes_view::CancelRemoval>(),
    of::<crate::review::view::CheckNext>(),
    of::<crate::review::view::CheckPrevious>(),
    of::<crate::review::view::CheckBack>(),
    of::<crate::files_view::FilesNext>(),
    of::<crate::files_view::FilesPrevious>(),
    of::<crate::files_view::FilesPageDown>(),
    of::<crate::files_view::FilesPageUp>(),
    of::<crate::files_view::FilesFirst>(),
    of::<crate::files_view::FilesLast>(),
    of::<crate::files_view::FilesExpand>(),
    of::<crate::files_view::FilesCollapse>(),
    of::<crate::files_view::FilesOpen>(),
    of::<crate::files_view::FilesReload>(),
    of::<crate::files_view::FilesOpenExternal>(),
    of::<crate::files_view::FilesReveal>(),
    of::<crate::files_view::FilesClose>(),
    of::<crate::files_view::FilesBack>(),
    of::<crate::handoff::view::HandoffCancel>(),
    of::<crate::terminal_view::TerminalCopy>(),
    of::<crate::terminal_view::TerminalPaste>(),
    of::<crate::terminal_view::TerminalSelectMode>(),
    of::<crate::terminal_view::TerminalScrollPageUp>(),
    of::<crate::terminal_view::TerminalScrollPageDown>(),
    of::<crate::terminal_view::TerminalScrollTop>(),
    of::<crate::terminal_view::TerminalScrollBottom>(),
    of::<crate::terminal_view::TerminalNextTab>(),
    of::<crate::terminal_view::TerminalPreviousTab>(),
    of::<crate::terminal_view::MarkLeft>(),
    of::<crate::terminal_view::MarkRight>(),
    of::<crate::terminal_view::MarkUp>(),
    of::<crate::terminal_view::MarkDown>(),
    of::<crate::terminal_view::MarkLineStart>(),
    of::<crate::terminal_view::MarkLineEnd>(),
    of::<crate::terminal_view::MarkPageUp>(),
    of::<crate::terminal_view::MarkPageDown>(),
    of::<crate::terminal_view::MarkCopy>(),
    of::<crate::terminal_view::MarkEnd>(),
    of::<crate::outbox::view::OutboxNext>(),
    of::<crate::outbox::view::OutboxPrevious>(),
    of::<crate::outbox::view::OutboxEdit>(),
    of::<crate::outbox::view::OutboxEditJson>(),
    of::<crate::outbox::view::OutboxCopySentId>(),
    of::<crate::outbox::view::OutboxReject>(),
    of::<crate::outbox::view::OutboxOpenSession>(),
    of::<crate::outbox::view::OutboxToggleOutput>(),
    of::<crate::outbox::view::OutboxRetry>(),
    of::<crate::outbox::view::OutboxRetryConfirm>(),
    of::<crate::outbox::view::OutboxMore>(),
    of::<crate::outbox::view::OutboxClose>(),
    of::<crate::schedule::view::ScheduleNext>(),
    of::<crate::schedule::view::SchedulePrevious>(),
    of::<crate::schedule::view::ScheduleNew>(),
    of::<crate::schedule::view::ScheduleEdit>(),
    of::<crate::schedule::view::ScheduleToggle>(),
    of::<crate::schedule::view::ScheduleRunNow>(),
    of::<crate::schedule::view::ScheduleDelete>(),
    of::<crate::schedule::view::ScheduleRunNext>(),
    of::<crate::schedule::view::ScheduleRunPrevious>(),
    of::<crate::schedule::view::ScheduleOpenRun>(),
    of::<crate::schedule::view::ScheduleMoreRuns>(),
    of::<crate::schedule::view::ScheduleImport>(),
    of::<crate::schedule::view::ScheduleClose>(),
    of::<crate::schedule::view::ScheduleSave>(),
    of::<crate::schedule::view::ScheduleCancel>(),
    of::<crate::schedule::view::ScheduleImportNext>(),
    of::<crate::schedule::view::ScheduleImportPrevious>(),
    of::<crate::schedule::view::ScheduleImportPick>(),
    of::<crate::schedule::view::ScheduleImportAll>(),
    of::<crate::schedule::view::ScheduleImportConfirm>(),
    of::<crate::schedule::view::ScheduleImportBack>(),
    of::<crate::history_search::view::HistoryNext>(),
    of::<crate::history_search::view::HistoryPrevious>(),
    of::<crate::history_search::view::HistoryPageDown>(),
    of::<crate::history_search::view::HistoryPageUp>(),
    of::<crate::history_search::view::HistoryOpen>(),
    of::<crate::history_search::view::HistoryClose>(),
    of::<crate::history_search::view::HistoryFilterAgent>(),
    of::<crate::history_search::view::HistoryFilterProject>(),
    of::<crate::history_search::view::HistoryFilterTool>(),
    of::<crate::history_search::view::HistoryFilterPeriod>(),
    of::<crate::limits::view::LimitsClose>(),
    of::<crate::limits::view::LimitsRefresh>(),
    of::<crate::rules::view::RulesNext>(),
    of::<crate::rules::view::RulesPrevious>(),
    of::<crate::rules::view::RulesNew>(),
    of::<crate::rules::view::RulesEdit>(),
    of::<crate::rules::view::RulesDelete>(),
    of::<crate::rules::view::RulesToCheck>(),
    of::<crate::rules::view::RulesClose>(),
    of::<crate::rules::view::RulesRunCheck>(),
    of::<crate::rules::view::RulesCheckAgent>(),
    of::<crate::rules::view::RulesCheckBack>(),
    of::<crate::rules::view::RulesNextField>(),
    of::<crate::rules::view::RulesPreviousField>(),
    of::<crate::rules::view::RulesSave>(),
    of::<crate::rules::view::RulesCancel>(),
    of::<crate::rules::view::RulesCycleAction>(),
    of::<crate::rules::view::RulesCycleTarget>(),
    of::<crate::rules::view::RulesCyclePattern>(),
    of::<crate::rules::view::RulesCycleExact>(),
    of::<crate::rules::view::RulesCycleScope>(),
    of::<crate::knowledge::view::KnowledgeClose>(),
    of::<crate::knowledge::view::KnowledgeNext>(),
    of::<crate::knowledge::view::KnowledgePrevious>(),
    of::<crate::knowledge::view::KnowledgeEnter>(),
    of::<crate::knowledge::view::KnowledgeTab>(),
    of::<crate::knowledge::view::SkillsToggle>(),
    of::<crate::knowledge::view::SkillsAgent>(),
    of::<crate::knowledge::view::SkillsScope>(),
    of::<crate::knowledge::view::SkillsAccept>(),
    of::<crate::knowledge::view::SkillsInstall>(),
    of::<crate::knowledge::view::MemoryQuickNote>(),
    of::<crate::knowledge::view::MemorySave>(),
    of::<crate::knowledge::view::InstructionsSave>(),
    of::<crate::knowledge::view::InstructionsReload>(),
    of::<crate::knowledge::view::InstructionsSwitchFile>(),
    of::<crate::knowledge::view::InstructionsSwitchPlace>(),
    of::<crate::settings_view::CloseSettings>(),
    of::<crate::settings_view::SettingsUp>(),
    of::<crate::settings_view::SettingsDown>(),
    of::<crate::settings_view::SettingsInto>(),
    of::<crate::settings_view::SettingsBack>(),
    of::<crate::settings_view::SettingsApply>(),
    of::<crate::settings_view::SettingsNextSection>(),
    of::<crate::settings_view::SettingsPreviousSection>(),
    of::<crate::settings_view::providers::ProviderFieldNext>(),
    of::<crate::settings_view::providers::ProviderFieldPrevious>(),
    of::<crate::replies::view::RepliesNext>(),
    of::<crate::replies::view::RepliesPrevious>(),
    of::<crate::replies::view::RepliesCheckFacts>(),
    of::<crate::replies::view::RepliesProofread>(),
    of::<crate::replies::view::RepliesEdit>(),
    of::<crate::replies::view::RepliesApprove>(),
    of::<crate::replies::view::RepliesNew>(),
    of::<crate::replies::view::RepliesOpenOutbox>(),
    of::<crate::replies::view::RepliesClose>(),
    of::<crate::replies::view::RepliesSave>(),
    of::<crate::replies::view::RepliesCancel>(),
    of::<crate::replies::view::RepliesNextField>(),
    of::<crate::replies::view::RepliesPreviousField>(),
];

/// The command with this id.
pub fn spec_of(id: &str) -> Option<&'static Spec> {
    COMMANDS.iter().find(|spec| spec.id() == id)
}

/// The commands the palette offers in `situation`.
pub fn available(situation: Situation) -> impl Iterator<Item = &'static Spec> {
    COMMANDS
        .iter()
        .filter(move |spec| situation.allows(spec.when))
}

/// The name and search words of an action in the language of `strings`;
/// the action's name when the table lacks it (the test of the tables
/// keeps that from happening).
pub fn text_of(strings: &Strings, id: &str) -> (&'static str, &'static str) {
    strings
        .palette
        .actions
        .iter()
        .find(|text| text.id == id)
        .map_or(("", ""), |text| (text.title, text.words))
}

#[cfg(test)]
mod tests;
