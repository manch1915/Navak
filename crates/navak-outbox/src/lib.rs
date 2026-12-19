//! Which outward action a shell command takes, read from the command text alone.
//!
//! Navak holds every action that leaves the machine on the owner's behalf (a push, a pull
//! request, a release, a deploy, a message) until a person confirms it. This crate is the
//! first step of that check: given a command line and the shell that will run it, it says
//! which [`Class`] the command belongs to, which rule decided it and which words of the
//! command the decision rests on.
//!
//! - The command is split into words the way `bash`/`sh`, `cmd.exe` or PowerShell would
//!   split it ([`Shell`]): quotes, escapes, chains (`&&`, `||`, `;`, `|`), substitutions and
//!   line continuations. Wrapping shells and launchers (`bash -c`, `cmd /c`,
//!   `powershell -Command` and `-EncodedCommand`, `wsl`, `env`, `sudo`, `xargs`, `nohup`,
//!   `time`, ...) are opened and the inner command is read.
//! - The program name loses its folder, its `.exe`/`.cmd`/`.bat` ending and its case.
//!   Options before a subcommand (`git -C . push`, `gh --repo o/r pr create`) are skipped by
//!   the program's own option list.
//! - The classes come from rules written as data ([`RuleSet`]); the built-in rules live in
//!   `rules/default.toml`, and every rule carries `match` and `not_match` examples that are
//!   run when the rules are loaded.
//! - Anything that cannot be read with certainty (an unclosed quote, `eval`, a variable in
//!   place of the program or the subcommand, an `-EncodedCommand` that does not decode, an
//!   unknown git subcommand such as an alias) is [`Class::Unknown`]. [`Class::Safe`] is only
//!   what a rule lists explicitly.
//!
//! Calls of MCP tools are read the same way from the server name, the tool name and the
//! arguments ([`McpRuleSet`], rules in `rules/mcp.toml`). The server's own annotations only
//! ever make a decision stricter.
//!
//! Reading text is a heuristic, not a boundary: a project script that pushes on its own
//! (`./release.sh`) is `Unknown`, not `GitPush`. The crate does no input or output, and the
//! command text never appears in its errors.

#![warn(missing_docs)]

mod classify;
mod env_set;
mod lex;
mod matcher;
mod mcp;
mod mcp_rules;
mod nested;
mod policy;
mod policy_cli;
mod policy_file;
mod policy_match;
mod policy_owner;
mod rules;
mod wrappers;

pub use mcp::{McpCall, McpVerdict, OutboundCard, ToolHints};
pub use mcp_rules::McpRuleSet;
pub use policy::{
    Action, Context, Decision, Lang, PolicyRule, PolicySet, Reason, RememberError, Request,
    RuleRef, Scope, Source, Subject, ToolTarget, canonical_tool, decide, remember,
};
pub use policy_cli::{claude_deny_rules, codex_deny_config};
pub use policy_file::{PolicyError, PolicyExample};
pub use policy_match::{ArgPattern, CommandPattern};
pub use policy_owner::{OwnerRule, OwnerRules};
pub use rules::{RuleSet, RulesError};

use serde::Deserialize;

/// The shell that will run a command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Shell {
    /// `bash` or `sh`, including Git Bash and WSL.
    Posix,
    /// `cmd.exe`.
    Cmd,
    /// Windows PowerShell 5.1 or PowerShell 7.
    #[serde(rename = "powershell")]
    PowerShell,
}

/// What a command does, as far as leaving the machine is concerned.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Class {
    /// Listed by a rule as taking no outward action.
    Safe,
    /// Could not be read with certainty, or no rule lists it.
    Unknown,
    /// Sends commits or tags to a remote: `git push`.
    GitPush,
    /// Opens, merges or changes a pull request.
    PullRequest,
    /// Publishes a package, an image, a release or a public comment.
    Publish,
    /// Changes a remote system: a deploy, a remote shell, infrastructure.
    Deploy,
    /// Sends a message or data to someone: mail, chat, a web request that writes.
    Message,
    /// Posts to a public feed, forum or social network.
    Post,
    /// Comments, reviews or files an issue in a tracker others read.
    Comment,
    /// A class a rule file added beyond the built-in ones; treated as outward.
    Other(String),
}

impl Class {
    /// The name used in rule files: `safe`, `git_push`, `pull_request`, ...
    pub fn name(&self) -> &str {
        match self {
            Self::Safe => "safe",
            Self::Unknown => "unknown",
            Self::GitPush => "git_push",
            Self::PullRequest => "pull_request",
            Self::Publish => "publish",
            Self::Deploy => "deploy",
            Self::Message => "message",
            Self::Post => "post",
            Self::Comment => "comment",
            Self::Other(name) => name,
        }
    }

    /// Whether the class is an action that leaves the machine.
    pub fn is_outward(&self) -> bool {
        !matches!(self, Self::Safe | Self::Unknown)
    }

    /// Safe, then unknown, then every outward class.
    fn rank(&self) -> u8 {
        match self {
            Self::Safe => 0,
            Self::Unknown => 1,
            _ => 2,
        }
    }

    /// Whether `self` is stricter than `other`.
    pub fn is_stricter_than(&self, other: &Self) -> bool {
        self.rank() > other.rank()
    }
}

/// Why the lexer could not read a command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParseError {
    /// A quote is opened and never closed.
    UnclosedQuote,
    /// `$(`, `${`, a backtick or a group is opened and never closed.
    UnclosedSubstitution,
    /// A `)` or `}` closes nothing.
    Unbalanced,
    /// Syntax this crate does not read: `case`, function definitions, substitutions inside
    /// here-documents and parameter expansions.
    Unsupported,
    /// Substitutions and wrapped shells are nested too deep.
    TooDeep,
    /// The command line is longer than [`MAX_COMMAND_BYTES`].
    TooLong,
}

