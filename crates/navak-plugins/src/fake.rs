//! A scripted [`PluginRuntime`] for tests: no WebAssembly, no threads, no sleeping.
//!
//! A [`FakePlugin`] says what each export returns and how much time and memory a call
//! "costs". The fake enforces [`RuntimeLimits`] the way a real runtime must: a call that costs
//! more time than the limit ends in [`CallError::Timeout`], more memory in
//! [`CallError::MemoryLimit`]. Every call is logged, so a test can tell whether the plugin
//! was reached at all.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::manifest::CommandDecl;
use crate::panel::RawPanel;
use crate::runtime::{
    CallError, LoadRequest, PluginInstance, PluginRuntime, RuntimeLimits, ToolCall,
};

/// What a scripted plugin does.
#[derive(Debug, Clone, Default)]
pub struct FakePlugin {
    /// Returned by `activate`.
    pub commands: Vec<CommandDecl>,
    /// Returned by `render-panel`.
    pub panel: RawPanel,
    /// Returned by `render-tool-card`.
    pub card: Option<RawPanel>,
    /// Simulated time of every call.
    pub call_time: Duration,
    /// Simulated peak memory of every call.
    pub call_memory: u64,
    /// When set, every call fails with it.
    pub fail_with: Option<CallError>,
    /// When set, loading fails with this message.
    pub load_error: Option<String>,
}

/// The shared log of a [`FakeRuntime`].
#[derive(Debug, Default, Clone)]
pub struct FakeLog {
    inner: Arc<Mutex<FakeLogInner>>,
}

#[derive(Debug, Default)]
struct FakeLogInner {
    calls: Vec<String>,
    limits: Vec<RuntimeLimits>,
}

impl FakeLog {
    /// The calls made so far, as `export:argument`.
    pub fn calls(&self) -> Vec<String> {
        self.lock().calls.clone()
    }

