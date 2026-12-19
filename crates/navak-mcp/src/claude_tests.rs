// Synthetic configurations only; every secret value is fake.

use serde_json::json;

use super::*;

const FAKE_VALUES: &[&str] = &[
    "fake-user-key-1",
    "fake-project-token-2",
    "fake-header-3",
    "fake-plugin-secret-4",
    "fake-codex-bearer-5",
    "fake-opaque-6",
];

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    project: PathBuf,
    plugin: PathBuf,
    server_exe: PathBuf,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("npx.cmd"), "rem fake").unwrap();
    let server_exe = bin.join("server.exe");
    std::fs::write(&server_exe, "fake").unwrap();
    let project = root.join("My Shop");
    std::fs::create_dir_all(project.join("tools")).unwrap();
    std::fs::write(project.join("tools").join("run.cmd"), "rem fake").unwrap();
    std::fs::write(
        project.join(".mcp.json"),
        json!({"mcpServers": {
            "shared-db": {"command": "npx", "args": ["-y", "db-mcp"]},
            "unapproved": {"command": "npx", "args": ["evil"]},
            "refused": {"command": "npx"}
        }})
        .to_string(),
    )
    .unwrap();
    let plugin = root.join("plugins").join("cache").join("p1");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("servers")).unwrap();
    std::fs::write(plugin.join("servers").join("srv.exe"), "fake").unwrap();
    std::fs::write(
        plugin.join(".mcp.json"),
        json!({"mcpServers": {"stage": {
            "command": "${CLAUDE_PLUGIN_ROOT}/servers/srv.exe",
            "env": {"PLUGIN_SECRET": "fake-plugin-secret-4", "LOG_LEVEL": "debug"}
        }}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        plugin.join(".claude-plugin").join("plugin.json"),
        json!({"name": "p1", "mcpServers": {"inline": {"command": "npx", "args": ["inline-mcp"]}}})
            .to_string(),
    )
    .unwrap();
    World {
        _dir: dir,
        root,
        project,
        plugin,
        server_exe,
    }
}

fn texts(world: &World) -> ClaudeTexts {
    let project = world.project.display().to_string();
    let gone = world.root.join("deleted").display().to_string();
    let claude = json!({
        "numStartups": 1,
        "mcpServers": {
            "local-http": {"type": "http", "url": "http://127.0.0.1:9000/mcp"},
            "keyed-http": {"type": "http", "url": "https://api.example.test/mcp",
                           "headers": {"X-Api-Key": "fake-user-key-1", "X-Trace": "true"}},
            "fs": {"type": "stdio", "command": world.server_exe.display().to_string(),
                   "args": ["--root", "C:\\work"],
                   "env": {"FS_TOKEN": "fake-project-token-2", "FS_PORT": "3000",
                           "FS_OPAQUE": "fake-opaque-6", "HOME_DIR": "C:\\Users\\x"}},
            "oauth-remote": {"type": "http", "url": "https://mcp.example.test/mcp"},
            "with-oauth": {"type": "http", "url": "https://mcp2.example.test/mcp",
                           "headers": {"X-Trace": "1"}, "oauth": {"clientId": "abc"}},
            "connector": {"type": "http", "url": "https://api.anthropic.com/mcp/x",
                          "headers": {"Authorization": "Bearer fake-header-3"}},
            "old-sse": {"type": "sse", "url": "https://sse.example.test/sse",
                        "headers": {"Authorization": "Bearer fake-header-3"}},
            "via-proxy": {"type": "http", "url": "http://127.0.0.1:8770/real/mcp"},
            "missing-cmd": {"command": "no-such-program-xyz"},
            "rel-missing": {"command": "./nowhere/run.cmd"},
            "env-ref": {"command": "npx", "env": {"API_KEY": "${FAKE_ENV_KEY}"}}
        },
        "projects": {
            project: {
                "mcpServers": {
                    "fs": {"command": "npx", "args": ["other-fs"]},
                    "rel-tool": {"command": "tools/run.cmd"},
                    "off": {"command": "npx"}
                },
                "disabledMcpServers": ["off"],
                "enabledMcpjsonServers": ["shared-db"],
                "disabledMcpjsonServers": ["refused"]
            },
            gone: {"mcpServers": {"ghost": {"command": "npx"}}}
        }
    });
    let settings = json!({"enabledPlugins": {"p1@m": true, "p2@m": false}});
    let installed = json!({"version": 2, "plugins": {
        "p1@m": [{"scope": "user", "installPath": world.plugin.display().to_string()}],
        "p2@m": [{"scope": "user", "installPath": world.root.display().to_string()}]
    }});
    let codex = r#"
[mcp_servers.keyed-http]
command = "npx"
args = ["other"]

[mcp_servers.codex-only]
url = "https://codex.example.test/mcp"
bearer_token_env_var = "CODEX_BEARER"
"#;
    let proxy = json!({
        "mcpProxy": {"addr": "127.0.0.1:8770"},
        "mcpServers": {"real": {"command": world.server_exe.display().to_string(),
                                "env": {"REAL_SECRET": "fake-opaque-6"}}}
    });
    ClaudeTexts {
        claude_json: Some(claude.to_string()),
        settings: Some(settings.to_string()),
        installed_plugins: Some(installed.to_string()),
        codex_config: Some(codex.into()),
        mcp_proxy: Some(proxy.to_string()),
    }
}

fn env_of(world: &World) -> impl Fn(&str) -> Option<String> + '_ {
    move |name: &str| match name {
        "PATH" => Some(world.root.join("bin").display().to_string()),
        "PATHEXT" => Some(".CMD;.EXE".into()),
        "FAKE_ENV_KEY" => Some("fake-header-3".into()),
        "CODEX_BEARER" => Some("fake-codex-bearer-5".into()),
        _ => None,
    }
}

