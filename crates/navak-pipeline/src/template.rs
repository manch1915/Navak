//! The pipeline as data: `pipelines/reply.toml` and the checks a file must pass to load.

use std::fmt;

use serde::Deserialize;

use crate::error::TemplateError;

const BUILTIN_REPLY: &str = include_str!("../pipelines/reply.toml");

/// The file version this build reads.
pub const SUPPORTED_VERSION: u32 = 1;

/// The longest prompt a step may carry; it goes into a tool description on every session.
pub const MAX_PROMPT_CHARS: usize = 2_000;

/// The shortest duplicate window: a file cannot make a repeat within a day possible.
pub const MIN_DUPLICATE_WINDOW_HOURS: u32 = 24;
const MAX_DUPLICATE_WINDOW_HOURS: u32 = 24 * 30;
const MIN_VERIFY_WINDOW_MINUTES: u32 = 1;
const MAX_VERIFY_WINDOW_MINUTES: u32 = 24 * 60;

/// Who takes a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    /// The owner, in the card.
    Owner,
    /// The agent, through `propose_reply`.
    Agent,
    /// Navak itself.
    Engine,
}

impl fmt::Display for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Owner => "owner",
            Self::Agent => "agent",
            Self::Engine => "engine",
        })
    }
}

/// A step of the reply pipeline, in its fixed order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StepId {
    /// Every claim listed with a source.
    FactsListed,
    /// The agent proofread the text.
    Proofread,
    /// A Russian translation is there, unless the text is Russian.
    Translated,
    /// The owner went through the facts.
    OwnerCheckedFacts,
    /// The owner approved this very text.
    Approved,
    /// The text left, once.
    Sent,
    /// The channel shows it exactly once.
    Verified,
}

impl StepId {
    /// Every step, in order.
    pub const ALL: [StepId; 7] = [
        Self::FactsListed,
        Self::Proofread,
        Self::Translated,
        Self::OwnerCheckedFacts,
        Self::Approved,
        Self::Sent,
        Self::Verified,
    ];

    /// The stored and file name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FactsListed => "facts_listed",
            Self::Proofread => "proofread",
            Self::Translated => "translated",
            Self::OwnerCheckedFacts => "owner_checked_facts",
            Self::Approved => "approved",
            Self::Sent => "sent",
            Self::Verified => "verified",
        }
    }

    /// The step of a name, if this build knows it.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == name)
    }

    /// Who takes the step. Fixed in code: a file cannot hand approval to the agent.
    pub fn actor(self) -> Actor {
        match self {
            Self::FactsListed | Self::Proofread | Self::Translated => Actor::Agent,
            Self::OwnerCheckedFacts | Self::Approved => Actor::Owner,
            Self::Sent | Self::Verified => Actor::Engine,
        }
    }

    /// Whether a file may turn the step off. Approval, the send and its check stay on.
    pub fn can_be_disabled(self) -> bool {
        !matches!(self, Self::Approved | Self::Sent | Self::Verified)
    }
}

impl fmt::Display for StepId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One step as the file gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Which step.
    pub id: StepId,
    /// Whether the step must be done before approval (or, for the engine steps, at all).
    pub required: bool,
    /// What the agent is told to do, for agent steps.
    pub prompt: Option<String>,
}

