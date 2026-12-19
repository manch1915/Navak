//! The tool rules as the window shows them (protocol 1.27, `rules.*`),
//! without GPUI: the list of built-in and owner's rules, the card that
//! creates or changes one, the check of a command, and whether the engine
//! has rules at all (the request card offers "remember" only then).
//!
//! The list is read on every connection and after every `rules.changed`,
//! so the window always knows whether the engine keeps rules. An engine of
//! 1.28 sends `rules.changed` to the window without an open feed; with an
//! older one the list is also read whenever the panel opens. A delete takes
//! a second press within [`ARM_TIMEOUT`]; a held key is no press. Built-in
//! rules are shown and never changed. An owner's file the engine cannot read
//! as a whole is said in words with its place: the engine refuses to change
//! it (`conflict`) until it is fixed by hand.

pub mod call;
pub mod form;
pub mod probe;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;
pub mod words;

use std::collections::HashMap;
use std::time::Instant;

use navak_core::model::SessionId;
use navak_ipc::{ClientError, ErrorCode, RuleInfo, RuleList, RuleOrigin, RuleTestResult};

pub use self::call::{TestCall, TestField, TestForm, TestProblem};
use self::form::{Choice, Field, FieldProblem, RuleForm};
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};
pub use crate::switches::ARM_TIMEOUT;

/// Requests of the rules are numbered from here: above the limits' (which
/// never reach this far), below the terminal panel's.
pub const RULES_REQUESTS: u64 = crate::limits::LIMITS_REQUESTS + (1 << 47);

/// Longest refusal of the engine the panel keeps, in characters.
const REFUSAL_CHARS: usize = 400;

/// The name of the owner's rule file in Navak's settings folder.
pub const RULES_FILE: &str = "tool-rules.toml";

/// Why a `rules.*` call was refused, by the codes of protocol 1.27.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RulesRefusal {
    /// The engine is older than 1.27: it has no tool rules.
    Unsupported,
    /// The owner's file cannot be read whole (`conflict`): the engine does
    /// not change it until it is fixed by hand.
    FileBroken,
    /// No such rule (`not_found`): deleted elsewhere.
    Gone,
    /// The engine refused the rule (`bad_request`), in its own words.
    Refused(String),
}

/// A refusal of a `rules.*` call the panel tells apart, or `None`.
pub(crate) fn refusal(error: &ClientError) -> Option<RulesRefusal> {
    match error {
        ClientError::UnsupportedVersion { .. } => Some(RulesRefusal::Unsupported),
        ClientError::Rpc(refused) => match refused.code {
            ErrorCode::UnknownMethod => Some(RulesRefusal::Unsupported),
            ErrorCode::Conflict => Some(RulesRefusal::FileBroken),
            ErrorCode::NotFound => Some(RulesRefusal::Gone),
            ErrorCode::BadRequest => Some(RulesRefusal::Refused(
                crate::outbox::visible(&refused.message)
                    .chars()
                    .take(REFUSAL_CHARS)
                    .collect(),
            )),
            _ => None,
        },
        _ => None,
    }
}

/// What the panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The rules, the one under the cursor in detail, and the check.
    List,
    /// The card that creates or changes a rule.
    Form,
}

/// What went wrong, said over the panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The engine is older than 1.27.
    Unsupported,
    /// The owner's file cannot be changed until it is fixed by hand.
    FileBroken,
    /// A call failed.
    Failed(ActionError),
    /// The engine refused a delete, in its own words.
    Refused(String),
}

/// Something said once, until the next action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The rules were saved.
    Saved(Vec<String>),
    /// The rule was deleted.
    Deleted(String),
    /// The rule was deleted elsewhere.
    Gone,
}

/// The check of a command and what the engine said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestState {
    /// Nothing asked yet, or the fields changed since.
    Idle,
    /// The fields do not make a call.
    Invalid(TestProblem),
    /// Asked; no answer yet.
    Asking,
    /// What would happen.
    Answered(Box<RuleTestResult>),
    /// The engine could not say.
    Failed(ActionError),
}

