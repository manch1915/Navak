//! Changing MCP servers and profiles from the panel, while sessions run
//! (protocol 1.37; the contract is `crates/navak-mcp/WIRING.md`).
//!
//! No interface here: the view moves text between its fields and a
//! [`ServerDraft`], and passes the [`PanelRequest`]s the methods return to
//! the bridge. Every write carries the `fingerprint` of the `mcp.config` the
//! owner saw as `base`, so an edit of the file by hand in between is refused
//! (`changed`) instead of overwritten.

use std::collections::HashMap;

use navak_core::mcp::{Profile, ServerName, ServerSpec, Transport};
use navak_core::model::SessionId;
use navak_ipc::{
    ClientError, ErrorCode, Event, McpApply, McpConfigView, McpProfileRemove, McpProfileSet,
    McpSecretInput, McpServerRemove, McpServerSave, McpSessionView, SecretValue,
};

use super::McpPanel;
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};

/// Why an MCP change was refused, by the codes of protocol 1.37.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpRefusal {
    /// The engine is older than 1.37: nothing can be changed from here.
    Unsupported,
    /// `mcp.toml` was edited outside Navak, or the base is stale (`changed`).
    Changed,
    /// Rules or secrets of the old program would carry over
    /// (`confirmation_required`).
    ConfirmationRequired,
    /// A name taken, a server still in profiles, a profile in use, a broken
    /// file (`conflict`).
    Conflict,
    /// A field the engine refuses (`bad_request`).
    BadRequest,
    /// No such server, profile or session (`not_found`).
    NotFound,
    /// No answer, or another failure: the words are the panel's own.
    Failed(ActionError),
}

/// A refusal of an MCP change the panel tells apart, with the engine's
/// words, or `None`.
pub fn refusal(error: &ClientError) -> Option<(McpRefusal, String)> {
    match error {
        ClientError::UnsupportedVersion { .. } => Some((McpRefusal::Unsupported, String::new())),
        ClientError::Rpc(refused) => {
            let refusal = match refused.code {
                ErrorCode::UnknownMethod => McpRefusal::Unsupported,
                ErrorCode::Changed => McpRefusal::Changed,
                ErrorCode::ConfirmationRequired => McpRefusal::ConfirmationRequired,
                ErrorCode::Conflict => McpRefusal::Conflict,
                ErrorCode::BadRequest => McpRefusal::BadRequest,
                ErrorCode::NotFound => McpRefusal::NotFound,
                _ => return None,
            };
            Some((refusal, clean(&refused.message)))
        }
        _ => None,
    }
}

/// The engine's words fit for a line: controls become spaces, at most 400
/// characters.
fn clean(text: &str) -> String {
    let words: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| !matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'))
        .take(400)
        .collect();
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Secret rows of the server form.
pub const SECRET_SLOTS: usize = 3;

/// How the server is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportKind {
    /// A child process over stdin and stdout.
    Stdio,
    /// Streamable HTTP.
    Http,
}

/// What the owner typed in the server form. Lists are written on one line:
/// arguments by spaces, `KEY=value` and `Header: value` pairs by commas.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ServerDraft {
    /// The server's name.
    pub name: String,
    /// The program (stdio).
    pub command: String,
    /// Its arguments, separated by spaces (stdio).
    pub args: String,
    /// Its working folder (stdio); empty for the engine's own.
    pub cwd: String,
    /// `KEY=value, KEY2=value` (stdio).
    pub env: String,
    /// The endpoint (HTTP).
    pub url: String,
    /// `Name: value, Name2: value` (HTTP).
    pub headers: String,
    /// Names of secret variables (stdio) or headers (HTTP).
    pub secret_names: [String; SECRET_SLOTS],
    /// Their new values; empty keeps what is stored.
    pub secret_values: [String; SECRET_SLOTS],
}

impl std::fmt::Debug for ServerDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The values of the secrets never reach a log.
        f.debug_struct("ServerDraft")
            .field("name", &self.name)
            .field("command", &self.command)
            .field("url", &self.url)
            .field("secret_names", &self.secret_names)
            .finish_non_exhaustive()
    }
}

