//! Steps on the tool rules for check runs off screen: the chain comes from
//! `NAVAK_TEST_RULES_ACT` (`open,until:read,down,edit,dump`) and is read
//! only when the window runs off screen (`NAVAK_TEST_OFFSCREEN=1`), never in
//! a window on the owner's desktop.
//!
//! Steps: `open` shows the panel, `down` moves the cursor, `new` and `edit`
//! open the card, `focus` puts focus back into the list, `check:<command>` types a command into the check and runs
//! it, `until:read` and `until:answered` let frames pass until the list is
//! read or the check answered, `wait:<frames>`, `dump` prints the state. The
//! check prints `RULES step=…` lines (never a command's text) and, at the
//! end, `RULES failed=<misses>` and `RULES done`.

/// The variable holding the chain.
pub const CHAIN_ENV: &str = "NAVAK_TEST_RULES_ACT";

/// The most frames an `until:` step waits.
pub const UNTIL_FRAMES: u32 = 600;

/// One step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RulesStep {
    /// Show the panel.
    Open,
    /// Frames pass until the list is read.
    UntilRead,
    /// Frames pass until the check answered.
    UntilAnswered,
    /// The next rule.
    Down,
    /// A new rule's card.
    New,
    /// The card of the rule under the cursor.
    Edit,
    /// Type a command into the check and run it.
    Check(String),
    /// Put focus back into the list.
    Focus,
    /// Let frames pass.
    Wait(u32),
    /// Print the state.
    Dump,
}

impl RulesStep {
    /// Parses one step.
    pub fn parse(text: &str) -> Option<Self> {
        let (name, arg) = match text.split_once(':') {
            Some((name, arg)) => (name, Some(arg)),
            None => (text, None),
        };
        Some(match (name, arg) {
            ("open", None) => Self::Open,
            ("until", Some("read")) => Self::UntilRead,
            ("until", Some("answered")) => Self::UntilAnswered,
            ("down", None) => Self::Down,
            ("new", None) => Self::New,
            ("edit", None) => Self::Edit,
            ("focus", None) => Self::Focus,
            ("check", Some(command)) if !command.is_empty() => Self::Check(command.to_owned()),
            ("wait", Some(frames)) => Self::Wait(frames.parse().ok()?),
            ("dump", None) => Self::Dump,
            _ => return None,
        })
    }

    /// Parses a comma-separated chain; `None` when a step is not one.
    pub fn parse_chain(text: &str) -> Option<Vec<Self>> {
        text.split(',').map(Self::parse).collect()
    }

    /// The step for the output: a command as its length only.
    pub fn name(&self) -> String {
        match self {
            Self::Check(command) => format!("check({})", command.chars().count()),
            other => format!("{other:?}").to_lowercase(),
        }
    }
}

/// The chain of this run: only off screen, only when it parses.
pub fn from_env() -> Option<Vec<RulesStep>> {
    let offscreen = std::env::var("NAVAK_TEST_OFFSCREEN").is_ok_and(|value| value == "1");
    if !offscreen {
        return None;
    }
    let chain = std::env::var(CHAIN_ENV).ok()?;
    let steps = RulesStep::parse_chain(&chain);
    if steps.is_none() {
        println!("RULES note=\"{CHAIN_ENV} has a step that is not one\"");
    }
    steps
}

/// Where a run of steps is.
#[derive(Clone, Debug, Default)]
pub struct Run {
    /// The steps.
    pub steps: Vec<RulesStep>,
    /// The next step.
    pub next: usize,
    /// Frames the current `until:` or `wait:` has waited.
    pub frames: u32,
    /// Whether the run started.
    pub started: bool,
    /// `until:` steps that ran out of frames.
    pub failed: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_parses_and_a_bad_step_spoils_it() {
        assert_eq!(
            RulesStep::parse_chain("open,until:read,down,check:git push,wait:3,dump"),
            Some(vec![
                RulesStep::Open,
                RulesStep::UntilRead,
                RulesStep::Down,
                RulesStep::Check("git push".to_owned()),
                RulesStep::Wait(3),
                RulesStep::Dump,
            ])
        );
        assert_eq!(RulesStep::parse_chain("open,delete"), None);
        assert_eq!(RulesStep::parse_chain("check:"), None);
    }

    #[test]
    fn a_command_is_named_by_its_length_only() {
        assert_eq!(RulesStep::Check("rm -rf /".to_owned()).name(), "check(8)");
        assert_eq!(RulesStep::UntilRead.name(), "untilread");
    }
}
