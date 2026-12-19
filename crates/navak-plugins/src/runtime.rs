//! The contract between the engine and a WebAssembly runtime, and the checks around it.
//!
//! The optional Wasmtime component adapter and other implementations of [`PluginRuntime`] must enforce
//! [`RuntimeLimits`] (linear memory, time per call) and must not give the plugin the process
//! environment, the file system or the network; everything outside comes through host
//! imports under the manifest's permissions.
//!
//! [`Sandbox`] wraps an instance and does not trust what it returns: commands must be
//! declared in the manifest, panels and cards must fit [`PanelLimits`], and calls for
//! undeclared panels or tools never reach the plugin.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::manifest::{CommandDecl, Manifest};
use crate::panel::{PanelError, PanelLimits, PanelTree, RawPanel};

/// Hard ceiling of linear memory per plugin instance: 64 MiB.
pub const HARD_MEMORY_BYTES: u64 = 64 * 1024 * 1024;
/// Hard ceiling of time for one call into a plugin.
pub const HARD_CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// Limits a runtime enforces on one instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeLimits {
    /// Most bytes of linear memory; growing past it fails inside the plugin.
    pub memory_bytes: u64,
    /// Longest a single call may run before it is interrupted.
    pub call_timeout: Duration,
}

impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            memory_bytes: HARD_MEMORY_BYTES,
            call_timeout: HARD_CALL_TIMEOUT,
        }
    }
}

impl RuntimeLimits {
    /// What a plugin gets: what its manifest asks for, never more than the hard ceilings.
    pub fn for_manifest(manifest: &Manifest) -> Self {
        let asked_memory = u64::from(manifest.limits.memory_mib).saturating_mul(1024 * 1024);
        let asked_time = Duration::from_millis(u64::from(manifest.limits.call_timeout_ms));
        Self {
            memory_bytes: asked_memory.min(HARD_MEMORY_BYTES),
            call_timeout: asked_time.min(HARD_CALL_TIMEOUT),
        }
    }
}

/// What the runtime needs to start an instance.
#[derive(Debug, Clone)]
pub struct LoadRequest {
    /// The plugin's installed folder.
    pub dir: PathBuf,
    /// The checked manifest.
    pub manifest: Manifest,
    /// SHA-256 of `plugin.wasm` recorded during signed-package verification.
    pub wasm_sha256: String,
    /// Limits to enforce.
    pub limits: RuntimeLimits,
}

/// A tool call shown in the feed, as a card plugin sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The session.
    pub session: String,
    /// Tool name.
    pub tool: String,
    /// The input, as JSON text.
    pub input_json: String,
    /// The output, as JSON text, once there is one.
    pub output_json: Option<String>,
}

/// Why a call into a plugin failed.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum CallError {
    /// The call ran past [`RuntimeLimits::call_timeout`] and was interrupted.
    #[error("plugin call ran out of time")]
    Timeout,
    /// The plugin tried to use more memory than [`RuntimeLimits::memory_bytes`].
    #[error("plugin ran out of memory")]
    MemoryLimit,
    /// The plugin trapped (a bug in the plugin: unreachable, out-of-bounds access).
    #[error("plugin trapped: {0}")]
    Trap(String),
    /// The plugin returned an error of its own.
    #[error("plugin error: {0}")]
    Plugin(String),
    /// The runtime could not load or compile the component.
    #[error("plugin could not be loaded: {0}")]
    Load(String),
}

/// A running plugin instance. Each call is bounded by the instance's [`RuntimeLimits`].
pub trait PluginInstance: Send {
    /// Starts the plugin; returns the commands it registers.
    ///
    /// # Errors
    /// [`CallError`] on a trap, timeout, memory limit or plugin error.
    fn activate(&mut self) -> Result<Vec<CommandDecl>, CallError>;

    /// Runs a palette command with JSON `args`.
    ///
    /// # Errors
    /// As for [`Self::activate`].
    fn run_command(&mut self, id: &str, args: &str) -> Result<(), CallError>;

    /// Draws a panel from the plugin's `state` text.
    ///
    /// # Errors
    /// As for [`Self::activate`].
    fn render_panel(&mut self, panel: &str, state: &str) -> Result<RawPanel, CallError>;

    /// Handles a button press; `fields` are the panel's field values as `(id, value)`.
    ///
    /// # Errors
    /// As for [`Self::activate`].
    fn on_action(
        &mut self,
        panel: &str,
        action: &str,
        payload: &str,
        fields: &[(String, String)],
    ) -> Result<(), CallError>;

    /// Draws a card for a tool call, or `None` to leave the default card.
    ///
    /// # Errors
    /// As for [`Self::activate`].
    fn render_tool_card(&mut self, call: &ToolCall) -> Result<Option<RawPanel>, CallError>;
}

/// Something that turns an installed plugin into a running instance.
pub trait PluginRuntime: Send + Sync {
    /// Loads the component from `request.dir` and starts an instance under `request.limits`.
    ///
    /// # Errors
    /// [`CallError::Load`] when the component cannot be compiled or instantiated, or the
    /// limits cannot be enforced.
    fn load(&self, request: &LoadRequest) -> Result<Box<dyn PluginInstance>, CallError>;
}