/// Which field of the server form is wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftProblem {
    /// Not a server name (a-z, 0-9, `_`, `-`).
    Name,
    /// No program.
    Command,
    /// No URL.
    Url,
    /// A pair without `=`.
    Env,
    /// A pair without `:`.
    Headers,
    /// A value without a name.
    Secret,
}

impl ServerDraft {
    /// The form filled from `spec` (masked values as the engine shows them);
    /// secret values stay empty: what is stored is kept.
    pub fn from_spec(spec: &ServerSpec) -> Self {
        let mut draft = Self {
            name: spec.name.as_str().to_owned(),
            ..Self::default()
        };
        let names = match &spec.transport {
            Transport::Stdio {
                command,
                args,
                cwd,
                env,
                secret_env,
            } => {
                draft.command.clone_from(command);
                draft.args = args.join(" ");
                draft.cwd = cwd
                    .as_ref()
                    .map(|cwd| cwd.display().to_string())
                    .unwrap_or_default();
                draft.env = env
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                secret_env
            }
            Transport::Http {
                url,
                headers,
                secret_headers,
            } => {
                draft.url.clone_from(url);
                draft.headers = headers
                    .iter()
                    .map(|(key, value)| format!("{key}: {value}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                secret_headers
            }
        };
        for (slot, name) in draft.secret_names.iter_mut().zip(names) {
            slot.clone_from(name);
        }
        draft
    }

    /// The definition and the secret values to send. `base` is the server
    /// being edited: its other settings (policy, time limits) are kept and
    /// its name stays.
    ///
    /// # Errors
    /// The first field that cannot be used.
    pub fn build(
        &self,
        kind: TransportKind,
        base: Option<&ServerSpec>,
    ) -> Result<(ServerSpec, Vec<McpSecretInput>), DraftProblem> {
        let name = match base {
            Some(base) => base.name.clone(),
            None => ServerName::new(self.name.trim()).map_err(|_| DraftProblem::Name)?,
        };
        let mut names = Vec::new();
        let mut secrets = Vec::new();
        for (slot, value) in self.secret_names.iter().zip(&self.secret_values) {
            let slot = slot.trim();
            if slot.is_empty() {
                if !value.is_empty() {
                    return Err(DraftProblem::Secret);
                }
                continue;
            }
            names.push(slot.to_owned());
            if !value.is_empty() {
                secrets.push(McpSecretInput {
                    name: slot.to_owned(),
                    value: SecretValue::new(value.clone()),
                });
            }
        }
        let pairs = |text: &str, separator: char, problem: DraftProblem| {
            text.split(',')
                .map(str::trim)
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    pair.split_once(separator)
                        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
                        .filter(|(key, _)| !key.is_empty())
                        .ok_or(problem)
                })
                .collect::<Result<std::collections::BTreeMap<_, _>, _>>()
        };
        let transport = match kind {
            TransportKind::Stdio => {
                let command = self.command.trim();
                if command.is_empty() {
                    return Err(DraftProblem::Command);
                }
                let cwd = self.cwd.trim();
                Transport::Stdio {
                    command: command.to_owned(),
                    args: self.args.split_whitespace().map(str::to_owned).collect(),
                    cwd: (!cwd.is_empty()).then(|| cwd.into()),
                    env: pairs(&self.env, '=', DraftProblem::Env)?,
                    secret_env: names,
                }
            }
            TransportKind::Http => {
                let url = self.url.trim();
                if url.is_empty() {
                    return Err(DraftProblem::Url);
                }
                Transport::Http {
                    url: url.to_owned(),
                    headers: pairs(&self.headers, ':', DraftProblem::Headers)?,
                    secret_headers: names,
                }
            }
        };
        let spec = match base {
            Some(base) => ServerSpec {
                transport,
                ..base.clone()
            },
            None => ServerSpec::new(name, transport),
        };
        Ok((spec, secrets))
    }
}

