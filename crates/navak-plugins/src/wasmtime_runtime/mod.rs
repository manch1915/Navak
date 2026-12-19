//! Wasmtime's synchronous component ABI. The window can schedule work with `spawn`.
use navak_redact::LiveRedactor;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Config, Engine, Store, Trap};

use crate::{
    CallError, CommandDecl, FieldNode, LoadRequest, Manifest, PanelLimits, PluginInstance,
    PluginRuntime, RawNode, RawNodeKind, RawPanel, RuntimeLimits, Sandbox, SandboxError, ToolCall,
    WASM_FILE,
};

mod host;
mod source;
use host::HostState;

mod bindings {
    wasmtime::component::bindgen!({ path: "wit", world: "plugin" });
}
use bindings::navak::plugin::types;

#[cfg(all(test, feature = "wasmtime-fixtures"))]
mod tests;

/// Compiler and host for installed, signed Navak source components. Each instance owns its
/// engine so an epoch interrupt for one plugin can never affect a concurrent call to another.
#[derive(Debug, Default, Clone)]
pub struct WasmtimeRuntime {
    panel_only: bool,
    redactor: Option<Arc<LiveRedactor>>,
    imports: Option<InstalledImports>,
}

#[derive(Clone, Debug)]
struct InstalledImports {
    manifest: Manifest,
    wasm_sha256: String,
    channels: InstalledChannels,
}

/// Private engine callbacks for exactly the permissions of one signed installation.
#[derive(Clone, Debug, Default)]
pub struct InstalledChannels {
    /// Storage confined to this installation.
    pub storage: Option<Arc<dyn crate::PrivateStorage>>,
    /// Read the selected session.
    pub feed: Option<Arc<dyn crate::session_feed::SessionFeed>>,
    /// Submit text to the selected session's queue.
    pub sender: Option<Arc<dyn crate::session_send::SessionSender>>,
    /// Fetch text from the signed list of HTTPS hosts.
    pub http: Option<Arc<dyn crate::http_fetch::HttpFetcher>>,
    /// Hold a typed proposal for owner review.
    pub outbox: Option<Arc<dyn crate::outbox_propose::OutboxProposer>>,
}

impl WasmtimeRuntime {
    /// Read-only child host. Reject the callable Navak host interface, even when a
    /// component with an empty manifest permission set requests it.
    pub fn panel_only() -> Self {
        Self {
            panel_only: true,
            ..Self::default()
        }
    }

    /// Uses the current engine redactor for guest messages. The default host records
    /// only the plugin id, level and a fixed omission notice.
    pub fn with_redactor(redactor: Arc<LiveRedactor>) -> Self {
        Self {
            panel_only: false,
            redactor: Some(redactor),
            imports: None,
        }
    }

    /// Permit private KV calls only for this installation's exact signed component.
    #[cfg(feature = "installed-storage")]
    pub fn with_installed_storage(mut self, storage: crate::storage::InstalledStorage) -> Self {
        self.imports = Some(InstalledImports {
            manifest: storage.manifest().clone(),
            wasm_sha256: storage.wasm_sha256().to_owned(),
            channels: InstalledChannels {
                storage: Some(Arc::new(storage)),
                ..InstalledChannels::default()
            },
        });
        self
    }

    /// Bind the private engine channel to the exact signed source verified by the child.
    ///
    /// # Errors
    /// The installed host accepts only a manifest whose sole permission is private storage.
    pub fn with_storage_channel(
        package: &crate::VerifiedPackage,
        backend: Arc<dyn crate::PrivateStorage>,
    ) -> Result<Self, CallError> {
        Self::with_installed_channels(
            package,
            InstalledChannels {
                storage: Some(backend),
                ..InstalledChannels::default()
            },
        )
    }

    /// Binds the private session reader to the exact component checked from the signed archive.
    ///
    /// # Errors
    /// Refuses undeclared capabilities and a storage channel that differs from the manifest.
    pub fn with_session_channel(
        package: &crate::VerifiedPackage,
        feed: Arc<dyn crate::session_feed::SessionFeed>,
        storage: Option<Arc<dyn crate::PrivateStorage>>,
    ) -> Result<Self, CallError> {
        Self::with_session_channels(package, Some(feed), None, storage)
    }