/// One rule as the panel shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleRow {
    /// The rule as the engine keeps it.
    pub info: RuleInfo,
    /// Its fields read from its text; `None` for a built-in rule.
    pub form: Option<RuleForm>,
}

impl RuleRow {
    fn new(info: RuleInfo) -> Self {
        let form = (info.origin != RuleOrigin::Builtin && !info.text.trim().is_empty())
            .then(|| RuleForm::from_text(info.id.as_deref(), &info.text));
        Self { info, form }
    }

    /// Whether the card can change or delete it.
    pub fn editable(&self) -> bool {
        self.info.origin != RuleOrigin::Builtin && self.info.id.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    List,
    Save,
    Delete(String),
    Test,
}

/// The panel's knowledge of the rules. See the module documentation.
#[derive(Debug)]
pub struct RulesPanel {
    open: bool,
    screen: Screen,
    rules: Vec<RuleRow>,
    file_problem: Option<String>,
    /// A list came on this connection.
    read: bool,
    /// Whether the engine keeps rules; `None` until it answered.
    supported: Option<bool>,
    problem: Option<Problem>,
    notice: Option<Notice>,
    cursor: usize,
    form: Option<RuleForm>,
    test: TestForm,
    test_state: TestState,
    session: Option<SessionId>,
    armed_delete: Option<(String, Instant)>,
    pending: HashMap<RequestId, Asked>,
    list_again: bool,
    next_request: u64,
    /// Every `rules.changed` reaches the window (protocol 1.28).
    engine_events: bool,
}

impl Default for RulesPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl RulesPanel {
    /// Nothing known, the panel closed.
    pub fn new() -> Self {
        Self {
            open: false,
            screen: Screen::List,
            rules: Vec::new(),
            file_problem: None,
            read: false,
            supported: None,
            problem: None,
            notice: None,
            cursor: 0,
            form: None,
            test: TestForm::default(),
            test_state: TestState::Idle,
            session: None,
            armed_delete: None,
            pending: HashMap::new(),
            list_again: false,
            next_request: 0,
            engine_events: false,
        }
    }

    /// Whether every `rules.changed` reaches the window (`engine.subscribe`,
    /// protocol 1.28): the list read on connecting then stays current, and
    /// opening the panel does not read it again.
    pub fn set_engine_events(&mut self, on: bool) {
        self.engine_events = on;
    }

    /// Whether an answer is the panel's.
    pub fn owns(request: RequestId) -> bool {
        (RULES_REQUESTS..crate::knowledge::SKILLS_REQUESTS).contains(&request.0)
    }

    /// Whether the window should hand `event` over.
    pub fn wants(event: &navak_ipc::Event) -> bool {
        matches!(event, navak_ipc::Event::RulesChanged { .. })
    }

    fn ask(&mut self, op: PanelOp, asked: Asked) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(RULES_REQUESTS + self.next_request);
        self.pending.insert(request, asked);
        PanelRequest { request, op }
    }

    fn listing(&self) -> bool {
        self.pending.values().any(|asked| *asked == Asked::List)
    }

    /// Reads the list; while a read is under way, once more after it.
    pub fn read_list(&mut self) -> Option<PanelRequest> {
        if self.listing() {
            self.list_again = true;
            return None;
        }
        Some(self.ask(PanelOp::RulesList, Asked::List))
    }

    // --- What the panel knows ----------------------------------------------------

    /// Whether the panel is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// What the panel shows.
    pub fn screen(&self) -> Screen {
        self.screen
    }

    /// Whether the engine keeps rules: `Some(true)` once it listed them,
    /// `Some(false)` when it is older than 1.27, `None` before it answered.
    pub fn supported(&self) -> Option<bool> {
        self.supported
    }

    /// Whether a list came on this connection.
    pub fn read(&self) -> bool {
        self.read
    }

    /// Every rule: built-in first, then the owner's in the file's order.
    pub fn rules(&self) -> &[RuleRow] {
        &self.rules
    }

    /// Why the owner's file is not read, when it is not.
    pub fn file_problem(&self) -> Option<&str> {
        self.file_problem.as_deref()
    }

