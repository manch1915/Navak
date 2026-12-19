//! "Check a command": the fields a person types, read into the call
//! `rules.test` asks about. Nothing runs; the engine says what would happen
//! and which rule decided it.

use navak_core::model::{AgentKind, SessionId};
use serde_json::{Map, Value};

/// A call for `rules.test`, as the panel hands it to the bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestCall {
    /// Whose call it is.
    pub agent: AgentKind,
    /// The tool as the agent names it.
    pub tool: String,
    /// The tool's input.
    pub input: Value,
    /// The session, for rules scoped to it and its folder.
    pub session: Option<SessionId>,
    /// The project folder when no session is given.
    pub project: Option<String>,
    /// `ru` or `en`: the language of the explanation.
    pub lang: &'static str,
}

/// A field of the check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TestField {
    /// The tool: `Bash`, `Write`, `mcp__server__tool`.
    Tool,
    /// The command, the path, or the input as a JSON object.
    Text,
    /// The project folder; optional.
    Project,
}

/// What is wrong with the check's fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestProblem {
    /// No tool.
    NoTool,
    /// Nothing to check for a tool that needs a command or a path.
    NoText,
    /// The text starts with `{` and is not a JSON object.
    BadJson,
}

/// The fields of the check as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestForm {
    /// Whose call.
    pub agent: AgentKind,
    /// The tool.
    pub tool: String,
    /// The command, path or JSON input.
    pub text: String,
    /// The project folder.
    pub project: String,
}

impl Default for TestForm {
    fn default() -> Self {
        Self {
            agent: AgentKind::Claude,
            tool: "Bash".to_owned(),
            text: String::new(),
            project: String::new(),
        }
    }
}

/// The input key of a tool that works on one path, as the agents send it.
fn path_key(tool: &str) -> Option<&'static str> {
    match tool.to_ascii_lowercase().as_str() {
        "read" | "edit" | "multiedit" | "write" => Some("file_path"),
        "notebookedit" => Some("notebook_path"),
        "glob" | "grep" | "ls" => Some("path"),
        _ => None,
    }
}

impl TestForm {
    /// Text of `field`.
    pub fn get(&self, field: TestField) -> &str {
        match field {
            TestField::Tool => &self.tool,
            TestField::Text => &self.text,
            TestField::Project => &self.project,
        }
    }

    /// Sets `field` as typed.
    pub fn set(&mut self, field: TestField, text: &str) {
        let slot = match field {
            TestField::Tool => &mut self.tool,
            TestField::Text => &mut self.text,
            TestField::Project => &mut self.project,
        };
        text.clone_into(slot);
    }

    /// Switches between Claude Code and Codex.
    pub fn switch_agent(&mut self) {
        self.agent = match self.agent {
            AgentKind::Claude => AgentKind::Codex,
            AgentKind::Codex | AgentKind::Other(_) => AgentKind::Claude,
        };
    }

    /// The tool's input from the text: a JSON object as typed, the path of a
    /// path tool, nothing for an MCP tool left empty, else the command.
    ///
    /// # Errors
    /// [`TestProblem`] when the fields do not make a call.
    pub fn input(&self) -> Result<Value, TestProblem> {
        let tool = self.tool.trim();
        if tool.is_empty() {
            return Err(TestProblem::NoTool);
        }
        let text = self.text.trim();
        if text.starts_with('{') {
            return match serde_json::from_str::<Value>(text) {
                Ok(value @ Value::Object(_)) => Ok(value),
                _ => Err(TestProblem::BadJson),
            };
        }
        if text.is_empty() {
            return if tool.starts_with("mcp__") {
                Ok(Value::Object(Map::new()))
            } else {
                Err(TestProblem::NoText)
            };
        }
        let key = path_key(tool).unwrap_or("command");
        let mut input = Map::new();
        input.insert(key.to_owned(), Value::String(text.to_owned()));
        Ok(Value::Object(input))
    }

    /// The call for `rules.test`, explained in `lang`.
    ///
    /// # Errors
    /// [`TestProblem`] when the fields do not make a call.
    pub fn call(
        &self,
        session: Option<SessionId>,
        lang: &'static str,
    ) -> Result<TestCall, TestProblem> {
        let input = self.input()?;
        let project = self.project.trim();
        Ok(TestCall {
            agent: self.agent,
            tool: self.tool.trim().to_owned(),
            input,
            session,
            project: (!project.is_empty()).then(|| project.to_owned()),
            lang,
        })
    }
}