/// A loaded and checked pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineTemplate {
    name: String,
    duplicate_window_secs: u64,
    verify_window_secs: u64,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTemplate {
    name: String,
    version: u32,
    duplicate_window_hours: u32,
    verify_window_minutes: u32,
    steps: Vec<RawStep>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStep {
    id: String,
    actor: Actor,
    #[serde(default = "yes")]
    required: bool,
    prompt: Option<String>,
}

fn yes() -> bool {
    true
}

impl PipelineTemplate {
    /// The built-in reply pipeline.
    pub fn builtin_reply() -> Result<Self, TemplateError> {
        Self::parse(BUILTIN_REPLY)
    }

    /// The text of the built-in file, for the owner to copy and change.
    pub fn builtin_reply_text() -> &'static str {
        BUILTIN_REPLY
    }

    /// Parses and checks a pipeline file.
    pub fn parse(text: &str) -> Result<Self, TemplateError> {
        let raw: RawTemplate =
            toml::from_str(text).map_err(|e| TemplateError::Syntax(e.message().to_owned()))?;
        if raw.version != SUPPORTED_VERSION {
            return Err(TemplateError::UnsupportedVersion(raw.version));
        }
        if raw.name.trim().is_empty() {
            return Err(TemplateError::NoName);
        }
        check_range(
            "duplicate_window_hours",
            raw.duplicate_window_hours,
            MIN_DUPLICATE_WINDOW_HOURS,
            MAX_DUPLICATE_WINDOW_HOURS,
        )?;
        check_range(
            "verify_window_minutes",
            raw.verify_window_minutes,
            MIN_VERIFY_WINDOW_MINUTES,
            MAX_VERIFY_WINDOW_MINUTES,
        )?;
        let steps = check_steps(raw.steps)?;
        Ok(Self {
            name: raw.name.trim().to_owned(),
            duplicate_window_secs: u64::from(raw.duplicate_window_hours) * 3_600,
            verify_window_secs: u64::from(raw.verify_window_minutes) * 60,
            steps,
        })
    }

    /// The pipeline name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// How long the same text to the same recipient is refused after a send.
    pub fn duplicate_window_secs(&self) -> u64 {
        self.duplicate_window_secs
    }

    /// How long after a send the channel is searched for the message.
    pub fn verify_window_secs(&self) -> u64 {
        self.verify_window_secs
    }

    /// Every step, in order.
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    /// Whether a step is required.
    pub fn requires(&self, id: StepId) -> bool {
        self.steps.iter().any(|s| s.id == id && s.required)
    }

    /// The prompt of a step, if any.
    pub fn prompt(&self, id: StepId) -> Option<&str> {
        self.steps
            .iter()
            .find(|s| s.id == id)
            .and_then(|s| s.prompt.as_deref())
    }
}

fn check_range(field: &'static str, value: u32, min: u32, max: u32) -> Result<(), TemplateError> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(TemplateError::WindowOutOfRange { field, min, max })
    }
}