    /// The owner's rules, built-in left out.
    pub fn owner_rules(&self) -> usize {
        self.rules
            .iter()
            .filter(|row| row.info.origin != RuleOrigin::Builtin)
            .count()
    }

    /// The row under the cursor.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The rule under the cursor.
    pub fn selected(&self) -> Option<&RuleRow> {
        self.rules.get(self.cursor)
    }

    /// What went wrong last.
    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    /// What is said once.
    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// The card, while it is open.
    pub fn form(&self) -> Option<&RuleForm> {
        self.form.as_ref()
    }

    /// The check's fields.
    pub fn test(&self) -> &TestForm {
        &self.test
    }

    /// What the check found.
    pub fn test_state(&self) -> &TestState {
        &self.test_state
    }

    /// Whether a save is on its way.
    pub fn saving(&self) -> bool {
        self.pending.values().any(|asked| *asked == Asked::Save)
    }

    /// Whether a delete is armed: the next press deletes.
    pub fn delete_armed(&self, now: Instant) -> bool {
        self.armed_delete.as_ref().is_some_and(|(id, at)| {
            self.selected().and_then(|row| row.info.id.as_ref()) == Some(id)
                && now.saturating_duration_since(*at) < ARM_TIMEOUT
        })
    }

    // --- From the window ---------------------------------------------------------

    /// The link is up again: what the engine keeps is read anew.
    pub fn on_connected(&mut self) -> Option<PanelRequest> {
        // Answers of the old link never come.
        self.pending.clear();
        self.list_again = false;
        self.read = false;
        if self.problem == Some(Problem::Unsupported) {
            self.problem = None;
        }
        if self.test_state == TestState::Asking {
            self.test_state = TestState::Idle;
        }
        self.read_list()
    }

    /// The session the window shows, for the check: rules scoped to it apply.
    pub fn set_session(&mut self, session: Option<SessionId>) {
        self.session = session;
    }

    /// `rules.changed`: the list is read again.
    pub fn on_event(&mut self, event: &navak_ipc::Event) -> Option<PanelRequest> {
        if Self::wants(event) {
            // A rule changed: what the check said may no longer hold.
            if matches!(self.test_state, TestState::Answered(_)) {
                self.test_state = TestState::Idle;
            }
            return self.read_list();
        }
        None
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let Some(asked) = self.pending.remove(&request) else {
            return Vec::new();
        };
        let mut asks = Vec::new();
        match asked {
            Asked::List => {
                match outcome {
                    Ok(PanelReply::RulesList(list)) => self.take_list(*list),
                    Ok(PanelReply::RulesRefused(RulesRefusal::Unsupported)) => {
                        self.unsupported();
                    }
                    Ok(_) => {}
                    Err(error) => self.problem = Some(Problem::Failed(error)),
                }
                if std::mem::take(&mut self.list_again) {
                    asks.extend(self.read_list());
                }
            }
            Asked::Save => match outcome {
                Ok(PanelReply::RulesSaved(ids)) => {
                    self.form = None;
                    self.screen = Screen::List;
                    self.problem = None;
                    self.notice = Some(Notice::Saved(ids.clone()));
                    if let Some(id) = ids.first() {
                        self.cursor_to(id);
                    }
                    asks.extend(self.read_list());
                }
                Ok(PanelReply::RulesRefused(refusal)) => match refusal {
                    RulesRefusal::Refused(why) => {
                        if let Some(form) = &mut self.form {
                            form.engine_refused(&why);
                        }
                    }
                    RulesRefusal::FileBroken => {
                        self.problem = Some(Problem::FileBroken);
                        asks.extend(self.read_list());
                    }
                    RulesRefusal::Unsupported => self.unsupported(),
                    RulesRefusal::Gone => {
                        self.problem = Some(Problem::Failed(ActionError::NotFound))
                    }
                },
                Ok(_) => {}
                Err(error) => self.problem = Some(Problem::Failed(error)),
            },
            Asked::Delete(id) => match outcome {
                Ok(PanelReply::RulesDeleted) => {
                    self.problem = None;
                    self.notice = Some(Notice::Deleted(id));
                    asks.extend(self.read_list());
                }
                Ok(PanelReply::RulesRefused(refusal)) => match refusal {
                    RulesRefusal::Gone => {
                        self.notice = Some(Notice::Gone);
                        asks.extend(self.read_list());
                    }
                    RulesRefusal::FileBroken => {
                        self.problem = Some(Problem::FileBroken);
                        asks.extend(self.read_list());
                    }
                    RulesRefusal::Unsupported => self.unsupported(),
                    RulesRefusal::Refused(why) => self.problem = Some(Problem::Refused(why)),
                },
                Ok(_) => {}
                Err(error) => self.problem = Some(Problem::Failed(error)),
            },
            Asked::Test => {
                self.test_state = match outcome {
                    Ok(PanelReply::RulesTested(result)) => TestState::Answered(result),
                    Ok(PanelReply::RulesRefused(RulesRefusal::Unsupported)) => {
                        self.unsupported();
                        TestState::Idle
                    }
                    Ok(PanelReply::RulesRefused(_)) => TestState::Failed(ActionError::Rejected),
                    Ok(_) => TestState::Idle,
                    Err(error) => TestState::Failed(error),
                };
            }
        }
        asks
    }