/// Longest command line that is read; a longer one is [`Class::Unknown`].
pub const MAX_COMMAND_BYTES: usize = 1024 * 1024;

/// Why a part of a command is [`Class::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnknownReason {
    /// The command line could not be read.
    Parse(ParseError),
    /// Nothing to run.
    Empty,
    /// The program name is a variable, a substitution or a pattern.
    DynamicProgram,
    /// The subcommand is a variable, a substitution or a pattern.
    DynamicSubcommand,
    /// An option before the subcommand is not in the program's option list, so where the
    /// subcommand starts is not known.
    UnknownOption,
    /// No rule lists this program or subcommand.
    NotListed,
    /// A rule lists the program as safe, but an option or argument of this command turns
    /// that rule off (`find -exec`, `rg --pre`, `git grep -O`): the program may run another
    /// one. The evidence names the word.
    UnsafeArgument,
    /// The program lists the subcommands it has and this is none of them: for git it may be
    /// an alias or a `git-<name>` program, either of which can run anything.
    UnknownSubcommand,
    /// The command runs text built at run time or another file: `eval`, `source`,
    /// `Invoke-Expression`, `Start-Process`, `bash script.sh`, `pwsh -File`; a cmd line
    /// whose `%NAME%` is expanded before the line is split into commands; a package runner
    /// (`npx`, `pnpm dlx`) that may download the program it starts.
    Indirect,
    /// `-EncodedCommand` that is not valid Base64 of UTF-16 text.
    EncodedCommand,
    /// A redirection to `/dev/tcp`, `/dev/udp` or a network path (`\host\share`) opens a
    /// network connection; a redirection to a target only known at run time (`> "$T"`) may
    /// be one. The evidence is `…` for the latter.
    NetworkRedirect,
    /// A word names a file on another machine (`\host\share`, `//host/share`): Windows
    /// opens it over SMB or WebDAV.
    NetworkPath,
    /// An option that changes what the program runs (`git -c`, `--exec-path`).
    UnsafeOption,
    /// An environment variable that changes what the program runs (`GIT_*`).
    UnsafeEnvironment,
    /// The program is named by a relative path, so it may be a project file.
    RelativeProgram,
    /// The program is named by an absolute path, so it may be any file with a known name
    /// (`C:/tmp/cargo.exe`).
    AbsoluteProgram,
    /// A wrapper (`sudo`, `env`, `timeout`, ...) got an option it does not know.
    WrapperOption,
    /// An MCP tool name looks like a write (`create_*`, `update_*`, ...) and no rule lists it.
    WriteLikeName,
    /// A rule lists the MCP tool as reading only, but the server marks it as writing
    /// (`readOnlyHint: false` or `destructiveHint: true`), and only the stricter side counts.
    ServerHint,
}

/// The decision for one simple command inside a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// The class of this simple command.
    pub class: Class,
    /// The id of the rule that decided it; none for [`Class::Unknown`].
    pub rule: Option<String>,
    /// Every rule that fired on this simple command, the deciding one included.
    pub matched: Vec<String>,
    /// The words the decision rests on, for the confirmation card: the program, the
    /// subcommand and the options a rule matched. A piece only known at run time shows as `…`.
    pub evidence: Vec<String>,
    /// Wrappers opened on the way, outermost first: `["bash", "sudo"]`.
    pub via: Vec<String>,
    /// Why the part is unknown.
    pub reason: Option<UnknownReason>,
    /// The program and its words after the wrappers were opened; none when no program was
    /// reached (the line could not be read, the program is a variable, a wrapper refused).
    pub command: Option<CommandWords>,
}

impl Part {
    fn unknown(reason: UnknownReason, via: &[String], evidence: Vec<String>) -> Self {
        Self {
            class: Class::Unknown,
            rule: None,
            matched: Vec::new(),
            evidence,
            via: via.to_vec(),
            reason: Some(reason),
            command: None,
        }
    }
}

/// One word of a command as the shell will pass it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arg {
    /// The text after quote removal; a piece only known at run time shows as `…`.
    pub text: String,
    /// Whether part of the word is only known at run time.
    pub dynamic: bool,
}

/// The words of one simple command, for matching rules by words rather than by text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandWords {
    /// The program name: no folder, no `.exe`, lower case.
    pub program: String,
    /// Every argument in order.
    pub args: Vec<Arg>,
    /// Indices in `args` of the words that are not options or option values: the
    /// subcommand words first.
    pub positionals: Vec<usize>,
    /// How many of the leading `positionals` are known to be positionals; after an option
    /// whose arity is unknown, a word may be that option's value.
    pub certain: usize,
    /// Names of the variables set for this command before it (`X=1 git push`, `env X=1`,
    /// `env -u X`).
    pub env: Vec<String>,
}

/// The decision for a whole command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// The strictest class among the parts.
    pub class: Class,
    /// Every simple command that was read, in the order they were found.
    pub parts: Vec<Part>,
}

impl Verdict {
    /// The part that gave the verdict its class: the first part with the strictest class.
    pub fn deciding_part(&self) -> Option<&Part> {
        self.parts.iter().find(|p| p.class == self.class)
    }

    /// Whether any part is [`Class::Unknown`], even if another part is stricter.
    pub fn has_unknown(&self) -> bool {
        self.parts.iter().any(|p| p.class == Class::Unknown)
    }
}