/// Why the [`Sandbox`] refused a call or its result.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum SandboxError {
    /// The call into the plugin failed.
    #[error(transparent)]
    Call(#[from] CallError),
    /// The plugin returned a command its manifest does not declare.
    #[error("plugin registered undeclared command {0:?}")]
    UndeclaredCommand(String),
    /// The guest returned too many commands, repeated an id or changed its declaration.
    #[error("activated commands must be a unique subset of the manifest declarations")]
    InvalidCommandRegistration,
    /// The caller asked for a command, panel or tool card the manifest does not declare.
    #[error("plugin does not declare {0:?}")]
    NotDeclared(String),
    /// The plugin returned a tree past the limits or malformed.
    #[error("plugin returned a bad panel: {0}")]
    Panel(#[from] PanelError),
}

/// An instance with the manifest's declarations and the panel limits enforced around it.
pub struct Sandbox {
    manifest: Manifest,
    instance: Box<dyn PluginInstance>,
}

impl std::fmt::Debug for Sandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sandbox")
            .field("plugin", &self.manifest.id)
            .finish_non_exhaustive()
    }
}

impl Sandbox {
    /// Loads a plugin through `runtime` with the limits its manifest gets. The caller
    /// supplies the manifest and component digest of the verified installation.
    ///
    /// # Errors
    /// What [`PluginRuntime::load`] returns.
    pub fn load(
        runtime: &dyn PluginRuntime,
        dir: PathBuf,
        manifest: Manifest,
        wasm_sha256: String,
    ) -> Result<Self, SandboxError> {
        let request = LoadRequest {
            dir,
            limits: RuntimeLimits::for_manifest(&manifest),
            manifest,
            wasm_sha256,
        };
        let instance = runtime.load(&request)?;
        Ok(Self {
            manifest: request.manifest,
            instance,
        })
    }

    /// The manifest of the plugin.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Starts the plugin and returns its selected manifest declarations in guest order.
    ///
    /// # Errors
    /// Returns a call error or rejects the whole list if a declaration differs from the
    /// manifest, an id is repeated or the result exceeds the number of declared commands.
    pub fn activate(&mut self) -> Result<Vec<CommandDecl>, SandboxError> {
        let commands = self.instance.activate()?;
        let declarations = &self.manifest.commands;
        if commands.len() > declarations.len() {
            return Err(SandboxError::InvalidCommandRegistration);
        }
        let mut seen = std::collections::HashSet::with_capacity(commands.len());
        for c in &commands {
            let Some(declared) = declarations.iter().find(|declared| declared.id == c.id) else {
                return Err(SandboxError::UndeclaredCommand(
                    c.id.chars().take(80).collect(),
                ));
            };
            if c != declared || !seen.insert(c.id.as_str()) {
                return Err(SandboxError::InvalidCommandRegistration);
            }
        }
        Ok(commands)
    }

    /// Runs a declared command.
    ///
    /// # Errors
    /// [`SandboxError::NotDeclared`] without calling the plugin; call errors.
    pub fn run_command(&mut self, id: &str, args: &str) -> Result<(), SandboxError> {
        if !self.manifest.has_command(id) {
            return Err(SandboxError::NotDeclared(id.to_owned()));
        }
        Ok(self.instance.run_command(id, args)?)
    }

    /// Draws a declared panel and checks the tree against [`PanelLimits::PANEL`].
    ///
    /// # Errors
    /// [`SandboxError::NotDeclared`], [`SandboxError::Panel`], call errors.
    pub fn render_panel(&mut self, panel: &str, state: &str) -> Result<PanelTree, SandboxError> {
        if !self.manifest.has_panel(panel) {
            return Err(SandboxError::NotDeclared(panel.to_owned()));
        }
        let raw = self.instance.render_panel(panel, state)?;
        Ok(PanelTree::from_raw(raw, &PanelLimits::PANEL)?)
    }

    /// Passes a button press of a declared panel to the plugin.
    ///
    /// # Errors
    /// [`SandboxError::NotDeclared`], call errors.
    pub fn on_action(
        &mut self,
        panel: &str,
        action: &str,
        payload: &str,
        fields: &[(String, String)],
    ) -> Result<(), SandboxError> {
        if !self.manifest.has_panel(panel) {
            return Err(SandboxError::NotDeclared(panel.to_owned()));
        }
        Ok(self.instance.on_action(panel, action, payload, fields)?)
    }

    /// Draws a card for a declared tool, checked against [`PanelLimits::TOOL_CARD`].
    ///
    /// # Errors
    /// [`SandboxError::NotDeclared`], [`SandboxError::Panel`], call errors.
    pub fn render_tool_card(&mut self, call: &ToolCall) -> Result<Option<PanelTree>, SandboxError> {
        if !self.manifest.has_tool_card(&call.tool) {
            return Err(SandboxError::NotDeclared(call.tool.clone()));
        }
        match self.instance.render_tool_card(call)? {
            None => Ok(None),
            Some(raw) => Ok(Some(PanelTree::from_raw(raw, &PanelLimits::TOOL_CARD)?)),
        }
    }
}