    fn unsupported(&mut self) {
        self.supported = Some(false);
        self.read = true;
        self.rules.clear();
        self.file_problem = None;
        self.form = None;
        self.screen = Screen::List;
        self.problem = Some(Problem::Unsupported);
    }

    fn take_list(&mut self, list: RuleList) {
        let selected = self.selected().and_then(|row| row.info.id.clone());
        self.read = true;
        self.supported = Some(true);
        if matches!(
            self.problem,
            Some(Problem::Unsupported | Problem::Failed(_))
        ) {
            self.problem = None;
        }
        // A file fixed by hand lifts the refusal to change it.
        if list.file_problem.is_none() && self.problem == Some(Problem::FileBroken) {
            self.problem = None;
        }
        self.file_problem = list.file_problem;
        self.rules = list.rules.into_iter().map(RuleRow::new).collect();
        match selected {
            Some(id) => self.cursor_to(&id),
            None => self.cursor = self.cursor.min(self.rules.len().saturating_sub(1)),
        }
    }

    fn cursor_to(&mut self, id: &str) {
        if let Some(at) = self
            .rules
            .iter()
            .position(|row| row.info.id.as_deref() == Some(id))
        {
            self.cursor = at;
        } else {
            self.cursor = self.cursor.min(self.rules.len().saturating_sub(1));
        }
    }

    // --- Showing -----------------------------------------------------------------

    /// Opens the panel on the list, read anew.
    pub fn open(&mut self) -> Option<PanelRequest> {
        self.open = true;
        self.screen = Screen::List;
        self.notice = None;
        if self.engine_events && self.read {
            return None;
        }
        self.read_list()
    }

    /// Closes the panel; an open card is dropped.
    pub fn close(&mut self) {
        self.open = false;
        self.form = None;
        self.screen = Screen::List;
        self.armed_delete = None;
    }

    /// Moves the cursor one row.
    pub fn step_cursor(&mut self, down: bool) {
        if self.rules.is_empty() {
            return;
        }
        self.cursor = if down {
            (self.cursor + 1).min(self.rules.len() - 1)
        } else {
            self.cursor.saturating_sub(1)
        };
        self.armed_delete = None;
    }

    /// Puts the cursor on `row`.
    pub fn select(&mut self, row: usize) {
        if row < self.rules.len() {
            self.cursor = row;
            self.armed_delete = None;
        }
    }

    /// Focus left the panel: an armed delete is dropped.
    pub fn focus_left(&mut self) {
        self.armed_delete = None;
    }

    // --- The card ----------------------------------------------------------------

    fn can_change(&self) -> bool {
        self.supported == Some(true) && self.file_problem.is_none()
    }