    /// Bind each installed session capability to its matching signed manifest permission.
    ///
    /// # Errors
    /// Refuses extra or missing channels, and unsupported permissions.
    pub fn with_session_channels(
        package: &crate::VerifiedPackage,
        feed: Option<Arc<dyn crate::session_feed::SessionFeed>>,
        sender: Option<Arc<dyn crate::session_send::SessionSender>>,
        storage: Option<Arc<dyn crate::PrivateStorage>>,
    ) -> Result<Self, CallError> {
        if feed.is_none() && sender.is_none() {
            return Err(load_error("session channel missing"));
        }
        Self::with_installed_channels(
            package,
            InstalledChannels {
                storage,
                feed,
                sender,
                ..InstalledChannels::default()
            },
        )
    }

    /// Bind callbacks to the verified source, including its exact set of HTTPS destinations.
    ///
    /// # Errors
    /// Refuses missing, extra or unsupported capabilities.
    pub fn with_installed_channels(
        package: &crate::VerifiedPackage,
        channels: InstalledChannels,
    ) -> Result<Self, CallError> {
        let manifest = package.manifest();
        let rights = &manifest.permissions;
        if rights.is_empty()
            || !rights.supported_by_installed_host()
            || rights.read_session != channels.feed.is_some()
            || rights.send_to_session != channels.sender.is_some()
            || rights.storage != channels.storage.is_some()
            || rights.http_hosts.is_empty() != channels.http.is_none()
            || rights.outbox_propose != channels.outbox.is_some()
        {
            return Err(load_error(
                "engine channels differ from the reviewed permissions",
            ));
        }
        Ok(Self {
            imports: Some(InstalledImports {
                manifest: manifest.clone(),
                wasm_sha256: package.wasm_sha256().to_owned(),
                channels,
            }),
            ..Self::default()
        })
    }

    /// Loads the installed plugin and runs the supplied sandbox work on a dedicated thread.
    /// Keep the returned handle and collect it outside the window thread. The instance and
    /// its engine are released when the work finishes.
    ///
    /// # Errors
    /// Thread creation may fail. The handle returns load or guest errors from the sandbox.
    pub fn spawn<R: Send + 'static>(
        &self,
        dir: PathBuf,
        manifest: Manifest,
        wasm_sha256: String,
        work: impl FnOnce(&mut Sandbox) -> Result<R, SandboxError> + Send + 'static,
    ) -> io::Result<thread::JoinHandle<Result<R, SandboxError>>> {
        let runtime = self.clone();
        thread::Builder::new()
            .name("navak-plugin".into())
            .spawn(move || {
                let mut sandbox = Sandbox::load(&runtime, dir, manifest, wasm_sha256)?;
                work(&mut sandbox)
            })
    }
}

fn load_error(error: impl std::fmt::Display) -> CallError {
    CallError::Load(error.to_string())
}

impl PluginRuntime for WasmtimeRuntime {
    fn load(&self, request: &LoadRequest) -> Result<Box<dyn PluginInstance>, CallError> {
        let bytes = source::component_bytes(request)?;
        if self.imports.as_ref().is_some_and(|s| {
            s.manifest != request.manifest
                || !s.wasm_sha256.eq_ignore_ascii_case(&request.wasm_sha256)
        }) {
            return Err(load_error(
                "component does not match the reviewed import grant",
            ));
        }
        let mut config = Config::new();
        config
            .epoch_interruption(true)
            .wasm_multi_memory(false)
            .wasm_memory64(false);
        let engine = Engine::new(&config).map_err(load_error)?;
        // This API only accepts source Wasm. It never deserializes native code.
        let component = Component::from_binary(&engine, &bytes).map_err(load_error)?;
        let linker = component_linker(&engine, &component, self.panel_only)?;
        let limits = RuntimeLimits::for_manifest(&request.manifest);
        let timeout = limits.call_timeout.min(request.limits.call_timeout);
        let memory = limits.memory_bytes.min(request.limits.memory_bytes) as usize;
        let mut store = Store::new(
            &engine,
            HostState::new(memory, request.manifest.id.clone(), self.redactor.clone()),
        );
        store.limiter(|host| host);
        if let Some(imports) = &self.imports {
            let host = store.data_mut();
            host.storage.clone_from(&imports.channels.storage);
            host.feed.clone_from(&imports.channels.feed);
            host.sender.clone_from(&imports.channels.sender);
            host.http.clone_from(&imports.channels.http);
            host.outbox.clone_from(&imports.channels.outbox);
            host.http_hosts
                .clone_from(&imports.manifest.permissions.http_hosts);
        }
        store.set_max_component_handles(1024);
        // Bound host allocations for strings and nested lists while lifting guest data.
        store.set_hostcall_fuel(4 * PanelLimits::PANEL.max_text_bytes);
        let plugin = timed(&mut store, timeout, |store| {
            bindings::Plugin::instantiate(store, &component, &linker).map_err(|error| {
                if error.is::<Trap>() || error.is::<CallError>() {
                    error
                } else {
                    wasmtime::Error::new(load_error(error))
                }
            })
        })?;
        Ok(Box::new(Instance {
            live: Some((store, plugin)),
            timeout,
        }))
    }
}