fn plan(world: &World) -> ClaudePlan {
    let env = env_of(world);
    plan_from_texts(&texts(world), &env).unwrap()
}

fn planned<'a>(plan: &'a ClaudePlan, name: &str) -> &'a PlannedServer {
    plan.servers
        .iter()
        .find(|server| server.spec.name.as_str() == name)
        .unwrap_or_else(|| panic!("{name} not planned: {plan:?}"))
}

fn reason<'a>(plan: &'a ClaudePlan, name: &str) -> &'a str {
    &plan
        .not_imported
        .iter()
        .find(|skipped| skipped.name == name)
        .unwrap_or_else(|| panic!("{name} not listed as skipped"))
        .reason
}

#[test]
fn each_type_and_scope_should_map_to_a_server() {
    let world = world();
    let plan = plan(&world);
    let names: Vec<&str> = plan.servers.iter().map(|s| s.spec.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "env-ref",
            "fs",
            "keyed-http",
            "local-http",
            "via-proxy",
            "stage",
            "inline",
            "codex-only",
            "fs-my-shop",
            "rel-tool",
            "shared-db"
        ]
    );
    // http: plain header stays, credential header is a secret.
    let Transport::Http {
        url,
        headers,
        secret_headers,
    } = &planned(&plan, "keyed-http").spec.transport
    else {
        panic!("keyed-http is http")
    };
    assert_eq!(url, "https://api.example.test/mcp");
    assert_eq!(headers.get("X-Trace").map(String::as_str), Some("true"));
    assert_eq!(secret_headers, &["X-Api-Key"]);
    // stdio: port and path settings plain, the rest secret.
    let fs = planned(&plan, "fs");
    let Transport::Stdio {
        env, secret_env, ..
    } = &fs.spec.transport
    else {
        panic!("fs is stdio")
    };
    assert_eq!(
        env.keys().map(String::as_str).collect::<Vec<_>>(),
        ["FS_PORT", "HOME_DIR"]
    );
    assert_eq!(secret_env, &["FS_OPAQUE", "FS_TOKEN"]);
    assert!(fs.user && fs.projects.is_empty());
    // The project's own `fs` differs: renamed after the folder, bound to the project.
    let project_fs = planned(&plan, "fs-my-shop");
    assert!(!project_fs.user);
    assert_eq!(project_fs.projects, [world.project.display().to_string()]);
    // A relative command resolves against the project folder, which is also its cwd.
    let Transport::Stdio { command, cwd, .. } = &planned(&plan, "rel-tool").spec.transport else {
        panic!("rel-tool is stdio")
    };
    assert!(Path::new(command).is_absolute() && Path::new(command).is_file());
    assert_eq!(cwd.as_deref(), Some(world.project.as_path()));
    // The proxy pointer became the real stdio server, its secret moved along.
    let proxied = planned(&plan, "via-proxy");
    assert!(matches!(proxied.spec.transport, Transport::Stdio { .. }));
    assert_eq!(proxied.secrets[0].0, "REAL_SECRET");
    // The plugin root was filled in; the env reference was expanded into a secret.
    let Transport::Stdio { command, env, .. } = &planned(&plan, "stage").spec.transport else {
        panic!("stage is stdio")
    };
    assert!(command.starts_with(&world.plugin.display().to_string()));
    assert_eq!(env.get("LOG_LEVEL").map(String::as_str), Some("debug"));
    assert_eq!(
        planned(&plan, "env-ref").secrets[0].1.expose_str(),
        Some("fake-header-3")
    );
}