    /// The limits of every instance loaded so far.
    pub fn limits(&self) -> Vec<RuntimeLimits> {
        self.lock().limits.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeLogInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A runtime whose instances follow a [`FakePlugin`] script.
#[derive(Debug, Default, Clone)]
pub struct FakeRuntime {
    /// The script.
    pub plugin: FakePlugin,
    /// What happened.
    pub log: FakeLog,
}

impl FakeRuntime {
    /// A runtime following `plugin`.
    pub fn new(plugin: FakePlugin) -> Self {
        Self {
            plugin,
            log: FakeLog::default(),
        }
    }
}

impl PluginRuntime for FakeRuntime {
    fn load(&self, request: &LoadRequest) -> Result<Box<dyn PluginInstance>, CallError> {
        if let Some(e) = &self.plugin.load_error {
            return Err(CallError::Load(e.clone()));
        }
        self.log.lock().limits.push(request.limits);
        Ok(Box::new(FakeInstance {
            plugin: self.plugin.clone(),
            limits: request.limits,
            log: self.log.clone(),
        }))
    }
}

struct FakeInstance {
    plugin: FakePlugin,
    limits: RuntimeLimits,
    log: FakeLog,
}

impl FakeInstance {
    fn call(&self, what: String) -> Result<(), CallError> {
        self.log.lock().calls.push(what);
        if self.plugin.call_time > self.limits.call_timeout {
            return Err(CallError::Timeout);
        }
        if self.plugin.call_memory > self.limits.memory_bytes {
            return Err(CallError::MemoryLimit);
        }
        match &self.plugin.fail_with {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }
}

impl PluginInstance for FakeInstance {
    fn activate(&mut self) -> Result<Vec<CommandDecl>, CallError> {
        self.call("activate".into())?;
        Ok(self.plugin.commands.clone())
    }

    fn run_command(&mut self, id: &str, _args: &str) -> Result<(), CallError> {
        self.call(format!("run-command:{id}"))
    }

    fn render_panel(&mut self, panel: &str, _state: &str) -> Result<RawPanel, CallError> {
        self.call(format!("render-panel:{panel}"))?;
        Ok(self.plugin.panel.clone())
    }

    fn on_action(
        &mut self,
        panel: &str,
        action: &str,
        _payload: &str,
        _fields: &[(String, String)],
    ) -> Result<(), CallError> {
        self.call(format!("on-action:{panel}/{action}"))
    }

    fn render_tool_card(&mut self, call: &ToolCall) -> Result<Option<RawPanel>, CallError> {
        self.call(format!("render-tool-card:{}", call.tool))?;
        Ok(self.plugin.card.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::parse_manifest;
    use crate::panel::{RawNode, RawNodeKind};
    use crate::runtime::{HARD_CALL_TIMEOUT, HARD_MEMORY_BYTES, Sandbox, SandboxError};

    fn manifest(limits: &str) -> crate::Manifest {
        parse_manifest(
            format!(
                "format = 1\nid = \"hello\"\nname = \"Hello\"\nversion = \"0.1.0\"\n\
                 publisher = \"acme\"\napi = \"0.1.0\"\n\n\
                 [[commands]]\nid = \"greet\"\ntitle = \"Say hello\"\n\n\
                 [[panels]]\nid = \"main\"\ntitle = \"Hello\"\n\n\
                 [[tool_cards]]\ntool = \"Bash\"\n\n{limits}"
            )
            .as_bytes(),
        )
        .unwrap()
    }

    fn greet() -> CommandDecl {
        CommandDecl {
            id: "greet".into(),
            title: "Say hello".into(),
            keybinding: None,
        }
    }

    fn hello_panel() -> RawPanel {
        RawPanel {
            nodes: vec![RawNode::leaf(RawNodeKind::Text { text: "hi".into() })],
        }
    }

    fn sandbox(plugin: FakePlugin, limits: &str) -> (Sandbox, FakeLog) {
        let runtime = FakeRuntime::new(plugin);
        let log = runtime.log.clone();
        let sb = Sandbox::load(
            &runtime,
            "plugins/hello".into(),
            manifest(limits),
            "00".into(),
        )
        .unwrap();
        (sb, log)
    }

    fn bash_call() -> ToolCall {
        ToolCall {
            session: "s1".into(),
            tool: "Bash".into(),
            input_json: "{}".into(),
            output_json: None,
        }
    }

    #[test]
    fn limits_follow_the_manifest_under_the_hard_ceiling() {
        let (_, log) = sandbox(
            FakePlugin::default(),
            "[limits]\nmemory_mib = 8\ncall_timeout_ms = 100",
        );
        assert_eq!(
            log.limits(),
            [RuntimeLimits {
                memory_bytes: 8 * 1024 * 1024,
                call_timeout: Duration::from_millis(100),
            }]
        );
        let (_, log) = sandbox(
            FakePlugin::default(),
            "[limits]\nmemory_mib = 64\ncall_timeout_ms = 2000",
        );
        assert_eq!(log.limits()[0].memory_bytes, HARD_MEMORY_BYTES);
        assert_eq!(log.limits()[0].call_timeout, HARD_CALL_TIMEOUT);
    }

    #[test]
    fn a_call_past_its_time_or_memory_fails() {
        let slow = FakePlugin {
            call_time: Duration::from_millis(101),
            ..FakePlugin::default()
        };
        let (mut sb, _) = sandbox(slow, "[limits]\ncall_timeout_ms = 100");
        assert_eq!(sb.activate(), Err(SandboxError::Call(CallError::Timeout)));
        let greedy = FakePlugin {
            call_memory: HARD_MEMORY_BYTES + 1,
            ..FakePlugin::default()
        };
        let (mut sb, _) = sandbox(greedy, "[limits]\nmemory_mib = 64");
        assert_eq!(
            sb.run_command("greet", "{}"),
            Err(SandboxError::Call(CallError::MemoryLimit))
        );
        let failing = FakePlugin {
            fail_with: Some(CallError::Trap("unreachable".into())),
            ..FakePlugin::default()
        };
        let (mut sb, _) = sandbox(failing, "");
        assert!(matches!(
            sb.render_panel("main", ""),
            Err(SandboxError::Call(CallError::Trap(_)))
        ));
    }

    #[test]
    fn declared_exports_work_and_undeclared_ones_never_reach_the_plugin() {
        let plugin = FakePlugin {
            commands: vec![greet()],
            panel: hello_panel(),
            card: Some(hello_panel()),
            ..FakePlugin::default()
        };
        let (mut sb, log) = sandbox(plugin, "");
        assert_eq!(sb.activate().unwrap(), [greet()]);
        sb.run_command("greet", "{}").unwrap();
        assert_eq!(sb.render_panel("main", "").unwrap().node_count, 1);
        sb.on_action("main", "save", "", &[]).unwrap();
        assert!(sb.render_tool_card(&bash_call()).unwrap().is_some());
        let before = log.calls().len();
        assert!(matches!(
            sb.run_command("other", ""),
            Err(SandboxError::NotDeclared(_))
        ));
        assert!(matches!(
            sb.render_panel("other", ""),
            Err(SandboxError::NotDeclared(_))
        ));
        assert!(matches!(
            sb.on_action("other", "a", "", &[]),
            Err(SandboxError::NotDeclared(_))
        ));
        let mut call = bash_call();
        call.tool = "Write".into();
        assert!(matches!(
            sb.render_tool_card(&call),
            Err(SandboxError::NotDeclared(_))
        ));
        assert_eq!(
            log.calls().len(),
            before,
            "undeclared calls reached the plugin"
        );
    }

    fn activate(
        commands: Vec<CommandDecl>,
        extra_manifest: &str,
    ) -> Result<Vec<CommandDecl>, SandboxError> {
        let plugin = FakePlugin {
            commands,
            ..FakePlugin::default()
        };
        sandbox(plugin, extra_manifest).0.activate()
    }

    #[test]
    fn activation_preserves_a_declared_subset_in_guest_order() {
        let extra = r#"
[[commands]]
id = "other"
title = "Other"
[[commands]]
id = "last"
title = "Last"
keybinding = "ctrl-l"
"#;
        let last = manifest(extra).commands.pop().unwrap();
        let selected = vec![last, greet()];
        assert_eq!(activate(selected.clone(), extra).unwrap(), selected);
        assert!(activate(Vec::new(), extra).unwrap().is_empty());
    }

    #[test]
    fn activation_rejects_repeated_ids_even_within_the_declared_count() {
        let extra = "[[commands]]\nid = \"other\"\ntitle = \"Other\"";
        assert!(activate(vec![greet(); 2], extra).is_err());
    }

    #[test]
    fn activation_rejects_more_records_than_the_manifest_allows() {
        assert!(activate(vec![greet(); 65], "").is_err());
    }

    #[test]
    fn activation_rejects_another_commands_title() {
        let extra = "[[commands]]\nid = \"other\"\ntitle = \"Other\"";
        let command = CommandDecl {
            title: "Other".into(),
            ..greet()
        };
        assert!(activate(vec![command], extra).is_err());
    }

    #[test]
    fn activation_rejects_an_oversized_title() {
        let title = "界".repeat(80);
        let extra = format!("[[commands]]\nid = \"other\"\ntitle = \"{title}\"");
        let mut command = manifest(&extra).commands.pop().unwrap();
        assert_eq!(
            activate(vec![command.clone()], &extra).unwrap(),
            [command.clone()]
        );
        command.title.push('界');
        assert!(activate(vec![command], &extra).is_err());
    }

    #[test]
    fn activation_rejects_an_undeclared_keybinding() {
        let command = CommandDecl {
            keybinding: Some("ctrl-l".into()),
            ..greet()
        };
        assert!(activate(vec![command], "").is_err());
    }

    #[test]
    fn undeclared_commands_and_oversized_trees_from_the_plugin_are_refused() {
        let mut sneaky = greet();
        sneaky.id = "sneaky".into();
        let (mut sb, _) = sandbox(
            FakePlugin {
                commands: vec![greet(), sneaky],
                ..FakePlugin::default()
            },
            "[[commands]]\nid = \"other\"\ntitle = \"Other\"",
        );
        assert!(matches!(
            sb.activate(),
            Err(SandboxError::UndeclaredCommand(_))
        ));
        // A panel one level deeper than allowed.
        let depth = crate::PanelLimits::PANEL.max_depth + 1;
        let mut nodes: Vec<RawNode> = (1..depth)
            .map(|i| RawNode {
                kind: RawNodeKind::List,
                children: vec![i as u32],
            })
            .collect();
        nodes.push(RawNode::leaf(RawNodeKind::Divider));
        let deep = RawPanel { nodes };
        let (mut sb, _) = sandbox(
            FakePlugin {
                panel: deep.clone(),
                card: Some(deep),
                ..FakePlugin::default()
            },
            "",
        );
        assert!(matches!(
            sb.render_panel("main", ""),
            Err(SandboxError::Panel(_))
        ));
        assert!(matches!(
            sb.render_tool_card(&bash_call()),
            Err(SandboxError::Panel(_))
        ));
    }

    #[test]
    fn a_load_error_is_reported() {
        let runtime = FakeRuntime::new(FakePlugin {
            load_error: Some("not a component".into()),
            ..FakePlugin::default()
        });
        let err = Sandbox::load(&runtime, "x".into(), manifest(""), "00".into()).unwrap_err();
        assert!(matches!(err, SandboxError::Call(CallError::Load(_))));
    }
}