fn component_linker(
    engine: &Engine,
    component: &Component,
    panel_only: bool,
) -> Result<Linker<HostState>, CallError> {
    let mut linker = Linker::new(engine);
    bindings::Plugin::add_to_linker::<_, HasSelf<_>>(&mut linker, |host| host)
        .map_err(load_error)?;
    let mut needs_stubs = false;
    // Rust's wasm32-wasip2 target imports these interfaces even for a read-only panel.
    // Satisfy the type declarations without attaching any WASI implementation or handles.
    for (name, _) in component.component_type().imports(engine) {
        if panel_only && name == "navak:plugin/host@0.1.0" {
            return Err(load_error("panel plugins cannot import host calls"));
        }
        if matches!(name, "navak:plugin/host@0.1.0" | "navak:plugin/types@0.1.0") {
            continue;
        }
        let supported = name.rsplit_once('@').is_some_and(|(interface, version)| {
            matches!(
                interface,
                "wasi:io/poll"
                    | "wasi:io/error"
                    | "wasi:io/streams"
                    | "wasi:clocks/monotonic-clock"
                    | "wasi:cli/stdin"
                    | "wasi:cli/stdout"
                    | "wasi:cli/stderr"
                    | "wasi:cli/environment"
                    | "wasi:cli/exit"
                    | "wasi:cli/terminal-input"
                    | "wasi:cli/terminal-output"
                    | "wasi:cli/terminal-stdin"
                    | "wasi:cli/terminal-stdout"
                    | "wasi:cli/terminal-stderr"
            ) && semver::Version::parse(version)
                .is_ok_and(|v| v.major == 0 && v.minor == 2 && v.pre.is_empty())
        });
        if !supported {
            return Err(load_error(format!(
                "unsupported plugin import {}",
                name.chars().take(96).collect::<String>()
            )));
        }
        needs_stubs = true;
    }
    if needs_stubs {
        linker
            .define_unknown_imports_as_traps(component)
            .map_err(load_error)?;
    }
    Ok(linker)
}
fn guest_error(error: wasmtime::Error) -> CallError {
    if let Some(error) = error.downcast_ref::<CallError>() {
        return error.clone();
    }
    if matches!(error.downcast_ref::<Trap>(), Some(Trap::Interrupt)) {
        return CallError::Timeout;
    }
    CallError::Trap(error.to_string())
}

// A store has its own engine. Start sections, canonical realloc/post-return and exports all
// run with an armed epoch deadline. Disconnecting the channel wakes the timer immediately.
// The scoped join also establishes that the next call cannot receive a stale interrupt.
fn timed<T>(
    store: &mut Store<HostState>,
    timeout: Duration,
    call: impl FnOnce(&mut Store<HostState>) -> wasmtime::Result<T>,
) -> Result<T, CallError> {
    let deadline = Instant::now() + timeout;
    store.set_epoch_deadline(1);
    let engine = store.engine().clone();
    thread::scope(|scope| {
        let (cancel, wake) = mpsc::channel::<()>();
        thread::Builder::new()
            .name("navak-plugin-deadline".into())
            .spawn_scoped(scope, move || {
                if wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    == Err(mpsc::RecvTimeoutError::Timeout)
                {
                    engine.increment_epoch();
                }
            })
            .map_err(load_error)?;
        if Instant::now() >= deadline {
            return Err(load_error(
                "runtime deadline elapsed before guest execution",
            ));
        }
        let result = call(store);
        drop(cancel);
        let result = result.map_err(guest_error)?;
        if Instant::now() >= deadline {
            return Err(load_error(
                "runtime deadline elapsed without a guest interrupt",
            ));
        }
        Ok(result)
    })
}