#[test]
fn unusable_servers_should_be_listed_with_a_reason() {
    let world = world();
    let plan = plan(&world);
    assert!(reason(&plan, "oauth-remote").contains("OAuth"));
    assert!(reason(&plan, "with-oauth").contains("OAuth"));
    assert!(reason(&plan, "connector").contains("claude.ai connector"));
    assert!(reason(&plan, "old-sse").contains("SSE"));
    assert!(reason(&plan, "missing-cmd").contains("not found on PATH"));
    assert!(reason(&plan, "rel-missing").contains("does not resolve"));
    assert!(reason(&plan, "unapproved").contains("never approved"));
    assert!(reason(&plan, "refused").contains("refused"));
    assert!(reason(&plan, "off").contains("switched off"));
    assert!(reason(&plan, "ghost").contains("no longer exists"));
    // Codex's `keyed-http` differs from Claude Code's: the first definition wins.
    assert!(reason(&plan, "keyed-http").contains("differently"));
    // The bearer variable of Codex's server is set, but it has no other credentials:
    // imported with the bearer as a secret header.
    let skipped: Vec<&str> = plan.not_imported.iter().map(|s| s.name.as_str()).collect();
    assert!(!skipped.contains(&"codex-only"), "{skipped:?}");
    let all = format!("{plan:?}");
    for fake in FAKE_VALUES {
        assert!(!all.contains(fake), "{fake} leaked into the plan's Debug");
    }
}