/// The form open in the panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Form {
    /// A server: a new one, or the one named.
    Server {
        /// The server edited, `None` for a new one.
        editing: Option<ServerName>,
        /// How it is reached.
        transport: TransportKind,
        /// The field the last save stopped at.
        problem: Option<DraftProblem>,
    },
    /// A profile: a new one, or the one named.
    Profile {
        /// The profile edited, `None` for a new one.
        editing: Option<String>,
        /// Its servers, in the order of the configuration.
        servers: Vec<ServerName>,
        /// The last save had no usable name.
        bad_name: bool,
    },
}

/// A change sent to the engine; kept so a refusal can be answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Write {
    /// Add (`update` false) or update a server.
    Server {
        /// What was sent.
        save: Box<McpServerSave>,
        /// Whether it replaces a server.
        update: bool,
    },
    /// Remove a server.
    RemoveServer(ServerName),
    /// Create or replace a profile.
    SetProfile(Profile),
    /// Remove a profile.
    RemoveProfile(String),
    /// Move a session to a profile.
    SessionProfile {
        /// The session.
        session: SessionId,
        /// The profile.
        profile: String,
    },
    /// Read `mcp.toml` again (after a refusal `changed`).
    Reload,
    /// Approve the held servers listed for the file of this fingerprint.
    ConfirmHeld(String),
}

/// What a `confirmation_required` asks to keep for the new program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// The owner's tool rules naming the server.
    Rules,
    /// The secrets stored under its name.
    Secrets,
}

/// The last refusal, shown under the form or the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    /// Why.
    pub refusal: McpRefusal,
    /// The engine's words.
    pub message: String,
    /// The change refused.
    pub write: Write,
}

impl Refused {
    /// For a `confirmation_required` on a server: what it asks to keep.
    pub fn keeps(&self) -> Option<Keep> {
        if self.refusal != McpRefusal::ConfirmationRequired {
            return None;
        }
        if !matches!(self.write, Write::Server { .. }) {
            return None;
        }
        // The engine names rules first, secrets second; the words say which.
        if self.message.starts_with("tool rule") {
            Some(Keep::Rules)
        } else {
            Some(Keep::Secrets)
        }
    }
}

/// What waits for a second press: removing deletes for good.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Removal {
    /// A server, and its stored secrets with it.
    Server(ServerName),
    /// A profile.
    Profile(String),
}

/// The editing state of the panel. See the module documentation.
#[derive(Debug, Default)]
pub struct Editor {
    config: Option<McpConfigView>,
    config_reading: Option<RequestId>,
    /// Read again once the read under way is answered.
    config_again: bool,
    sessions_reading: Option<RequestId>,
    unsupported: bool,
    sessions: HashMap<SessionId, McpSessionView>,
    /// When each session gets the last change, by the engine's answer.
    applies: HashMap<SessionId, McpApply>,
    form: Option<Form>,
    pending: Option<(RequestId, Write)>,
    refused: Option<Refused>,
    removing: Option<Removal>,
    /// The note that saving rewrites `mcp.toml` was shown and a change went
    /// through since.
    note_seen: bool,
}

impl McpPanel {
    /// `mcp.toml` as the engine decided it, once read.
    pub fn config(&self) -> Option<&McpConfigView> {
        self.editor.config.as_ref()
    }

    /// Whether the engine is older than 1.37: the editor is not offered.
    pub fn edit_unsupported(&self) -> bool {
        self.editor.unsupported
    }

    /// The open form.
    pub fn form(&self) -> Option<&Form> {
        self.editor.form.as_ref()
    }

    /// The change under way.
    pub fn writing(&self) -> Option<&Write> {
        self.editor.pending.as_ref().map(|(_, write)| write)
    }

    /// The last refusal.
    pub fn refused(&self) -> Option<&Refused> {
        self.editor.refused.as_ref()
    }

    /// The removal waiting for its second press.
    pub fn removing(&self) -> Option<&Removal> {
        self.editor.removing.as_ref()
    }

    /// Whether to say that saving rewrites `mcp.toml` without its comments.
    pub fn rewrite_note(&self) -> bool {
        !self.editor.note_seen
    }

    /// What a live session may call now, by `mcp.sessions` and its events.
    pub fn session_view(&self, session: &SessionId) -> Option<&McpSessionView> {
        self.editor.sessions.get(session)
    }