struct Instance {
    live: Option<(Store<HostState>, bindings::Plugin)>,
    timeout: Duration,
}

impl Instance {
    fn call<T>(
        &mut self,
        run: impl FnOnce(
            &bindings::Plugin,
            &mut Store<HostState>,
        ) -> wasmtime::Result<Result<T, String>>,
    ) -> Result<T, CallError> {
        let Some((store, plugin)) = self.live.as_mut() else {
            return Err(CallError::Trap("plugin instance has terminated".into()));
        };
        match timed(store, self.timeout, |store| run(plugin, store)) {
            Ok(result) => result.map_err(CallError::Plugin),
            Err(error) => {
                // A trap can leave the guest partway through an operation. Release its
                // memory and code immediately, even if its caller retains the Sandbox.
                self.live = None;
                Err(error)
            }
        }
    }
}

impl PluginInstance for Instance {
    fn activate(&mut self) -> Result<Vec<CommandDecl>, CallError> {
        let commands = self.call(|plugin, store| plugin.call_activate(store))?;
        Ok(commands
            .into_iter()
            .map(|c| CommandDecl {
                id: c.id,
                title: c.title,
                keybinding: c.keybinding,
            })
            .collect())
    }

    fn run_command(&mut self, id: &str, args: &str) -> Result<(), CallError> {
        self.call(|plugin, store| {
            store.data_mut().running_command = true;
            let result = plugin.call_run_command(&mut *store, id, args);
            store.data_mut().running_command = false;
            result
        })
    }

    fn render_panel(&mut self, panel: &str, state: &str) -> Result<RawPanel, CallError> {
        self.call(|plugin, store| plugin.call_render_panel(store, panel, state))
            .map(raw_panel)
    }

    fn on_action(
        &mut self,
        panel: &str,
        action: &str,
        payload: &str,
        fields: &[(String, String)],
    ) -> Result<(), CallError> {
        let fields: Vec<_> = fields
            .iter()
            .map(|(id, value)| types::FieldValue {
                id: id.clone(),
                value: value.clone(),
            })
            .collect();
        self.call(|plugin, store| plugin.call_on_action(store, panel, action, payload, &fields))
    }

    fn render_tool_card(&mut self, call: &ToolCall) -> Result<Option<RawPanel>, CallError> {
        let call = types::ToolCall {
            session: call.session.clone(),
            tool: call.tool.clone(),
            input_json: call.input_json.clone(),
            output_json: call.output_json.clone(),
        };
        self.call(|plugin, store| plugin.call_render_tool_card(store, &call))
            .map(|p| p.map(raw_panel))
    }
}

fn raw_panel(panel: types::Panel) -> RawPanel {
    let nodes = panel
        .nodes
        .into_iter()
        .map(|node| {
            let kind = match node.kind {
                types::NodeKind::Text(text) => RawNodeKind::Text { text },
                types::NodeKind::Heading(text) => RawNodeKind::Heading { text },
                types::NodeKind::List => RawNodeKind::List,
                types::NodeKind::Row => RawNodeKind::Row,
                types::NodeKind::Button(b) => RawNodeKind::Button {
                    action: b.action,
                    label: b.label,
                    payload: b.payload,
                },
                types::NodeKind::Field(f) => RawNodeKind::Field(FieldNode {
                    id: f.id,
                    label: f.label,
                    value: f.value,
                    placeholder: f.placeholder,
                }),
                types::NodeKind::Divider => RawNodeKind::Divider,
            };
            RawNode {
                kind,
                children: node.children,
            }
        })
        .collect();
    RawPanel { nodes }
}