#[test]
fn secret_values_should_reach_only_the_secret_list() {
    let world = world();
    let mut config = McpConfig::default();
    let merge = merge_claude_import(plan(&world), &mut config, ALL_PROFILE).unwrap();
    let toml = toml::to_string_pretty(&config).unwrap();
    let shown = format!("{merge:?}");
    for fake in FAKE_VALUES {
        assert!(!toml.contains(fake), "{fake} leaked into mcp.toml");
        assert!(!shown.contains(fake), "{fake} leaked into the merge result");
    }
    let stored: Vec<(String, String)> = merge
        .secrets
        .iter()
        .map(|(server, name, value)| {
            (
                format!("{server}/{name}"),
                value.expose_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    for (key, value) in [
        ("keyed-http/X-Api-Key", "fake-user-key-1"),
        ("fs/FS_TOKEN", "fake-project-token-2"),
        ("stage/PLUGIN_SECRET", "fake-plugin-secret-4"),
        ("codex-only/Authorization", "Bearer fake-codex-bearer-5"),
    ] {
        assert!(
            stored.iter().any(|(k, v)| k == key && v == value),
            "{key} not stored"
        );
    }
    let fs = merge
        .servers
        .iter()
        .find(|s| s.name.as_str() == "fs")
        .unwrap();
    assert_eq!(fs.secrets, ["FS_OPAQUE", "FS_TOKEN"]);
}

#[test]
fn scopes_should_map_to_profiles() {
    let world = world();
    let mut config = McpConfig::default();
    let merge = merge_claude_import(plan(&world), &mut config, ALL_PROFILE).unwrap();
    let profile_name = project_profile(&world.project.to_string_lossy());
    assert_eq!(
        merge.profiles.as_slice(),
        std::slice::from_ref(&profile_name)
    );
    let profile = config
        .profiles
        .iter()
        .find(|p| p.name == profile_name)
        .unwrap();
    let members: Vec<&str> = profile.servers.iter().map(ServerName::as_str).collect();
    // User-wide servers first, then the project's own.
    assert!(
        members.starts_with(&["env-ref", "fs", "keyed-http"]),
        "{members:?}"
    );
    assert!(
        members.ends_with(&["fs-my-shop", "rel-tool", "shared-db"]),
        "{members:?}"
    );
    let fs = merge
        .servers
        .iter()
        .find(|s| s.name.as_str() == "fs")
        .unwrap();
    assert_eq!(fs.profiles, ["all", &profile_name]);
    let shop = merge
        .servers
        .iter()
        .find(|s| s.name.as_str() == "shared-db")
        .unwrap();
    assert_eq!(shop.profiles, [profile_name]);
    assert!(
        !config
            .profile_servers(ALL_PROFILE)
            .unwrap()
            .iter()
            .any(|spec| spec.name == shop.name)
    );

    // A named default profile gets the user-wide servers.
    let mut named = McpConfig {
        servers: Vec::new(),
        profiles: vec![Profile {
            name: "daily".into(),
            servers: Vec::new(),
        }],
    };
    merge_claude_import(plan(&world), &mut named, "daily").unwrap();
    let daily = named.profiles.iter().find(|p| p.name == "daily").unwrap();
    assert!(daily.servers.iter().any(|s| s.as_str() == "fs"));
    assert!(!daily.servers.iter().any(|s| s.as_str() == "shared-db"));
}

#[test]
fn project_credentials_for_the_same_endpoint_keep_separate_servers() {
    let world = world();
    let project = world.project.display().to_string();
    let entry =
        |value: &str| json!({"url": "https://example.test/mcp", "headers": {"X-Api-Key": value}});
    let sources = ClaudeTexts {
        claude_json: Some(
            json!({
                "mcpServers": {"db": entry("user-test-value")},
                "projects": {project: {"mcpServers": {"db": entry("project-test-value")}}}
            })
            .to_string(),
        ),
        ..Default::default()
    };
    let plan = plan_from_texts(&sources, &env_of(&world)).unwrap();
    assert_eq!(plan.servers.len(), 2);
    assert_ne!(plan.servers[0].spec.name, plan.servers[1].spec.name);
    assert_eq!(
        plan.servers[1].secrets[0].1.expose_str(),
        Some("project-test-value")
    );
}

#[test]
fn clashes_should_skip_equal_and_rename_different() {
    let world = world();
    let first = plan(&world);
    let equal = planned(&first, "local-http").spec.clone();
    let mut different = planned(&first, "keyed-http").spec.clone();
    different.transport = Transport::Http {
        url: "https://elsewhere.example.test/mcp".into(),
        headers: BTreeMap::new(),
        secret_headers: Vec::new(),
    };
    let mut config = McpConfig {
        servers: vec![equal, different.clone()],
        profiles: Vec::new(),
    };
    let merge = merge_claude_import(first, &mut config, ALL_PROFILE).unwrap();
    let action = |name: &str| {
        merge
            .servers
            .iter()
            .find(|s| s.source_name == name && s.origin == "~/.claude.json")
            .map(|s| (s.name.to_string(), s.action))
            .unwrap()
    };
    assert_eq!(
        action("local-http"),
        ("local-http".into(), MergeAction::Present)
    );
    assert_eq!(
        action("keyed-http"),
        ("keyed-http-claude".into(), MergeAction::Renamed)
    );
    // The owner's own server is untouched; the secret follows the new name.
    assert!(config.servers.contains(&different));
    assert!(
        merge
            .secrets
            .iter()
            .any(|(server, name, _)| server.as_str() == "keyed-http-claude" && name == "X-Api-Key")
    );
}

#[test]
fn an_existing_account_is_never_used_for_another_imported_account() {
    let world = world();
    let name = ServerName::new("keyed-http").unwrap();
    let mut config = McpConfig::default();
    config
        .servers
        .push(planned(&plan(&world), name.as_str()).spec.clone());
    let store = crate::MemorySecrets::new();
    store.insert(name, "X-Api-Key", "other-test-account");
    let merge =
        merge_claude_import_with_store(plan(&world), &mut config, ALL_PROFILE, &store).unwrap();
    assert!(
        merge
            .servers
            .iter()
            .any(|s| s.name.as_str() == "keyed-http-claude" && s.action == MergeAction::Renamed)
    );
}

#[test]
fn distinct_project_paths_and_existing_profiles_keep_their_own_members() {
    assert_ne!(
        project_profile("C:/one/shop"),
        project_profile("C:/two/shop")
    );
    let world = world();
    let original = Profile {
        name: project_profile(&world.project.to_string_lossy()),
        servers: Vec::new(),
    };
    let mut config = McpConfig {
        profiles: vec![original.clone()],
        ..Default::default()
    };
    let merge = merge_claude_import(plan(&world), &mut config, ALL_PROFILE).unwrap();
    assert!(config.profiles.contains(&original));
    assert!(!merge.profiles.contains(&original.name));
}

#[test]
fn restrictions_and_credentials_that_cannot_be_preserved_are_reported_without_values() {
    let world = world();
    let sources = ClaudeTexts {
        codex_config: Some("[mcp_servers.limited]\ncommand='npx'\nenabled_tools=['read']".into()),
        claude_json: Some(json!({"mcpServers": {"wrapped": {"command": "npx", "args": ["--header", "Authorization: Bearer private-test-value"]}}}).to_string()),
        ..Default::default()
    };
    let result = plan_from_texts(&sources, &env_of(&world)).unwrap();
    assert!(result.servers.is_empty());
    assert!(reason(&result, "limited").contains("restrictions"));
    assert!(reason(&result, "wrapped").contains("argument 2"));
    assert!(!format!("{result:?}").contains("private-test-value"));
}

#[test]
fn a_second_import_should_change_nothing() {
    let world = world();
    let mut config = McpConfig {
        servers: vec![ServerSpec::new(
            ServerName::new("keyed-http").unwrap(),
            Transport::Http {
                url: "https://elsewhere.example.test/mcp".into(),
                headers: BTreeMap::new(),
                secret_headers: Vec::new(),
            },
        )],
        profiles: Vec::new(),
    };
    let store = crate::MemorySecrets::new();
    let first =
        merge_claude_import_with_store(plan(&world), &mut config, ALL_PROFILE, &store).unwrap();
    for (name, key, secret) in first.secrets {
        crate::SecretSink::put(&store, &name, &key, &secret).unwrap();
    }
    let after_first = config.clone();
    let again =
        merge_claude_import_with_store(plan(&world), &mut config, ALL_PROFILE, &store).unwrap();
    assert_eq!(config, after_first);
    assert!(again.secrets.is_empty());
    assert!(again.profiles.is_empty());
    assert!(
        again
            .servers
            .iter()
            .all(|server| server.action == MergeAction::Present),
        "{:?}",
        again.servers
    );
}

#[test]
fn plain_settings_should_be_told_from_credentials() {
    for (key, value) in [
        ("LOG_LEVEL", "info"),
        ("PORT", "8080"),
        ("DEBUG", "true"),
        ("PYTHONIOENCODING", "utf-8"),
        ("DATA_DIR", "C:\\data"),
    ] {
        assert!(plain_setting(key, value), "{key}");
    }
    for (key, value) in [
        ("GITHUB_TOKEN", "1"),
        ("MODE", "fake-mode"),
        ("DATA_DIR", "relative"),
        ("ID", "1234567"),
        ("X", "sk-abc"),
        ("CONFIG_PATH", "C:\\x?token=1"),
    ] {
        assert!(!plain_setting(key, value), "{key}");
    }
}

#[test]
fn references_to_credentials_in_a_command_line_should_be_refused() {
    let env = |name: &str| (name == "API_TOKEN").then(|| "fake".to_owned());
    let refused = expand("--key=${API_TOKEN}", None, &env, false).unwrap_err();
    assert!(refused.contains("API_TOKEN") && !refused.contains("fake"));
    assert_eq!(
        expand("${API_TOKEN}", None, &env, true).unwrap(),
        "fake".to_owned()
    );
    assert_eq!(
        expand("${UNSET:-dflt}/x", None, &env, false).unwrap(),
        "dflt/x"
    );
    assert!(expand("${UNSET}", None, &env, true).is_err());
}

#[test]
fn files_layer_should_read_the_sources_from_disk() {
    let world = world();
    let texts = texts(&world);
    let claude = world.root.join(".claude.json");
    std::fs::write(&claude, texts.claude_json.unwrap()).unwrap();
    let plan = plan_claude_import(&ClaudeSources {
        claude_json: Some(claude),
        claude_dir: Some(world.root.join("absent")),
        codex_config: None,
        mcp_proxy: None,
    })
    .unwrap();
    assert!(plan.servers.iter().any(|s| s.spec.name.as_str() == "fs"));
    assert!(reason(&plan, "via-proxy").contains("old MCP proxy"));
}