    /// An empty card for a new rule. Not while the engine has no rules or
    /// its file is broken.
    pub fn begin_new(&mut self) -> bool {
        if !self.can_change() {
            return false;
        }
        self.form = Some(RuleForm::new());
        self.screen = Screen::Form;
        self.armed_delete = None;
        self.notice = None;
        true
    }

    /// The card of the rule under the cursor; built-in rules are not changed.
    pub fn begin_edit(&mut self) -> bool {
        if !self.can_change() {
            return false;
        }
        let Some(row) = self.selected().filter(|row| row.editable()) else {
            return false;
        };
        let form = row.form.clone().unwrap_or_else(|| {
            let mut form = RuleForm::new();
            form.editing = row.info.id.clone();
            form.id = row.info.id.clone().unwrap_or_default();
            form.partial = true;
            form
        });
        self.form = Some(form);
        self.screen = Screen::Form;
        self.armed_delete = None;
        self.notice = None;
        true
    }

    /// Sets a field of the card as typed.
    pub fn set_field(&mut self, field: Field, text: &str) {
        if let Some(form) = &mut self.form {
            form.set(field, text);
        }
    }

    /// Switches a choice of the card.
    pub fn cycle(&mut self, choice: Choice) {
        if let Some(form) = &mut self.form {
            form.cycle(choice);
        }
    }

    /// Saves the card: the rule file goes to `rules.save`, which checks it
    /// whole with its examples.
    ///
    /// # Errors
    /// The fields that hold it back, or none when nothing can be saved now
    /// (no card, a save on its way).
    pub fn save(&mut self) -> Result<PanelRequest, Vec<(Field, FieldProblem)>> {
        if self.saving() || !self.can_change() {
            return Err(Vec::new());
        }
        let Some(form) = &mut self.form else {
            return Err(Vec::new());
        };
        form.refused = None;
        let text = form.to_text()?;
        Ok(self.ask(PanelOp::RulesSave(text), Asked::Save))
    }

    /// Leaves the card without saving.
    pub fn cancel_form(&mut self) {
        self.form = None;
        self.screen = Screen::List;
    }

    /// `Delete`: the first press arms, a second within [`ARM_TIMEOUT`]
    /// deletes the owner's rule under the cursor. A held key is no press.
    pub fn press_delete(&mut self, held: bool, now: Instant) -> Option<PanelRequest> {
        if held || !self.can_change() || self.screen != Screen::List {
            return None;
        }
        let id = self
            .selected()
            .filter(|row| row.editable())
            .and_then(|row| row.info.id.clone())?;
        if self
            .pending
            .values()
            .any(|asked| *asked == Asked::Delete(id.clone()))
        {
            return None;
        }
        if self.delete_armed(now) {
            self.armed_delete = None;
            self.notice = None;
            return Some(self.ask(PanelOp::RulesDelete(id.clone()), Asked::Delete(id)));
        }
        self.armed_delete = Some((id, now));
        self.notice = None;
        None
    }

    // --- The check ---------------------------------------------------------------

    /// Sets a field of the check as typed; what it said before no longer
    /// holds.
    pub fn set_test_field(&mut self, field: TestField, text: &str) {
        if self.test.get(field) == text {
            return;
        }
        self.test.set(field, text);
        if self.test_state != TestState::Asking {
            self.test_state = TestState::Idle;
        }
    }

    /// Switches the check between Claude Code and Codex.
    pub fn switch_test_agent(&mut self) {
        self.test.switch_agent();
        if self.test_state != TestState::Asking {
            self.test_state = TestState::Idle;
        }
    }

    /// Asks the engine what would happen to the call, explained in `lang`.
    pub fn run_test(&mut self, lang: &'static str) -> Option<PanelRequest> {
        if self.supported == Some(false) {
            return None;
        }
        if self.pending.values().any(|asked| *asked == Asked::Test) {
            return None;
        }
        match self.test.call(self.session.clone(), lang) {
            Ok(call) => {
                self.test_state = TestState::Asking;
                Some(self.ask(PanelOp::RulesTest(Box::new(call)), Asked::Test))
            }
            Err(problem) => {
                self.test_state = TestState::Invalid(problem);
                None
            }
        }
    }
}