    /// When `session` gets the last change: `NextTurn` while its process
    /// waits to be replaced, `NextStart` while it sleeps.
    pub fn session_apply(&self, session: &SessionId) -> Option<McpApply> {
        if self
            .editor
            .sessions
            .get(session)
            .is_some_and(|view| view.restart_pending)
        {
            return Some(McpApply::NextTurn);
        }
        match self.editor.applies.get(session) {
            Some(McpApply::NextStart) => Some(McpApply::NextStart),
            _ => None,
        }
    }

    fn base(&self) -> Option<String> {
        self.editor
            .config
            .as_ref()
            .map(|config| config.fingerprint.clone())
    }

    /// Asks for `mcp.config` and `mcp.sessions` unless the engine is too old.
    pub(super) fn read_config(&mut self) -> Vec<PanelRequest> {
        let mut asks = Vec::new();
        if self.editor.unsupported {
            return asks;
        }
        if self.editor.config_reading.is_some() {
            self.editor.config_again = true;
        } else {
            let ask = self.request(PanelOp::McpConfig);
            self.editor.config_reading = Some(ask.request);
            asks.push(ask);
        }
        if self.editor.sessions_reading.is_none() {
            let ask = self.request(PanelOp::McpSessions);
            self.editor.sessions_reading = Some(ask.request);
            asks.push(ask);
        }
        asks
    }

    /// Whether an engine event is the editor's.
    pub(super) fn edit_wants(event: &Event) -> bool {
        matches!(event, Event::McpConfigChanged(_) | Event::McpSessionView(_))
    }