fn check_steps(raw: Vec<RawStep>) -> Result<Vec<Step>, TemplateError> {
    let mut steps: Vec<Step> = Vec::with_capacity(raw.len());
    for item in raw {
        let id = StepId::parse(item.id.trim()).ok_or(TemplateError::UnknownStep(item.id))?;
        if steps.iter().any(|s| s.id == id) {
            return Err(TemplateError::DuplicateStep(id));
        }
        if steps.last().is_some_and(|s| s.id > id) {
            return Err(TemplateError::OutOfOrder(id));
        }
        if item.actor != id.actor() {
            return Err(TemplateError::WrongActor {
                step: id,
                expected: id.actor(),
                found: item.actor,
            });
        }
        if !item.required && !id.can_be_disabled() {
            return Err(TemplateError::CannotDisable(id));
        }
        let prompt = item
            .prompt
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty());
        if let Some(p) = &prompt
            && p.chars().count() > MAX_PROMPT_CHARS
        {
            return Err(TemplateError::PromptTooLong(id));
        }
        if id.actor() == Actor::Agent && item.required && prompt.is_none() {
            return Err(TemplateError::NoPrompt(id));
        }
        steps.push(Step {
            id,
            required: item.required,
            prompt,
        });
    }
    if let Some(missing) = StepId::ALL
        .into_iter()
        .find(|id| !steps.iter().any(|s| s.id == *id))
    {
        return Err(TemplateError::MissingStep(missing));
    }
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin_with(from: &str, to: &str) -> String {
        let text = PipelineTemplate::builtin_reply_text();
        assert!(text.contains(from), "fixture text not found: {from}");
        text.replacen(from, to, 1)
    }

    #[test]
    fn builtin_loads_with_every_step_required() {
        let t = PipelineTemplate::builtin_reply().unwrap();
        assert_eq!(t.name(), "reply");
        assert_eq!(t.duplicate_window_secs(), 24 * 3_600);
        assert_eq!(t.verify_window_secs(), 600);
        let ids: Vec<_> = t.steps().iter().map(|s| s.id).collect();
        assert_eq!(ids, StepId::ALL);
        assert!(StepId::ALL.iter().all(|id| t.requires(*id)));
        assert!(t.prompt(StepId::FactsListed).is_some());
        assert!(t.prompt(StepId::Approved).is_none());
    }

    #[test]
    fn agent_cannot_be_given_approval() {
        let text = builtin_with(
            "id = \"approved\"\nactor = \"owner\"",
            "id = \"approved\"\nactor = \"agent\"",
        );
        assert_eq!(
            PipelineTemplate::parse(&text),
            Err(TemplateError::WrongActor {
                step: StepId::Approved,
                expected: Actor::Owner,
                found: Actor::Agent,
            })
        );
    }

    #[test]
    fn approval_send_and_check_cannot_be_turned_off() {
        for id in ["approved", "sent", "verified"] {
            let actor = StepId::parse(id).unwrap().actor();
            let text = builtin_with(
                &format!("id = \"{id}\"\nactor = \"{actor}\"\nrequired = true"),
                &format!("id = \"{id}\"\nactor = \"{actor}\"\nrequired = false"),
            );
            assert_eq!(
                PipelineTemplate::parse(&text),
                Err(TemplateError::CannotDisable(StepId::parse(id).unwrap()))
            );
        }
    }

    #[test]
    fn owner_may_turn_off_proofreading() {
        let text = builtin_with(
            "id = \"proofread\"\nactor = \"agent\"\nrequired = true",
            "id = \"proofread\"\nactor = \"agent\"\nrequired = false",
        );
        let t = PipelineTemplate::parse(&text).unwrap();
        assert!(!t.requires(StepId::Proofread));
        assert!(t.requires(StepId::FactsListed));
    }

    #[test]
    fn duplicate_window_below_a_day_is_refused() {
        let text = builtin_with("duplicate_window_hours = 24", "duplicate_window_hours = 1");
        assert!(matches!(
            PipelineTemplate::parse(&text),
            Err(TemplateError::WindowOutOfRange {
                field: "duplicate_window_hours",
                ..
            })
        ));
    }

    #[test]
    fn missing_unknown_repeated_and_reordered_steps_are_refused() {
        let missing = builtin_with(
            "[[steps]]\nid = \"verified\"\nactor = \"engine\"\nrequired = true\n",
            "",
        );
        assert_eq!(
            PipelineTemplate::parse(&missing),
            Err(TemplateError::MissingStep(StepId::Verified))
        );

        let unknown = builtin_with("id = \"proofread\"", "id = \"spellcheck\"");
        assert_eq!(
            PipelineTemplate::parse(&unknown),
            Err(TemplateError::UnknownStep("spellcheck".into()))
        );

        let repeated = format!(
            "{}\n[[steps]]\nid = \"verified\"\nactor = \"engine\"\n",
            PipelineTemplate::builtin_reply_text()
        );
        assert_eq!(
            PipelineTemplate::parse(&repeated),
            Err(TemplateError::DuplicateStep(StepId::Verified))
        );

        let reordered = format!(
            "name = \"x\"\nversion = 1\nduplicate_window_hours = 24\nverify_window_minutes = 10\n{}",
            StepId::ALL
                .iter()
                .rev()
                .map(|id| format!(
                    "[[steps]]\nid = \"{id}\"\nactor = \"{}\"\nprompt = \"p\"\n",
                    id.actor()
                ))
                .collect::<String>()
        );
        assert_eq!(
            PipelineTemplate::parse(&reordered),
            Err(TemplateError::OutOfOrder(StepId::Sent))
        );
    }

    #[test]
    fn required_agent_step_needs_a_prompt() {
        let text = format!(
            "name = \"x\"\nversion = 1\nduplicate_window_hours = 24\nverify_window_minutes = 10\n{}",
            StepId::ALL
                .iter()
                .map(|id| format!("[[steps]]\nid = \"{id}\"\nactor = \"{}\"\n", id.actor()))
                .collect::<String>()
        );
        assert_eq!(
            PipelineTemplate::parse(&text),
            Err(TemplateError::NoPrompt(StepId::FactsListed))
        );
    }

    #[test]
    fn version_name_and_unknown_fields_are_checked() {
        assert_eq!(
            PipelineTemplate::parse(&builtin_with("version = 1", "version = 2")),
            Err(TemplateError::UnsupportedVersion(2))
        );
        assert_eq!(
            PipelineTemplate::parse(&builtin_with("name = \"reply\"", "name = \" \"")),
            Err(TemplateError::NoName)
        );
        assert!(matches!(
            PipelineTemplate::parse(&builtin_with(
                "version = 1",
                "version = 1\nauto_send = true"
            )),
            Err(TemplateError::Syntax(_))
        ));
    }

    #[test]
    fn overlong_prompt_is_refused() {
        let long = "x".repeat(MAX_PROMPT_CHARS + 1);
        let text = builtin_with(
            "id = \"translated\"\nactor = \"agent\"\nrequired = true\nprompt = \"",
            &format!("id = \"translated\"\nactor = \"agent\"\nrequired = true\nprompt = \"{long}"),
        );
        assert_eq!(
            PipelineTemplate::parse(&text),
            Err(TemplateError::PromptTooLong(StepId::Translated))
        );
    }
}
