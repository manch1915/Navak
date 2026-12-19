//! Command-line arguments of `navak`.

use std::path::PathBuf;

pub(crate) use crate::session_list::SessionsArgs;
use clap::{Args, Parser, Subcommand, ValueEnum};
use navak_agents::claude::PermissionMode;
use navak_core::model::{AgentKind, SummaryOrder};
use navak_ipc::SummaryView;

#[derive(Parser)]
#[command(name = "navak", version, about = "Console client for Navak")]
pub(crate) struct Cli {
    /// Never start the engine automatically; fail when it is not running.
    #[arg(long, global = true)]
    pub(crate) no_autostart: bool,
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Print where Navak keeps its files.
    Paths,
    /// Check the local Claude Code installation: path, version and login.
    Doctor {
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Inspect the browser helper's local registration.
    Browser {
        #[command(subcommand)]
        action: BrowserAction,
    },
    /// Serve the local desktop consent tool over MCP stdio inside a session job.
    DesktopMcp {
        #[arg(long)]
        session: String,
        #[arg(long, hide = true)]
        worker: bool,
    },
    /// Inspect and manage signed local plugins.
    Plugins {
        #[command(subcommand)]
        action: crate::plugins::PluginAction,
        /// Print the full result as JSON.
        #[arg(long, global = true)]
        json: bool,
    },
    /// Hold a conversation with Claude Code directly, without the engine.
    Chat(ChatArgs),
    /// Start, stop and inspect the background engine.
    Engine {
        #[command(subcommand)]
        action: EngineAction,
    },
    /// List sessions, most recently active first.
    Sessions(SessionsArgs),
    /// Create a session, optionally with its first message.
    New(NewArgs),
    /// Queue a message for a session.
    Send(SendArgs),
    /// Watch a session and type messages to it; Ctrl+C detaches.
    Attach(AttachArgs),
    /// Print a session's conversation from its transcript, newest page first.
    Transcript(TranscriptArgs),
    /// Print a session's numbered live events; after a lost connection (or
    /// with --after) the missed ones come first.
    Watch(WatchArgs),
    /// Show or change a session's message queue.
    Queue(QueueArgs),
    /// The slash commands and skills of a session, as the `/` menu shows them.
    Commands(CommandsArgs),
    /// Stop the running turn of a session; the rest of its queue pauses
    /// unless --resume-queue.
    Interrupt(InterruptArgs),
    /// Change the model, effort, permission mode or MCP profile of a
    /// session: a live one takes what it can at once, the rest applies from
    /// its next start.
    Configure(ConfigureArgs),
    /// A session's settings as stored, beside what its live process runs
    /// with: they differ after a change the process could not take at once.
    Settings(SettingsArgs),
    /// The models an agent offers and their effort levels.
    Models(ModelsArgs),
    /// The permission modes of an agent, strictest first, with how much
    /// each lets it do without asking.
    Modes(ModesArgs),
    /// Check a command as an ACP agent (OpenCode, Gemini CLI): what it says
    /// it can do; with --add, keep it as an agent for new sessions.
    Acp(AcpArgs),
    /// Forget an agent added with `navak acp --add`; its sessions stay and no
    /// longer start.
    AcpRemove(AcpRemoveArgs),
    /// Requests of agents waiting for you: permissions, questions, plans.
    Requests(RequestsArgs),
    /// Answer a request of an agent (see `navak requests`).
    Answer(AnswerArgs),
    /// Print the whole tool input of a waiting request as JSON, also one
    /// too large for `navak requests` to show.
    RequestInput(RequestInputArgs),
    /// Stop a session's process now; it wakes on the next message.
    Sleep(IdArg),
    /// Kill a session's processes at once, without waiting for a clean exit:
    /// the running turn ends interrupted and the queue pauses. The next
    /// message starts the session again.
    Kill(IdArg),
    /// Forget a session (its transcript stays on disk).
    Rm(IdArg),
    /// The session list as the window shows it: light rows, page by page.
    Summaries(SummariesArgs),
    /// Keep a session at the top of the list.
    Pin(IdArg),
    /// Stop keeping a session at the top of the list.
    Unpin(IdArg),
    /// Move a session to the archive; an idle one is put to sleep first.
    Archive(IdArg),
    /// Take a session out of the archive.
    Unarchive(IdArg),
    /// Give a session your own title; without a title, return to the automatic one.
    Rename(RenameArgs),
    /// Mark the last finished turn of a session as seen.
    Read(IdArg),
    /// Memory of the engine and of every live session's processes.
    Ps(JsonArg),
    /// The index of the agents' own history.
    History {
        #[command(subcommand)]
        action: HistoryAction,
    },
    /// The shared MCP gateway: servers, call log, profiles, secrets.
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// Worktrees Navak made for sessions: list, create, remove.
    Worktree {
        #[command(subcommand)]
        action: WorktreeAction,
    },
    /// The working tree of a session: status, diff, staging and discarding
    /// hunks, commit, branches. Nothing reaches a remote.
    Git {
        #[command(subcommand)]
        action: GitAction,
    },
    /// The file tree of a session's folder: list a directory, read a file,
    /// watch a directory for changes.
    Files {
        #[command(subcommand)]
        action: FilesAction,
    },
    /// Hand a session over to another agent: show the summary, and with
    /// `--yes` create the new session with it as the first message.
    Handoff(HandoffArgs),
    /// Terminals of a session: open a shell in its folder, type into it, show
    /// its screen, list and close terminals.
    Term {
        #[command(subcommand)]
        action: TermAction,
    },
    /// Review the diff of a session's folder by two agents: show what it would
    /// take, and with `--yes` run it and print "finding → verdict → evidence".
    Review(ReviewArgs),
    /// Actions waiting for your decision before they leave the machine: list, show,
    /// approve, reject.
    Outbox {
        #[command(subcommand)]
        action: OutboxAction,
    },
    /// Tasks that run on a schedule: list, show, add, switch on or off, start now,
    /// delete, runs, and import from Claude Desktop.
    Schedule {
        #[command(subcommand)]
        action: ScheduleAction,
    },
    /// Search the text of past sessions of every agent; `--status` shows how far
    /// indexing got, `--rebuild` builds the index again.
    Search(SearchArgs),
    /// The agents' subscription limits: how much of each window is used, how old the
    /// data is, and whether queued messages wait for a reset.
    Limits {
        /// Print the limits as JSON.
        #[arg(long)]
        json: bool,
    },
    /// The tool rules: allow, ask or deny for tools and commands of both agents. List
    /// them, save them from a file, delete one, or test what happens to a call.
    Rules {
        #[command(subcommand)]
        action: RulesAction,
    },
    /// The skills of Claude Code and Codex: list them, switch one, search the catalog,
    /// preview a skill with every file and the safety scan, then install that preview.
    Skills {
        #[command(subcommand)]
        action: SkillsAction,
    },
    /// The notes folder set in the engine's settings: list, search and read notes, or
    /// save a quick note.
    Notes {
        #[command(subcommand)]
        action: NotesAction,
    },
    /// Replies to clients: start one from a draft, take its steps, approve the text you
    /// read. An approved reply waits in the outbox for your approval of the send.
    Replies {
        #[command(subcommand)]
        action: crate::replies::RepliesAction,
    },
    /// The processes of sessions: end one of them, or watch the snapshots the engine sends.
    Resources {
        #[command(subcommand)]
        action: crate::replies::ResourcesAction,
    },
    /// The compatibility check after an update of the agent CLI.
    Compat {
        #[command(subcommand)]
        action: crate::tails::CompatAction,
    },
    /// Pull requests through `gh`: view one; creating one and pushing only wait in the
    /// outbox for your approval.
    Gh {
        #[command(subcommand)]
        action: crate::tails::GhAction,
    },
    /// Write Codex's own `config.toml` through Codex, after a copy of it is made.
    CodexConfig {
        #[command(subcommand)]
        action: crate::tails::CodexConfigAction,
    },
    /// The agents' instruction files (`CLAUDE.md`, `AGENTS.md`) of a session's project or
    /// the global ones: print one, or replace it with stdin (a `.bak` keeps the old text).
    Instructions {
        /// `AGENTS.md` instead of `CLAUDE.md`.
        #[arg(long)]
        agents: bool,
        /// The session whose project folder holds the file; the global file without it.
        #[arg(long)]
        session: Option<String>,
        /// Replace the file with stdin, when it still has this fingerprint (empty: new).
        #[arg(long)]
        write_base: Option<String>,
    },
    /// Model providers: the agents' own sign-ins and the APIs you added. List them, add
    /// or edit one, store or delete its key (read hidden or from stdin, never an
    /// argument), check it, read its models, choose the default.
    Providers {
        #[command(subcommand)]
        action: ProvidersAction,
    },
}

/// What to do with model providers.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum ProvidersAction {
    /// Every provider with its state; `*` marks the one new sessions get.
    List {
        /// Print the list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Add a provider of your own; its id is made from the name.
    Add(ProviderFields),
    /// Change a provider of your own; what is not given stays.
    Edit {
        /// The provider's id (`p-…`).
        id: String,
        #[command(flatten)]
        fields: ProviderFields,
    },
    /// Store the provider's key for its address, read from a hidden prompt or stdin.
    Key {
        /// The provider's id.
        id: String,
        /// Delete the stored key instead.
        #[arg(long)]
        clear: bool,
    },
    /// Delete a provider of your own; without --yes only counts what names it.
    Rm {
        /// The provider's id.
        id: String,
        /// Delete it.
        #[arg(long)]
        yes: bool,
    },
    /// Check the provider: a built-in one by its sign-in, one of your own by a request of
    /// one token.
    Test {
        /// The provider's id.
        id: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// The provider's own model list, read from its API; nothing is stored.
    Models {
        /// The provider's id.
        id: String,
        /// Print the list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Choose the provider new sessions get.
    Default {
        /// The provider's id.
        id: String,
    },
}

/// The wire API of a provider of your own.
#[derive(ValueEnum, Debug, Clone, Copy)]
pub(crate) enum ProviderCompat {
    /// Anthropic Messages, run through Claude Code.
    Anthropic,
    /// OpenAI Responses, run through Codex.
    OpenaiResponses,
}

/// The description of a provider of your own.
#[derive(Args, Debug, Clone)]
pub(crate) struct ProviderFields {
    /// Name to show.
    #[arg(long)]
    pub(crate) name: Option<String>,
    /// Wire API (default for a new provider: anthropic).
    #[arg(long, value_enum)]
    pub(crate) compat: Option<ProviderCompat>,
    /// API address: https, or http to this computer.
    #[arg(long)]
    pub(crate) url: Option<String>,
    /// The model a new session gets.
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Where Claude Code's small model and background requests go.
    #[arg(long)]
    pub(crate) fast_model: Option<String>,
    /// The model of subagents.
    #[arg(long)]
    pub(crate) subagent_model: Option<String>,
    /// The provider's own model list address, on the same host.
    #[arg(long)]
    pub(crate) models_url: Option<String>,
    /// Send the key as `x-api-key` instead of a bearer token (Anthropic only).
    #[arg(long)]
    pub(crate) x_api_key: bool,
    /// Claude Code's short system prompt.
    #[arg(long)]
    pub(crate) simple_prompt: Option<bool>,
    /// Keep Claude Code from sending experimental beta headers.
    #[arg(long)]
    pub(crate) no_betas: Option<bool>,
    /// Allow plain http to the local network.
    #[arg(long)]
    pub(crate) insecure_http: Option<bool>,
    /// May be picked as the second reviewer without asking.
    #[arg(long)]
    pub(crate) reviewer: Option<bool>,
    /// Also store the key, read from a hidden prompt or stdin.
    #[arg(long)]
    pub(crate) with_key: bool,
}

/// What to do with notes.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum NotesAction {
    /// The notes, newest first.
    List {
        /// Only this folder of the notes folder.
        #[arg(long)]
        folder: Option<String>,
        /// Notes on the page.
        #[arg(long)]
        limit: Option<u32>,
        /// Notes to skip.
        #[arg(long)]
        offset: Option<u32>,
        /// Print the list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Notes with every word in the title, tags or text.
    Search {
        /// The words.
        #[arg(required = true)]
        query: Vec<String>,
        /// Most hits.
        #[arg(long)]
        limit: Option<u32>,
        /// Print the hits as JSON.
        #[arg(long)]
        json: bool,
    },
    /// One note's text.
    Read {
        /// Path from the notes folder, ending in `.md`.
        path: String,
        /// Print the note with its fields and fingerprint as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Save text as a new note; secrets are masked first.
    Capture {
        /// The text, or `-` (or nothing) for stdin.
        text: Option<String>,
        /// The title; proposed from the first line when absent.
        #[arg(long)]
        title: Option<String>,
        /// The folder inside the notes folder.
        #[arg(long)]
        folder: Option<String>,
        /// A tag; repeat for more.
        #[arg(long)]
        tag: Vec<String>,
        /// The session the text comes from.
        #[arg(long)]
        session: Option<String>,
        /// Only show what would be saved.
        #[arg(long)]
        preview: bool,
    },
}

/// What to do with skills.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum SkillsAction {
    /// The skills both agents see, global and of a project folder, with their state.
    List {
        /// The project folder; only global skills without it.
        #[arg(long)]
        cwd: Option<String>,
        /// Print the list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Switch one listed skill in its agent's own settings.
    Set {
        /// The agent.
        #[arg(long, value_enum, default_value = "claude")]
        agent: RuleAgent,
        /// The skill's name.
        name: String,
        /// `on`, `name-only`, `user-invocable-only` or `off` (Codex: `on` or `off`).
        state: String,
        /// Write the project's settings (`.claude/settings.local.json`); needs `--cwd`.
        #[arg(long)]
        project: bool,
        /// The project folder.
        #[arg(long)]
        cwd: Option<String>,
        /// Codex: switch only the copy with this `SKILL.md`.
        #[arg(long)]
        skill_md: Option<String>,
    },
    /// Search the public skill catalog.
    Search {
        /// What to look for.
        query: String,
        /// Print the results as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Download a skill at one commit and show every file and what the scan found.
    /// Nothing is installed.
    Preview {
        /// The repository, `owner/name`.
        repo: String,
        /// The skill's id in the catalog (its folder name).
        #[arg(long)]
        skill: Option<String>,
        /// The skill folder inside the repository, in place of `--skill`.
        #[arg(long)]
        path: Option<String>,
        /// A full commit id; the default branch's commit when absent.
        #[arg(long)]
        commit: Option<String>,
        /// Print the preview as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Install a preview, repeating the hash it showed.
    Install {
        /// The preview's id.
        preview_id: String,
        /// The hash the preview showed.
        #[arg(long)]
        hash: String,
        /// Whose skills folder gets it.
        #[arg(long, value_enum, default_value = "claude")]
        agent: RuleAgent,
        /// The project's skills folder instead of the personal one; needs `--cwd`.
        #[arg(long)]
        project: bool,
        /// The project folder.
        #[arg(long)]
        cwd: Option<String>,
        /// Replace a skill of the same name.
        #[arg(long)]
        overwrite: bool,
        /// Install although the preview found something of high severity.
        #[arg(long)]
        accept_risks: bool,
    },
}

/// What to do with tool rules.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum RulesAction {
    /// Every rule, built-in and the owner's; broken ones with their problem.
    List {
        /// Print the list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Add or replace rules from a rule file (`version = 1` and `[[rule]]` tables).
    Save {
        /// The file, or `-` for stdin.
        file: String,
    },
    /// Delete one of the owner's rules.
    Delete {
        /// The rule's id.
        id: String,
    },
    /// What would happen to a call, and why. Nothing runs.
    Test(RulesTestArgs),
}

/// The agent a tested call is of.
#[derive(ValueEnum, Debug, Clone, Copy)]
pub(crate) enum RuleAgent {
    /// Claude Code.
    Claude,
    /// Codex.
    Codex,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct RulesTestArgs {
    /// The agent.
    #[arg(long, value_enum, default_value = "claude")]
    pub(crate) agent: RuleAgent,
    /// The tool as the agent names it; the agent's shell tool when absent.
    #[arg(long)]
    pub(crate) tool: Option<String>,
    /// A shell command.
    #[arg(long)]
    pub(crate) command: Option<String>,
    /// The tool's input as JSON, in place of `--command`.
    #[arg(long)]
    pub(crate) input: Option<String>,
    /// The session, for its folder and rules scoped to it.
    #[arg(long)]
    pub(crate) session: Option<String>,
    /// The project folder when no session is given.
    #[arg(long)]
    pub(crate) project: Option<String>,
    /// `ru` or `en` for the explanation.
    #[arg(long)]
    pub(crate) lang: Option<String>,
    /// Print the result as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

/// Where `--remember` keeps a rule.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RememberWhere {
    /// This session only.
    Session,
    /// Every session in this project folder.
    Project,
}

/// What to do with scheduled tasks.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum ScheduleAction {
    /// Every task.
    List {
        /// Print the list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// One task with its latest runs.
    Show {
        /// The task's id.
        id: i64,
        /// Print it as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Add a task.
    Add(Box<ScheduleAddArgs>),
    /// Switch a task on: it starts at its times from now on.
    Enable {
        /// The task's id.
        id: i64,
    },
    /// Switch a task off.
    Disable {
        /// The task's id.
        id: i64,
    },
    /// Start a task now, whether it is on or not.
    Run {
        /// The task's id.
        id: i64,
        /// Print the run as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Delete a task and its runs.
    Delete {
        /// The task's id.
        id: i64,
    },
    /// Runs, newest first.
    Runs {
        /// Only runs of this task.
        #[arg(long)]
        task: Option<i64>,
        /// Most runs.
        #[arg(long)]
        limit: Option<u32>,
        /// The next page, as the previous page said.
        #[arg(long)]
        before: Option<i64>,
        /// Print the page as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show Claude Desktop's scheduled tasks; with `--yes`, import them switched off.
    Import {
        /// Folder names of the tasks to import; none imports every task not imported
        /// before.
        folders: Vec<String>,
        /// Import, after they were shown.
        #[arg(long)]
        yes: bool,
        /// Print the preview or the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Arguments of `navak schedule add`.
#[derive(Args, Debug, Clone)]
pub(crate) struct ScheduleAddArgs {
    /// The task's name.
    #[arg(long)]
    pub(crate) name: String,
    /// Five-field cron expression, such as "0 9 * * 1-5".
    #[arg(long)]
    pub(crate) cron: String,
    /// IANA time zone the expression is read in, such as Asia/Yerevan.
    #[arg(long)]
    pub(crate) zone: String,
    /// The folder the agent runs in.
    #[arg(long)]
    pub(crate) cwd: String,
    /// The prompt; `-` reads it from standard input.
    #[arg(long)]
    pub(crate) prompt: String,
    /// The agent: claude or codex.
    #[arg(long, default_value = "claude")]
    pub(crate) agent: String,
    /// Model alias or id.
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Permission mode in the agent's vocabulary (default: the agent's normal mode,
    /// which asks).
    #[arg(long)]
    pub(crate) mode: Option<String>,
    /// Longest a run may take, in minutes.
    #[arg(long)]
    pub(crate) max_minutes: Option<u32>,
    /// Most agent turns a run may take.
    #[arg(long)]
    pub(crate) max_turns: Option<u32>,
    /// How many days back a missed start time is still caught up, once (default 7).
    #[arg(long)]
    pub(crate) catch_up_days: Option<u32>,
    /// Add it switched off.
    #[arg(long)]
    pub(crate) off: bool,
    /// Print the task as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

/// Arguments of `navak search`.
#[derive(Args, Debug, Clone)]
pub(crate) struct SearchArgs {
    /// What to look for: words, "a phrase" (quoted for the shell too) and prefix*.
    pub(crate) text: Vec<String>,
    /// Only this project (the session's working folder, as the results name it).
    #[arg(long)]
    pub(crate) project: Option<String>,
    /// Only sessions of this agent: claude or codex.
    #[arg(long)]
    pub(crate) agent: Option<String>,
    /// Only calls and outputs of this tool, such as Bash or shell.
    #[arg(long)]
    pub(crate) tool: Option<String>,
    /// Only from this day on, YYYY-MM-DD (UTC).
    #[arg(long)]
    pub(crate) from: Option<String>,
    /// Only up to this day, YYYY-MM-DD (UTC), the day included.
    #[arg(long)]
    pub(crate) to: Option<String>,
    /// Page, from 1.
    #[arg(long, default_value_t = 1)]
    pub(crate) page: u32,
    /// Hits on a page, 1 to 100.
    #[arg(long, default_value_t = 20)]
    pub(crate) limit: u32,
    /// Show how far indexing got instead of searching.
    #[arg(long, conflicts_with = "rebuild")]
    pub(crate) status: bool,
    /// Throw the index away and build it again in the background.
    #[arg(long)]
    pub(crate) rebuild: bool,
    /// Print the result as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

/// What to do with the outbox.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum OutboxAction {
    /// Entries, newest first.
    List {
        /// Only entries of this session (an id or any unambiguous prefix of it).
        #[arg(long)]
        session: Option<String>,
        /// Only entries in this state: pending, approved, sending, sent, failed,
        /// rejected or expired.
        #[arg(long)]
        state: Option<String>,
        /// Most entries.
        #[arg(long)]
        limit: Option<u32>,
        /// The next page, as the previous page said.
        #[arg(long)]
        before: Option<i64>,
        /// Print the page as JSON.
        #[arg(long)]
        json: bool,
    },
    /// One entry whole, with its log.
    Show {
        /// The entry's id.
        id: String,
        /// Print it as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show an entry whole; with `--yes` and the revision it showed, approve it.
    Approve {
        /// The entry's id.
        id: String,
        /// Approve it, after it was shown.
        #[arg(long)]
        yes: bool,
        /// The revision the entry was shown at; needed with `--yes`. An entry edited
        /// since is not approved.
        #[arg(long)]
        revision: Option<u32>,
        /// Print the entry or the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Reject an entry.
    Reject {
        /// The entry's id.
        id: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show a failed entry whole; with `--yes`, carry it out once more.
    Retry {
        /// The entry's id.
        id: String,
        /// Carry it out again, after it was shown.
        #[arg(long)]
        yes: bool,
        /// You know the action may have gone out already (the command ran, may have run,
        /// or its outcome is unknown); needed to retry such an entry.
        #[arg(long)]
        may_have_left: bool,
        /// The revision the entry showed; needed to retry an entry whose target changed,
        /// which sends it to the new target.
        #[arg(long)]
        revision: Option<u32>,
        /// Print the entry or the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Arguments of `navak review`.
#[derive(Args, Debug, Clone)]
pub(crate) struct ReviewArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// Which changes: unstaged, staged or base.
    #[arg(long, default_value = "unstaged")]
    pub(crate) target: String,
    /// The base revision, for `--target base` (default: the worktree's base).
    #[arg(long)]
    pub(crate) base: Option<String>,
    /// The agent that looks for findings first: claude or codex (default: the
    /// session's agent); the other agent gives the verdicts.
    #[arg(long)]
    pub(crate) first: Option<String>,
    /// How long each agent's turn may take, in seconds.
    #[arg(long)]
    pub(crate) timeout: Option<u32>,
    /// Run it, after the estimate is shown.
    #[arg(long)]
    pub(crate) yes: bool,
    /// Print the estimate or the report as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

/// What to do with terminals.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum TermAction {
    /// Start a shell in a session's folder; prints the terminal's id and,
    /// after `--wait-ms`, its screen.
    Open {
        /// Session id or any unambiguous prefix of it.
        id: String,
        /// cmd, powershell or pwsh (default: Windows PowerShell, else cmd).
        #[arg(long)]
        shell: Option<String>,
        /// Screen width.
        #[arg(long, default_value_t = 120)]
        cols: u16,
        /// Screen height.
        #[arg(long, default_value_t = 30)]
        rows: u16,
        /// Typed into the shell right after it starts; `\r` is not added.
        #[arg(long)]
        input: Option<String>,
        /// How long to wait before printing the screen.
        #[arg(long, default_value_t = 1000)]
        wait_ms: u64,
        /// Print the terminal as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Terminals of a session (or of every session) and the shells found.
    List {
        /// Session id or any unambiguous prefix of it.
        id: Option<String>,
        /// Print the list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Type a line into a terminal (Enter is added) and print its screen.
    Input {
        /// The terminal's id.
        terminal: String,
        /// The text.
        text: String,
        /// How long to wait before printing the screen.
        #[arg(long, default_value_t = 1000)]
        wait_ms: u64,
    },
    /// Print a terminal's screen.
    Show {
        /// The terminal's id.
        terminal: String,
        /// Scrollback lines to print above the screen.
        #[arg(long, default_value_t = 0)]
        history: u32,
        /// Print the snapshot as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Kill a terminal's shell with everything it started.
    Close {
        /// The terminal's id.
        terminal: String,
    },
}

/// What to do with the file tree.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum FilesAction {
    /// One directory, all its pages.
    List {
        /// Session id or any unambiguous prefix of it.
        id: String,
        /// The directory below the session's folder (default: the folder).
        #[arg(default_value = "")]
        path: String,
        /// Entries per page.
        #[arg(long)]
        limit: Option<u32>,
        /// Print the pages as JSON.
        #[arg(long)]
        json: bool,
    },
    /// One file, from `--offset` to the end (or one page with `--page`).
    Read {
        /// Session id or any unambiguous prefix of it.
        id: String,
        /// The file below the session's folder.
        path: String,
        /// Byte offset to start at.
        #[arg(long, default_value_t = 0)]
        offset: u64,
        /// Bytes per page.
        #[arg(long)]
        page_bytes: Option<u32>,
        /// Only the first page.
        #[arg(long)]
        page: bool,
        /// Print the pages as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print `files.changed` for a directory until Ctrl+C.
    Watch {
        /// Session id or any unambiguous prefix of it.
        id: String,
        /// The directory below the session's folder (default: the folder).
        #[arg(default_value = "")]
        path: String,
    },
}

#[derive(Args, Debug, Clone)]
pub(crate) struct HandoffArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// The agent of the new session: claude or codex.
    #[arg(long)]
    pub(crate) to: String,
    /// Create the new session with the summary (or `--text-file`) as its first message.
    #[arg(long)]
    pub(crate) yes: bool,
    /// Send this file's text instead of the summary (with `--yes`).
    #[arg(long)]
    pub(crate) text_file: Option<std::path::PathBuf>,
    /// The id of this handoff: a repeat with the same id creates nothing (default: a new one).
    #[arg(long)]
    pub(crate) operation_id: Option<String>,
    /// Print the answer as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

/// What to do with worktrees.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum WorktreeAction {
    /// Every worktree with the sessions working in it.
    List(JsonArg),
    /// Make a worktree of a repository (no session in it).
    Create {
        /// Any folder inside the repository (default: the current directory).
        repo: Option<PathBuf>,
        #[command(flatten)]
        options: WorktreeOptions,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove a worktree: without --force, one with unsaved files is only
    /// reported. Sessions working in it are stopped first.
    Remove {
        /// The worktree's folder (see `navak worktree list`).
        path: PathBuf,
        /// Remove even with changed or untracked files, which are lost.
        #[arg(long)]
        force: bool,
        /// Only report the unsaved work.
        #[arg(long)]
        dry_run: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// How to make a worktree.
#[derive(Args, Debug, Clone, Default)]
pub(crate) struct WorktreeOptions {
    /// Short name for the branch, `navak/<id>-<slug>` (default: from the title).
    #[arg(long)]
    pub(crate) slug: Option<String>,
    /// Revision to start from (default: HEAD).
    #[arg(long)]
    pub(crate) base: Option<String>,
    /// A file to copy from the repository, e.g. `.env` (repeatable).
    #[arg(long = "copy", value_name = "FILE")]
    pub(crate) copy: Vec<String>,
    /// An ignored folder to share through a junction, e.g. `node_modules` (repeatable).
    #[arg(long = "link", value_name = "DIR")]
    pub(crate) link: Vec<String>,
}

/// What to do in a session's working tree.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum GitAction {
    /// Branch and changed paths.
    Status(GitSessionArgs),
    /// The diff by file and hunk.
    Diff {
        /// Session id or any unambiguous prefix of it.
        id: String,
        /// Staged changes instead of unstaged ones.
        #[arg(long, conflicts_with = "base")]
        staged: bool,
        /// Everything since a revision (default: the worktree's base commit).
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        base: Option<String>,
        /// Leave out untracked files.
        #[arg(long)]
        no_untracked: bool,
        /// Print the diff as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Stage (accept), unstage, or discard (reject) a hunk or a whole file.
    Apply {
        /// Session id or any unambiguous prefix of it.
        id: String,
        /// The file, as the diff names it.
        path: String,
        /// The hunk's number in the file, from 1 (default: the whole file).
        #[arg(long)]
        hunk: Option<u32>,
        /// What to do.
        #[arg(long, value_enum)]
        action: ApplyArg,
        /// Confirm a discard: the change is lost.
        #[arg(long)]
        yes: bool,
    },
    /// Commit what is staged.
    Commit {
        /// Session id or any unambiguous prefix of it.
        id: String,
        /// The message.
        #[arg(short, long)]
        message: String,
    },
    /// Local branches.
    Branches(GitSessionArgs),
    /// Switch to a local branch.
    Switch {
        /// Session id or any unambiguous prefix of it.
        id: String,
        /// The branch.
        branch: String,
    },
    /// Create a local branch without switching to it.
    Branch {
        /// Session id or any unambiguous prefix of it.
        id: String,
        /// Name of the new branch.
        name: String,
        /// Where it starts (default: HEAD).
        #[arg(long)]
        start: Option<String>,
    },
}

/// A session, and JSON or not.
#[derive(Args, Debug, Clone)]
pub(crate) struct GitSessionArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// Print the result as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

/// `navak git apply --action`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApplyArg {
    /// Accept: put the change into the index.
    Stage,
    /// Take a staged change back out of the index (the file keeps it).
    Unstage,
    /// Reject: undo the change in the file. Needs --yes.
    Discard,
}

#[derive(Subcommand, Debug, Clone)]
pub(crate) enum McpAction {
    /// Every server: state, policy, process, tools, queue, lease, restarts, last error.
    Status(JsonArg),
    /// Stop a server and start it again, forgetting its failures.
    Restart {
        /// Server name, as in mcp.toml.
        server: String,
    },
    /// Stop a server now; the next call starts it again.
    Stop {
        /// Server name.
        server: String,
    },
    /// The newest calls, newest first. Arguments and results are never recorded.
    Logs {
        /// Only calls to this server.
        #[arg(long)]
        server: Option<String>,
        /// Only calls that did not end ok.
        #[arg(long)]
        failures: bool,
        /// How many calls to show.
        #[arg(short = 'n', long = "limit", default_value_t = 20)]
        limit: u32,
        /// Print the records as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Re-read mcp.toml and apply it without restarting the engine. A server whose
    /// program is not the approved one while tool rules or stored secrets name it is held;
    /// the output lists it with the fingerprint to confirm it with.
    Reload {
        /// Approve the servers the last reload held: their rules and secrets carry over to
        /// the new program. Takes the fingerprint that reload printed; refused if mcp.toml
        /// changed since.
        #[arg(long, value_name = "FINGERPRINT")]
        confirm: Option<String>,
    },
    /// Import servers from ~/.claude.json, .mcp.json files and an mcp-proxy config.
    /// Secret values go to the Windows credential store; only names are printed.
    Import {
        /// Show what would be imported and write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Claude Code's configuration (default: ~/.claude.json).
        #[arg(long)]
        claude_json: Option<PathBuf>,
        /// A project's .mcp.json; may be given more than once.
        #[arg(long = "mcp-json")]
        mcp_json: Vec<PathBuf>,
        /// The old mcp-proxy config.json.
        #[arg(long)]
        mcp_proxy: Option<PathBuf>,
        /// Print the summary as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Import every MCP server Claude Code runs: user-wide ones, enabled plugins' and
    /// Codex's (~/.codex/config.toml) for every session, each project's into a
    /// `claude-<folder>` profile. Secret values go to the Windows credential store; only
    /// names are printed. Servers that cannot work through the gateway are listed with the
    /// reason.
    ImportClaude {
        /// Show what would be imported and write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Claude Code's configuration (default: ~/.claude.json).
        #[arg(long)]
        claude_json: Option<PathBuf>,
        /// The old mcp-proxy config.json, to import the servers behind it.
        #[arg(long)]
        mcp_proxy: Option<PathBuf>,
        /// Print the summary as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Secrets of servers in the Windows credential store.
    Secret {
        #[command(subcommand)]
        action: SecretAction,
    },
    /// Profiles: which servers a session sees.
    Profiles(JsonArg),
    /// mcp.toml as the engine uses it: every server's definition and the profiles.
    Config(JsonArg),
    /// Add, change or remove a server; applied at once, running sessions follow.
    Server {
        #[command(subcommand)]
        action: ServerAction,
    },
    /// Create, change or remove a profile; applied at once, running sessions follow.
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
    /// Move a session, running or not, to another profile.
    SessionProfile {
        /// Session id or prefix.
        session: String,
        /// The profile; `all` for every enabled server.
        profile: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// End the lease a session holds on an exclusive server.
    Release {
        /// Server name.
        server: String,
        /// Session id or prefix holding it, or `anonymous`.
        client: String,
    },
}

/// A server definition on the command line. Secret values are never given here: name them
/// with --secret-env / --secret-header and store them with `navak mcp secret set`.
#[derive(clap::Args, Debug, Clone)]
pub(crate) struct ServerDef {
    /// Server name: a-z, 0-9, '_' and '-'.
    pub(crate) server: String,
    /// Program of a stdio server (a bare name is looked up on PATH).
    #[arg(long, conflicts_with = "url")]
    pub(crate) command: Option<String>,
    /// An argument of the program; repeat for more, in order.
    #[arg(long = "arg", allow_hyphen_values = true)]
    pub(crate) args: Vec<String>,
    /// Working folder of the program, an absolute path.
    #[arg(long)]
    pub(crate) cwd: Option<PathBuf>,
    /// A non-secret environment variable, NAME=VALUE; repeat for more.
    #[arg(long = "env")]
    pub(crate) env: Vec<String>,
    /// An environment variable whose value comes from the credential store.
    #[arg(long = "secret-env")]
    pub(crate) secret_env: Vec<String>,
    /// Address of an HTTP server.
    #[arg(long)]
    pub(crate) url: Option<String>,
    /// A non-secret request header, NAME=VALUE; repeat for more.
    #[arg(long = "header")]
    pub(crate) headers: Vec<String>,
    /// A request header whose value comes from the credential store.
    #[arg(long = "secret-header")]
    pub(crate) secret_headers: Vec<String>,
    /// How sessions share it: parallel, serial or exclusive.
    #[arg(long)]
    pub(crate) policy: Option<String>,
    /// Keep it in mcp.toml but do not serve it.
    #[arg(long)]
    pub(crate) disabled: bool,
    /// Tool rules that allow this server by name may apply to the new program.
    #[arg(long)]
    pub(crate) keep_rules: bool,
    /// Secrets stored under this server's name may go to the new program.
    #[arg(long)]
    pub(crate) keep_secrets: bool,
    /// Print the result as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Subcommand, Debug, Clone)]
pub(crate) enum ServerAction {
    /// Add a server.
    Add(ServerDef),
    /// Replace a server's program (--command or --url and what goes with it); its policy
    /// and timeouts stay unless given.
    Set(ServerDef),
    /// Remove a server that no profile names; its process ends.
    Remove {
        /// Server name.
        server: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub(crate) enum ProfileAction {
    /// Create a profile or replace the one of that name.
    Set {
        /// Profile name: a-z, 0-9, '_' and '-'.
        name: String,
        /// Its servers.
        servers: Vec<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove a profile no session uses.
    Remove {
        /// Profile name.
        name: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub(crate) enum SecretAction {
    /// Store a secret; the value is read from a hidden prompt or from stdin.
    Set {
        /// Server name.
        server: String,
        /// Environment variable or header name, e.g. GITHUB_TOKEN.
        name: String,
        /// Confirm the server's program when nobody confirmed it yet (the engine names it).
        #[arg(long)]
        confirm: bool,
    },
    /// Delete a secret.
    Rm {
        /// Server name.
        server: String,
        /// Secret name.
        name: String,
    },
    /// Names of the stored secrets (never values).
    Ls {
        /// Only this server.
        server: Option<String>,
        /// Print the names as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum EngineAction {
    /// Start the engine in the background unless it already runs.
    Start {
        /// Run in this console instead, printing warnings and errors; Ctrl+C stops it.
        #[arg(long)]
        foreground: bool,
    },
    /// Stop the engine gracefully; sessions go to sleep.
    Stop,
    /// Version, uptime, sessions, limits, agent CLI and memory.
    Status(JsonArg),
    /// Get the engine ready to be replaced: no new turns, running ones get
    /// --turn-wait to finish, sessions go to sleep, everything is saved,
    /// then the engine exits.
    PrepareUpdate {
        /// How long a running turn may go on before it is stopped, in
        /// seconds (default: as long as a normal stop gives, 10).
        #[arg(long, value_name = "SECONDS")]
        turn_wait: Option<u64>,
        /// Print the engine's answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print the engine-wide events as they come, one JSON line each: the outbox of
    /// every session, limits, schedule, rules, notices, MCP servers. Ctrl+C stops.
    Events {
        /// Stop after this many events.
        #[arg(long)]
        count: Option<u32>,
    },
    /// Start the engine when you sign in to Windows.
    Autostart {
        #[arg(value_enum)]
        mode: AutostartMode,
    },
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutostartMode {
    On,
    Off,
    Status,
}

#[derive(Subcommand)]
pub(crate) enum HistoryAction {
    /// Re-read the history on disk now.
    Rescan(JsonArg),
}

#[derive(Args, Debug, Clone, Copy)]
pub(crate) struct JsonArg {
    /// Print the result as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct BrowserRegistrationArgs {
    /// Select Chrome and Edge together (chromium) or Firefox.
    #[arg(long,value_enum,default_value_t=BrowserTarget::Chromium)]
    pub(crate) browser: BrowserTarget,
    /// Print the result as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(crate) enum BrowserTarget {
    Chromium,
    Firefox,
}

impl BrowserTarget {
    pub(crate) fn family(self) -> navak_browser_host::manifest::Family {
        match self {
            Self::Chromium => navak_browser_host::manifest::Family::Chromium,
            Self::Firefox => navak_browser_host::manifest::Family::Firefox,
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum BrowserAction {
    /// Stop browser operations and wait briefly for confirmation.
    Stop,
    /// Show the protective latch and native confirmations. JSON also lists connected port capabilities.
    Status(JsonArg),
    /// Register the bundled native host for Chrome and Edge by default, or for Firefox.
    Install(BrowserRegistrationArgs),
    /// Check the registered native host manifest and executable.
    Doctor(BrowserRegistrationArgs),
    /// Remove Chrome and Edge registrations by default, or the Firefox registration. Keep the shared file.
    ///
    /// Returns a nonzero exit code if a different registration remains.
    Uninstall(BrowserRegistrationArgs),
}

#[derive(Args, Debug, Clone)]
pub(crate) struct InterruptArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// Go on with the queue right after the stop instead of pausing it.
    #[arg(long)]
    pub(crate) resume_queue: bool,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct ConfigureArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// Model alias or id, e.g. `sonnet` (see `navak models`).
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Effort level: low, medium, high, xhigh or max.
    #[arg(long)]
    pub(crate) effort: Option<String>,
    /// Permission mode: default, acceptEdits, plan, auto or bypassPermissions.
    #[arg(long = "mode")]
    pub(crate) permission_mode: Option<String>,
    /// MCP profile, from the next start of the session's process.
    #[arg(long)]
    pub(crate) mcp_profile: Option<String>,
    /// Print the answer as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct ModelsArgs {
    /// The agent: claude or codex (also as `--agent`).
    #[arg(value_name = "AGENT", conflicts_with = "agent")]
    pub(crate) agent_name: Option<String>,
    /// The agent: claude or codex.
    #[arg(long, default_value = "claude")]
    pub(crate) agent: String,
    /// Print the list as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct AcpArgs {
    /// The command that starts the agent, e.g. "opencode acp".
    #[arg(value_name = "COMMAND")]
    pub(crate) command: String,
    /// Keep it as an agent after the check.
    #[arg(long)]
    pub(crate) add: bool,
    /// The name to show for it (with --add).
    #[arg(long)]
    pub(crate) name: Option<String>,
    /// Accept that the agent may run commands without asking, past the outbox
    /// (with --add). Without it such an agent is refused.
    #[arg(long)]
    pub(crate) allow_unguarded: bool,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct AcpRemoveArgs {
    /// The added agent's id, as `navak acp` printed it.
    #[arg(value_name = "AGENT")]
    pub(crate) agent: String,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct ModesArgs {
    /// The agent: claude or codex.
    #[arg(value_name = "AGENT")]
    pub(crate) agent: String,
    /// Print the list as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct RequestsArgs {
    /// Only this session (id or unambiguous prefix); all sessions without it.
    pub(crate) id: Option<String>,
    /// Print the list as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct RequestInputArgs {
    /// The request id (see `navak requests`).
    pub(crate) request: String,
}

#[derive(Args, Debug, Clone)]
#[command(group(clap::ArgGroup::new("decision").required(true)
    .args(["allow", "allow_session", "deny", "cancel"])))]
pub(crate) struct AnswerArgs {
    /// The request id (see `navak requests`).
    pub(crate) request: String,
    /// Allow this call (for a question: answer it; for a plan: approve it).
    #[arg(long)]
    pub(crate) allow: bool,
    /// Allow this call and others like it until the session's process ends.
    #[arg(long)]
    pub(crate) allow_session: bool,
    /// Refuse; the agent reads `--message` and goes on.
    #[arg(long)]
    pub(crate) deny: bool,
    /// Refuse and stop the turn.
    #[arg(long)]
    pub(crate) cancel: bool,
    /// Why the call is refused.
    #[arg(long)]
    pub(crate) message: Option<String>,
    /// Run this tool input (JSON object) instead of the one asked for.
    #[arg(long)]
    pub(crate) input: Option<String>,
    /// Also remember the answer as the request's suggestion number N.
    #[arg(long)]
    pub(crate) suggestion: Option<usize>,
    /// Also keep a tool rule of Navak's for calls like this one: the narrowest rule
    /// that covers it, allowing or denying, in this session or this project.
    #[arg(long, value_enum)]
    pub(crate) remember: Option<RememberWhere>,
    /// An answer to a question: `QUESTION=LABEL`, cut at the first `=`;
    /// repeat a question for several labels.
    #[arg(long = "answer", value_name = "QUESTION=LABEL")]
    pub(crate) answers: Vec<String>,
    /// All answers as one JSON object, for questions holding `=`:
    /// `{"QUESTION": "LABEL", "OTHER": ["A", "B"]}`.
    #[arg(long, value_name = "JSON")]
    pub(crate) answers_json: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct IdArg {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct SummariesArgs {
    /// Which part of the list.
    #[arg(long, value_enum, default_value_t = ViewArg::Active)]
    pub(crate) view: ViewArg,
    /// Order of the rows.
    #[arg(long, value_enum, default_value_t = OrderArg::Activity)]
    pub(crate) order: OrderArg,
    /// Only sessions of this project (its name or path).
    #[arg(long)]
    pub(crate) project: Option<String>,
    /// Only sessions whose title contains this text, in any letter case.
    #[arg(long)]
    pub(crate) query: Option<String>,
    /// Rows per request to the engine.
    #[arg(long, default_value_t = 500)]
    pub(crate) page: u32,
    /// Print the rows and the list revision as JSON.
    #[arg(long)]
    pub(crate) json: bool,
    /// After the list, print each change of it as it happens; Ctrl+C stops.
    #[arg(long, conflicts_with = "json")]
    pub(crate) watch: bool,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewArg {
    Active,
    Archived,
    All,
}

impl From<ViewArg> for SummaryView {
    fn from(view: ViewArg) -> Self {
        match view {
            ViewArg::Active => Self::Active,
            ViewArg::Archived => Self::Archived,
            ViewArg::All => Self::All,
        }
    }
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrderArg {
    Activity,
    Created,
}

impl From<OrderArg> for SummaryOrder {
    fn from(order: OrderArg) -> Self {
        match order {
            OrderArg::Activity => Self::Activity,
            OrderArg::Created => Self::Created,
        }
    }
}

#[derive(Args, Debug, Clone)]
pub(crate) struct RenameArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// The new title; leave it out to return to the automatic one.
    #[arg(trailing_var_arg = true)]
    pub(crate) title: Vec<String>,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct NewArgs {
    /// Agent CLI. Defaults to the agent of the selected provider.
    #[arg(long, value_parser = AgentKind::parse)]
    pub(crate) agent: Option<AgentKind>,
    /// Working directory of the agent (default: the current directory).
    #[arg(long)]
    pub(crate) cwd: Option<PathBuf>,
    /// Model alias or id, e.g. `haiku` (default: the engine's setting).
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Effort level: low, medium, high, xhigh or max.
    #[arg(long)]
    pub(crate) effort: Option<String>,
    /// Permission mode (Claude Code sessions).
    #[arg(long, value_enum)]
    pub(crate) mode: Option<Mode>,
    /// Permission preset of a Codex session: read-only, auto (the default)
    /// or full-access.
    #[arg(long)]
    pub(crate) preset: Option<String>,
    /// Run as a background session, with its own process limit.
    #[arg(long)]
    pub(crate) background: bool,
    /// Title (default: derived from the first message).
    #[arg(long)]
    pub(crate) title: Option<String>,
    /// MCP profile: which servers the session sees (default: the engine's setting).
    #[arg(long)]
    pub(crate) mcp_profile: Option<String>,
    /// Run the session in a new git worktree of the repository at --cwd, on a
    /// branch of its own.
    #[arg(long)]
    pub(crate) worktree: bool,
    #[command(flatten)]
    pub(crate) worktree_options: WorktreeOptions,
    /// Stream the answer to the first message until the turn ends
    /// (default when the output is a terminal).
    #[arg(long, conflicts_with = "no_follow")]
    pub(crate) follow: bool,
    /// Return as soon as the first message is queued.
    #[arg(long)]
    pub(crate) no_follow: bool,
    /// Print the new session as JSON.
    #[arg(long)]
    pub(crate) json: bool,
    /// The first message.
    #[arg(trailing_var_arg = true)]
    pub(crate) text: Vec<String>,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct SendArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// The message; may be empty when files are attached.
    #[arg(trailing_var_arg = true)]
    pub(crate) text: Vec<String>,
    /// Attach a file (repeatable): a picture the model sees, or any other
    /// file whose path the agent gets.
    #[arg(long = "attach", value_name = "FILE")]
    pub(crate) attach: Vec<std::path::PathBuf>,
    /// Deliver into the running turn instead of waiting for it to end.
    #[arg(long)]
    pub(crate) steer: bool,
    /// A comment on a line of the session's diff, `FILE:LINE=TEXT`
    /// (repeatable); the line is quoted from the diff. All of them go in this
    /// one message.
    #[arg(long = "comment", value_name = "FILE:LINE=TEXT")]
    pub(crate) comments: Vec<String>,
    /// Your own id of this message (a UUID): running the same command again
    /// with the same id does not send the message twice.
    #[arg(long = "id", value_name = "UUID")]
    pub(crate) client_id: Option<String>,
    /// Stream the answer until the turn of this message ends.
    #[arg(long)]
    pub(crate) follow: bool,
    /// Print the queued message as JSON.
    #[arg(long, conflicts_with = "follow")]
    pub(crate) json: bool,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct SettingsArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// Print the session and its live settings as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct CommandsArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// Also list commands that only work in the agent's own terminal.
    #[arg(long)]
    pub(crate) all: bool,
    /// Print the whole answer as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct TranscriptArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// Read the page before this cursor (printed after each page).
    #[arg(long)]
    pub(crate) before: Option<String>,
    /// Items per page.
    #[arg(long, default_value_t = 50)]
    pub(crate) limit: u32,
    /// Read every older page too, back to the start.
    #[arg(long)]
    pub(crate) all: bool,
    /// Print the items as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct WatchArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// Continue after this position (EPOCH:SEQ, as printed on exit).
    #[arg(long)]
    pub(crate) after: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub(crate) struct AttachArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: String,
    /// Ctrl+C interrupts the running turn instead of detaching
    /// (when no turn runs, it still detaches).
    #[arg(long)]
    pub(crate) interrupt_on_ctrl_c: bool,
}

#[derive(Args, Debug, Clone)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct QueueArgs {
    /// Session id or any unambiguous prefix of it.
    pub(crate) id: Option<String>,
    /// What to do with that session's queue: `resume` restarts a paused queue.
    #[arg(value_enum, requires = "id")]
    pub(crate) verb: Option<QueueVerb>,
    /// Print the queue as JSON.
    #[arg(long)]
    pub(crate) json: bool,
    #[command(subcommand)]
    pub(crate) action: Option<QueueAction>,
}

/// An action on the whole queue of the session named before it.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueueVerb {
    /// Restart delivery of a paused queue.
    Resume,
}

#[derive(Subcommand, Debug, Clone)]
pub(crate) enum QueueAction {
    /// Replace the text of a waiting message.
    Edit {
        /// Message number, as `navak queue <ID>` shows it.
        item: i64,
        /// The new text.
        #[arg(required = true, trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// Move a waiting message; 0 is the next to be sent.
    Move {
        /// Message number.
        item: i64,
        /// New position among the waiting messages.
        position: i64,
    },
    /// Withdraw a waiting message.
    Cancel {
        /// Message number.
        item: i64,
    },
    /// Send a waiting message into the running turn now (first in the
    /// queue when no turn runs).
    Steer {
        /// Message number.
        item: i64,
    },
}

#[derive(Args, Debug, Clone)]
pub(crate) struct ChatArgs {
    /// Working directory of the agent (default: the current directory).
    #[arg(long)]
    pub(crate) cwd: Option<PathBuf>,
    /// Model alias or id, e.g. `haiku`.
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Effort level: low, medium, high, xhigh or max.
    #[arg(long)]
    pub(crate) effort: Option<String>,
    /// Permission mode.
    #[arg(long, value_enum, default_value_t = Mode::Default)]
    pub(crate) mode: Mode,
    /// Resume an earlier session by id.
    #[arg(long)]
    pub(crate) resume: Option<String>,
    /// With --resume: continue in a copy under a new session id.
    #[arg(long, requires = "resume")]
    pub(crate) fork: bool,
    /// Start without any MCP servers.
    #[arg(long)]
    pub(crate) no_mcp: bool,
    /// Load no user, project or local settings (no hooks, no plugins).
    #[arg(long)]
    pub(crate) no_settings: bool,
}

/// `--mode` values, spelled for typing rather than as the CLI spells them.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Default,
    AcceptEdits,
    Plan,
    Auto,
    Bypass,
}

impl From<Mode> for PermissionMode {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::Default => Self::Default,
            Mode::AcceptEdits => Self::AcceptEdits,
            Mode::Plan => Self::Plan,
            Mode::Auto => Self::Auto,
            Mode::Bypass => Self::BypassPermissions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once(&"navak").chain(args))
    }

    #[test]
    fn browser_install_accepts_text_and_json_output() {
        for (arguments, json) in [
            (vec!["browser", "install"], false),
            (vec!["browser", "install", "--json"], true),
        ] {
            assert!(
                matches!(parse(&arguments).unwrap().command, Command::Browser { action: BrowserAction::Install(options) } if options.json == json)
            );
        }
    }

    #[test]
    fn browser_uninstall_accepts_text_and_json_output() {
        for (arguments, json) in [
            (vec!["browser", "uninstall"], false),
            (vec!["browser", "uninstall", "--json"], true),
        ] {
            assert!(
                matches!(parse(&arguments).unwrap().command, Command::Browser { action: BrowserAction::Uninstall(options) } if options.json == json)
            );
        }
    }

    #[test]
    fn reload_confirm_should_need_the_fingerprint_it_approves() {
        let confirm = |args: &[&str]| match parse(args).map(|cli| cli.command) {
            Ok(Command::Mcp {
                action: McpAction::Reload { confirm },
                ..
            }) => Ok(confirm),
            Ok(_) => panic!("not mcp reload"),
            Err(err) => Err(err),
        };

        assert_eq!(confirm(&["mcp", "reload"]).unwrap(), None);
        assert_eq!(
            confirm(&["mcp", "reload", "--confirm", "f00d"]).unwrap(),
            Some("f00d".to_owned())
        );
        assert!(confirm(&["mcp", "reload", "--confirm"]).is_err());
    }

    fn chat(args: &[&str]) -> Result<ChatArgs, clap::Error> {
        let cli = parse(&[&["chat"], args].concat())?;
        match cli.command {
            Command::Chat(chat) => Ok(chat),
            _ => panic!("not a chat command"),
        }
    }

    #[test]
    fn bypass_mode_maps_to_bypass_permissions() {
        let args = chat(&["--mode", "bypass"]).unwrap();
        assert_eq!(
            PermissionMode::from(args.mode),
            PermissionMode::BypassPermissions
        );
    }

    #[test]
    fn accept_edits_is_spelled_with_a_dash() {
        assert_eq!(
            chat(&["--mode", "accept-edits"]).unwrap().mode,
            Mode::AcceptEdits
        );
    }

    #[test]
    fn fork_without_resume_is_rejected() {
        assert!(chat(&["--fork"]).is_err());
    }

    #[test]
    fn send_joins_the_words_of_the_message() {
        let Command::Send(send) = parse(&["send", "ab12", "hello", "there"]).unwrap().command
        else {
            panic!("not send");
        };
        assert_eq!(send.text.join(" "), "hello there");
    }

    #[test]
    fn send_should_take_attachments_and_allow_no_text() {
        let Command::Send(send) =
            parse(&["send", "ab12", "--attach", "a.png", "--attach", "b.txt"])
                .unwrap()
                .command
        else {
            panic!("not send");
        };
        assert_eq!((send.attach.len(), send.text.is_empty()), (2, true));
    }

    #[test]
    fn commands_should_take_a_session_and_flags() {
        let Command::Commands(args) = parse(&["commands", "ab12", "--all"]).unwrap().command else {
            panic!("not commands");
        };
        assert_eq!(
            (args.id.as_str(), args.all, args.json),
            ("ab12", true, false)
        );
    }

    #[test]
    fn queue_without_subcommand_lists_a_session() {
        let Command::Queue(queue) = parse(&["queue", "ab12"]).unwrap().command else {
            panic!("not queue");
        };
        assert_eq!(
            (queue.id.as_deref(), queue.action.is_none()),
            (Some("ab12"), true)
        );
    }

    #[test]
    fn queue_resume_follows_the_session_id() {
        let Command::Queue(queue) = parse(&["queue", "ab12", "resume"]).unwrap().command else {
            panic!("not queue");
        };
        assert_eq!(
            (queue.id.as_deref(), queue.verb, queue.action.is_none()),
            (Some("ab12"), Some(QueueVerb::Resume), true)
        );
    }

    #[test]
    fn queue_with_an_unknown_verb_is_rejected() {
        assert!(parse(&["queue", "ab12", "explode"]).is_err());
    }

    #[test]
    fn queue_cancel_takes_a_message_number() {
        let Command::Queue(queue) = parse(&["queue", "cancel", "7"]).unwrap().command else {
            panic!("not queue");
        };
        assert!(matches!(
            queue.action,
            Some(QueueAction::Cancel { item: 7 })
        ));
    }

    #[test]
    fn no_autostart_is_accepted_after_the_subcommand() {
        assert!(parse(&["sessions", "--no-autostart"]).unwrap().no_autostart);
    }

    #[test]
    fn all_conflicts_with_limit() {
        assert!(parse(&["sessions", "--all", "--limit", "3"]).is_err());
    }

    #[test]
    fn new_follow_conflicts_with_no_follow() {
        assert!(parse(&["new", "--follow", "--no-follow", "hi"]).is_err());
    }

    #[test]
    fn mcp_logs_takes_a_short_limit_and_filters() {
        let Command::Mcp {
            action:
                McpAction::Logs {
                    server,
                    failures,
                    limit,
                    ..
                },
        } = parse(&["mcp", "logs", "--server", "gh", "--failures", "-n", "5"])
            .unwrap()
            .command
        else {
            panic!("not mcp logs");
        };
        assert_eq!((server.as_deref(), failures, limit), (Some("gh"), true, 5));
    }

    #[test]
    fn mcp_secret_set_takes_no_value_argument() {
        assert!(parse(&["mcp", "secret", "set", "gh", "TOKEN", "the-value"]).is_err());
    }

    #[test]
    fn engine_autostart_takes_a_mode() {
        let Command::Engine {
            action: EngineAction::Autostart { mode },
        } = parse(&["engine", "autostart", "status"]).unwrap().command
        else {
            panic!("not autostart");
        };
        assert_eq!(mode, AutostartMode::Status);
    }

    #[test]
    fn search_takes_words_and_filters_in_any_order() {
        let Command::Search(args) = parse(&["search", "ошибка", "--agent", "codex", "сборки"])
            .unwrap()
            .command
        else {
            panic!("not search");
        };
        assert_eq!(args.text, ["ошибка", "сборки"]);
        assert_eq!((args.agent.as_deref(), args.page), (Some("codex"), 1));
        assert!(parse(&["search", "--status", "--rebuild"]).is_err());
    }

    #[test]
    fn outbox_retry_should_take_the_confirmation_of_what_may_have_left() {
        let Command::Outbox {
            action:
                OutboxAction::Retry {
                    id,
                    yes,
                    may_have_left,
                    ..
                },
        } = parse(&["outbox", "retry", "o1", "--yes", "--may-have-left"])
            .unwrap()
            .command
        else {
            panic!("not retry");
        };
        assert_eq!((id.as_str(), yes, may_have_left), ("o1", true, true));
    }

    #[test]
    fn engine_events_and_the_conversation_filter_should_parse() {
        let Command::Engine {
            action: EngineAction::Events { count },
        } = parse(&["engine", "events", "--count", "2"])
            .unwrap()
            .command
        else {
            panic!("not events");
        };
        let Command::Sessions(sessions) = parse(&["sessions", "--agent-session-id", "conv"])
            .unwrap()
            .command
        else {
            panic!("not sessions");
        };
        assert_eq!(count, Some(2));
        assert_eq!(sessions.agent_session_id.as_deref(), Some("conv"));
        assert!(parse(&["sessions", "--agent-session-id", "c", "--archived"]).is_err());
    }
}