    /// An event [`Self::edit_wants`].
    pub(super) fn on_edit_event(&mut self, event: &Event) -> Vec<PanelRequest> {
        match event {
            Event::McpConfigChanged(applied) => {
                self.note_applies(&applied.sessions);
                let mut asks = self.read_config();
                asks.extend(self.read_status());
                asks.extend(self.read_profiles());
                asks
            }
            Event::McpSessionView(view) => {
                self.editor
                    .sessions
                    .insert(view.session_id.clone(), view.clone());
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn note_applies(&mut self, sessions: &[navak_ipc::McpSessionApplied]) {
        for applied in sessions {
            self.editor
                .applies
                .insert(applied.session_id.clone(), applied.apply);
        }
    }

    /// Opens the form for a new server; returns the text for its fields.
    pub fn open_new_server(&mut self) -> ServerDraft {
        self.open(Form::Server {
            editing: None,
            transport: TransportKind::Stdio,
            problem: None,
        });
        ServerDraft::default()
    }

    /// Opens the form for `server`, filled from `mcp.config`.
    pub fn open_server(&mut self, server: &ServerName) -> Option<ServerDraft> {
        let spec = self.spec(server)?.clone();
        self.open(Form::Server {
            editing: Some(server.clone()),
            transport: match spec.transport {
                Transport::Stdio { .. } => TransportKind::Stdio,
                Transport::Http { .. } => TransportKind::Http,
            },
            problem: None,
        });
        Some(ServerDraft::from_spec(&spec))
    }

    /// Opens the form for a new profile.
    pub fn open_new_profile(&mut self) {
        self.open(Form::Profile {
            editing: None,
            servers: Vec::new(),
            bad_name: false,
        });
    }

    /// Opens the form for the profile `name`; returns its name for the field.
    pub fn open_profile(&mut self, name: &str) -> Option<String> {
        let profile = self
            .editor
            .config
            .as_ref()?
            .profiles
            .iter()
            .find(|profile| profile.name == name)?
            .clone();
        self.open(Form::Profile {
            editing: Some(profile.name.clone()),
            servers: profile.servers,
            bad_name: false,
        });
        Some(name.to_owned())
    }

    fn open(&mut self, form: Form) {
        self.editor.form = Some(form);
        self.editor.refused = None;
        self.editor.removing = None;
    }

    /// Closes the form; nothing is sent.
    pub fn close_form(&mut self) {
        self.editor.form = None;
        self.editor.refused = None;
    }

    /// The definition of `server` in `mcp.config`.
    pub fn spec(&self, server: &ServerName) -> Option<&ServerSpec> {
        self.editor
            .config
            .as_ref()?
            .servers
            .iter()
            .find(|spec| &spec.name == server)
    }

    /// Switches the server form between stdio and HTTP.
    pub fn set_transport(&mut self, kind: TransportKind) {
        if let Some(Form::Server { transport, .. }) = &mut self.editor.form {
            *transport = kind;
        }
    }

    /// Adds `server` to the profile form, or takes it out.
    pub fn toggle_profile_server(&mut self, server: &ServerName) {
        let order: Vec<ServerName> = self
            .editor
            .config
            .as_ref()
            .map(|config| {
                config
                    .servers
                    .iter()
                    .map(|spec| spec.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        if let Some(Form::Profile { servers, .. }) = &mut self.editor.form {
            if let Some(at) = servers.iter().position(|name| name == server) {
                servers.remove(at);
            } else {
                servers.push(server.clone());
                servers.sort_by_key(|name| order.iter().position(|known| known == name));
            }
        }
    }

    fn send(&mut self, write: Write) -> Option<PanelRequest> {
        if self.editor.pending.is_some() {
            return None;
        }
        let op = match &write {
            Write::Server { save, update } => PanelOp::McpServerSave {
                save: save.clone(),
                update: *update,
            },
            Write::RemoveServer(server) => PanelOp::McpServerRemove(McpServerRemove {
                server: server.clone(),
                base: self.base(),
            }),
            Write::SetProfile(profile) => PanelOp::McpProfileSet(McpProfileSet {
                profile: profile.clone(),
                base: self.base(),
            }),
            Write::RemoveProfile(name) => PanelOp::McpProfileRemove(McpProfileRemove {
                name: name.clone(),
                base: self.base(),
            }),
            Write::SessionProfile { session, profile } => PanelOp::McpSessionProfile {
                session: session.clone(),
                profile: profile.clone(),
            },
            Write::Reload => PanelOp::McpReload(None),
            Write::ConfirmHeld(base) => PanelOp::McpReload(Some(base.clone())),
        };
        let ask = self.request(op);
        self.editor.pending = Some((ask.request, write));
        self.editor.refused = None;
        Some(ask)
    }

    /// Saves the server form with the fields' `draft`.
    pub fn save_server(&mut self, draft: &ServerDraft) -> Option<PanelRequest> {
        let Some(Form::Server {
            editing, transport, ..
        }) = self.editor.form.clone()
        else {
            return None;
        };
        let base_spec = editing.as_ref().and_then(|name| self.spec(name)).cloned();
        let built = draft.build(transport, base_spec.as_ref());
        if let Some(Form::Server { problem, .. }) = &mut self.editor.form {
            *problem = built.as_ref().err().copied();
        }
        let (spec, secrets) = built.ok()?;
        let save = McpServerSave {
            spec,
            secrets,
            base: self.base(),
            keep_rules: false,
            keep_secrets: false,
        };
        self.send(Write::Server {
            save: Box::new(save),
            update: editing.is_some(),
        })
    }

    /// Saves the profile form under the name typed.
    pub fn save_profile(&mut self, name: &str) -> Option<PanelRequest> {
        let Some(Form::Profile {
            editing, servers, ..
        }) = self.editor.form.clone()
        else {
            return None;
        };
        let name = editing.unwrap_or_else(|| name.trim().to_owned());
        let valid = !name.is_empty()
            && name != navak_core::mcp::ALL_PROFILE
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if let Some(Form::Profile { bad_name, .. }) = &mut self.editor.form {
            *bad_name = !valid;
        }
        if !valid {
            return None;
        }
        self.send(Write::SetProfile(Profile { name, servers }))
    }

    /// The first press asks to confirm removing `removal`; the second (with
    /// the same target) sends it.
    pub fn remove(&mut self, removal: Removal) -> Option<PanelRequest> {
        if self.editor.removing.as_ref() != Some(&removal) {
            self.editor.removing = Some(removal);
            return None;
        }
        self.editor.removing = None;
        self.send(match removal {
            Removal::Server(server) => Write::RemoveServer(server),
            Removal::Profile(name) => Write::RemoveProfile(name),
        })
    }

    /// The removal is not confirmed.
    pub fn cancel_remove(&mut self) {
        self.editor.removing = None;
    }

    /// Moves `session` to `profile`, its live process included.
    pub fn use_profile(&mut self, session: &SessionId, profile: &str) -> Option<PanelRequest> {
        self.send(Write::SessionProfile {
            session: session.clone(),
            profile: profile.to_owned(),
        })
    }

    /// Reads `mcp.toml` again: what was edited by hand takes effect.
    pub fn reload_file(&mut self) -> Option<PanelRequest> {
        self.send(Write::Reload)
    }

    /// Approves the held servers as listed: `base` is the fingerprint of the
    /// `mcp.config` that showed them.
    pub fn confirm_held(&mut self) -> Option<PanelRequest> {
        let config = self.editor.config.as_ref()?;
        if config.held.is_empty() {
            return None;
        }
        let base = config.fingerprint.clone();
        self.send(Write::ConfirmHeld(base))
    }

    /// Repeats the refused server change keeping `keep` for the new
    /// program; the other flag stays as it was sent.
    pub fn keep(&mut self, keep: Keep) -> Option<PanelRequest> {
        let refused = self.editor.refused.clone()?;
        let Write::Server { mut save, update } = refused.write else {
            return None;
        };
        match keep {
            Keep::Rules => save.keep_rules = true,
            Keep::Secrets => save.keep_secrets = true,
        }
        save.base = self.base();
        self.send(Write::Server { save, update })
    }

    /// Hides the refusal.
    pub fn dismiss_refusal(&mut self) {
        self.editor.refused = None;
    }

    /// An answer to one of the editor's requests; `None` when it is not one.
    pub(super) fn on_edit_answer(
        &mut self,
        request: RequestId,
        outcome: &Result<PanelReply, ActionError>,
    ) -> Option<Vec<PanelRequest>> {
        if self.editor.config_reading == Some(request) {
            self.editor.config_reading = None;
            match outcome {
                Ok(PanelReply::McpConfig(view)) => self.editor.config = Some((**view).clone()),
                Ok(PanelReply::McpEditRefused {
                    refusal: McpRefusal::Unsupported,
                    ..
                }) => self.editor.unsupported = true,
                _ => {}
            }
            let mut asks = Vec::new();
            if std::mem::take(&mut self.editor.config_again) {
                asks.extend(self.read_config());
            }
            return Some(asks);
        }
        if self.editor.sessions_reading == Some(request) {
            self.editor.sessions_reading = None;
            if let Ok(PanelReply::McpSessions(views)) = outcome {
                self.editor.sessions = views
                    .iter()
                    .map(|view| (view.session_id.clone(), view.clone()))
                    .collect();
            }
            return Some(Vec::new());
        }
        let (pending, _) = self.editor.pending.as_ref()?;
        if *pending != request {
            return None;
        }
        let (_, write) = self.editor.pending.take()?;
        match outcome {
            Ok(PanelReply::McpEditRefused { refusal, message }) => {
                if *refusal == McpRefusal::Unsupported {
                    self.editor.unsupported = true;
                }
                self.editor.refused = Some(Refused {
                    refusal: *refusal,
                    message: message.clone(),
                    write,
                });
                // A file changed by hand shows its new state.
                return Some(if *refusal == McpRefusal::Changed {
                    self.read_config()
                } else {
                    Vec::new()
                });
            }
            Ok(PanelReply::McpApplied(applied)) => {
                self.note_applies(&applied.sessions);
                self.editor.note_seen = true;
                self.editor.form = None;
            }
            Ok(PanelReply::McpSessionApplied(applied)) => {
                self.note_applies(std::slice::from_ref(&**applied));
            }
            Ok(_) => {}
            Err(error) => {
                self.editor.refused = Some(Refused {
                    refusal: McpRefusal::Failed(*error),
                    message: String::new(),
                    write,
                });
            }
        }
        let mut asks = self.read_config();
        asks.extend(self.read_status());
        asks.extend(self.read_profiles());
        Some(asks)
    }
}
