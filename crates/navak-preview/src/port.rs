//! Choosing the port, with Claude Code Desktop's `autoPort` rules.
//!
//! - The preferred port is free: it is used.
//! - It is taken and `autoPort` is `true`: a free port is picked.
//! - It is taken and `autoPort` is `false`: the start fails; the server needs that port.
//! - It is taken and `autoPort` is not set: a free port is picked, except when the server
//!   starts through an `npm`/`yarn`/`pnpm`/`bun` script whose port is fixed inside the script
//!   (or the script cannot be read) and the arguments pass no port. Moving the port would
//!   then do nothing, so the start fails with a hint.
//!
//! The chosen port reaches the server as `PORT` and, when the arguments carry `--port`,
//! `--port=N` or `-p`, as the rewritten value.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use crate::config::{AutoPort, ServerCommand, ServerConfig};

/// Why the start cannot get a port.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PortError {
    /// The port is taken and the entry says `autoPort: false`.
    #[error("port {port} is in use and the entry requires it (autoPort is false)")]
    BusyFixed {
        /// The port.
        port: u16,
    },
    /// The port is taken and fixed inside the package script.
    #[error(
        "port {port} is in use and the package script sets it itself; free the port, \
         remove the port from the script, or set autoPort to true if the script reads PORT"
    )]
    BusyPinned {
        /// The port.
        port: u16,
    },
    /// No free port could be found.
    #[error("no free port: {0}")]
    NoFreePort(#[source] std::io::Error),
}

/// The port the server gets and the arguments that carry it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortPlan {
    /// The port.
    pub port: u16,
    /// Arguments after the rewrite of `--port`/`-p`.
    pub args: Vec<String>,
    /// Whether the port differs from the preferred one.
    pub moved: bool,
}

/// Whether something on this machine already listens on `port`: either a connection to it
/// succeeds (IPv4 or IPv6 loopback) or the port cannot be bound. Both are checked because on Windows a socket bound
/// to `0.0.0.0` does not always stop a later bind to `127.0.0.1`.
pub async fn in_use(port: u16) -> bool {
    for ip in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ] {
        let connect = tokio::time::timeout(
            Duration::from_millis(300),
            tokio::net::TcpStream::connect(SocketAddr::new(ip, port)),
        )
        .await;
        if matches!(connect, Ok(Ok(_))) {
            return true;
        }
    }
    TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).is_err()
}

/// A port nobody listens on right now, from the system's ephemeral range.
///
/// # Errors
///
/// The bind error when the system has no free port.
pub fn free_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    Ok(listener.local_addr()?.port())
}

/// Chooses the port for `server`. `preferred_busy` says whether its port is taken (see
/// [`in_use`]); `pick` gives a free port.
///
/// # Errors
///
/// [`PortError`] when the preferred port is taken and may not be moved.
pub fn plan(
    server: &ServerConfig,
    preferred_busy: bool,
    pick: impl FnOnce() -> std::io::Result<u16>,
) -> Result<PortPlan, PortError> {
    let args = server
        .command
        .as_ref()
        .map(|command| command.args.clone())
        .unwrap_or_default();
    let preferred = server.port;
    if !preferred_busy {
        let (args, _) = rewrite_port_args(&args, preferred);
        return Ok(PortPlan {
            port: preferred,
            args,
            moved: false,
        });
    }
    match server.auto_port {
        AutoPort::Fixed => return Err(PortError::BusyFixed { port: preferred }),
        AutoPort::Unset => {
            if let Some(command) = &server.command
                && !has_port_arg(&command.args)
                && script_pins_port(command, &server.cwd)
            {
                return Err(PortError::BusyPinned { port: preferred });
            }
        }
        AutoPort::Free => {}
    }
    let port = pick().map_err(PortError::NoFreePort)?;
    let (args, _) = rewrite_port_args(&args, port);
    Ok(PortPlan {
        port,
        args,
        moved: port != preferred,
    })
}

fn has_port_arg(args: &[String]) -> bool {
    args.iter()
        .any(|arg| arg == "--port" || arg == "-p" || arg.starts_with("--port="))
}

/// `args` with the value of `--port N`, `--port=N` and `-p N` set to `port`. Returns whether
/// anything changed.
pub fn rewrite_port_args(args: &[String], port: u16) -> (Vec<String>, bool) {
    rewrite_args(args, &port.to_string())
}

/// Preview the arguments the child will receive. A movable port is displayed
/// as the same binding that will be supplied in the child's PORT environment.
pub fn review_args(args: &[String], port_value: &str) -> Vec<String> {
    rewrite_args(args, port_value).0
}

fn rewrite_args(args: &[String], port: &str) -> (Vec<String>, bool) {
    let mut out = Vec::with_capacity(args.len());
    let mut changed = false;
    let mut replace_next = false;
    for arg in args {
        if replace_next {
            replace_next = false;
            if arg.parse::<u16>().is_ok() {
                changed |= arg != port;
                out.push(port.to_owned());
                continue;
            }
        }
        if arg == "--port" || arg == "-p" {
            replace_next = true;
            out.push(arg.clone());
        } else if let Some(value) = arg.strip_prefix("--port=") {
            changed |= value != port;
            out.push(format!("--port={port}"));
        } else {
            out.push(arg.clone());
        }
    }
    (out, changed)
}

/// Whether the package script `command` runs sets its port itself (or cannot be read, which
/// counts as setting it, as in Claude Code Desktop). Commands other than package managers
/// never pin.
fn script_pins_port(command: &ServerCommand, cwd: &Path) -> bool {
    let program = Path::new(&command.program)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(program.as_str(), "npm" | "yarn" | "pnpm" | "bun") {
        return false;
    }
    let Some(script) = script_name(&program, &command.args) else {
        return true;
    };
    let Ok(text) = std::fs::read_to_string(cwd.join("package.json")) else {
        return true;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return true;
    };
    match json
        .get("scripts")
        .and_then(|scripts| scripts.get(&script))
        .and_then(|body| body.as_str())
    {
        Some(body) => PINNED.as_ref().is_none_or(|re| re.is_match(body)),
        None => true,
    }
}

/// `--port 3000`, `--port=3000`, `-p 3000`, `PORT=3000` inside a script. `None` only if the
/// literal pattern failed to compile, which the tests rule out; it then counts as pinned.
static PINNED: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r"(?:--port[= ]\s*|-p\s+|\bPORT=)\d+").ok());

/// The script `npm run dev`, `npm start`, `yarn dev`, `pnpm run dev`, `bun run dev` runs.
fn script_name(program: &str, args: &[String]) -> Option<String> {
    let mut words = args.iter().filter(|arg| !arg.starts_with('-'));
    let first = words.next()?;
    if first == "run" || (program == "npm" && first == "run-script") {
        return words.next().cloned();
    }
    if program == "npm" && !matches!(first.as_str(), "start" | "test" | "restart" | "stop") {
        // `npm exec`, `npm x` and the like run no script.
        return None;
    }
    Some(first.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn server(program: &str, args: &[&str], auto_port: AutoPort, cwd: PathBuf) -> ServerConfig {
        ServerConfig {
            name: "s".into(),
            command: Some(ServerCommand {
                program: program.into(),
                args: args.iter().map(|a| (*a).to_owned()).collect(),
            }),
            cwd,
            env: BTreeMap::new(),
            port: 3000,
            auto_port,
            url: None,
            ready: None,
        }
    }

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn port_arguments_are_rewritten() {
        let (args, changed) = rewrite_port_args(
            &strings(&[
                "dev",
                "--port",
                "3000",
                "-p",
                "3000",
                "--port=3000",
                "--host",
            ]),
            4100,
        );
        assert!(changed);
        assert_eq!(
            args,
            strings(&[
                "dev",
                "--port",
                "4100",
                "-p",
                "4100",
                "--port=4100",
                "--host"
            ])
        );
        let (args, changed) = rewrite_port_args(&strings(&["-p", "x"]), 4100);
        assert!(!changed);
        assert_eq!(args, strings(&["-p", "x"]));
    }

    #[test]
    fn a_free_preferred_port_is_kept() {
        let s = server("node", &["s.js"], AutoPort::Fixed, PathBuf::from("."));
        let plan = plan(&s, false, || unreachable!()).unwrap();
        assert_eq!(plan.port, 3000);
        assert!(!plan.moved);
    }

    #[test]
    fn a_busy_port_with_auto_port_false_fails() {
        let s = server("node", &["s.js"], AutoPort::Fixed, PathBuf::from("."));
        assert!(matches!(
            plan(&s, true, || Ok(5000)),
            Err(PortError::BusyFixed { port: 3000 })
        ));
    }

    #[test]
    fn a_busy_port_with_auto_port_true_moves() {
        let s = server(
            "npm",
            &["run", "dev", "--", "--port", "3000"],
            AutoPort::Free,
            ".".into(),
        );
        let plan = plan(&s, true, || Ok(5000)).unwrap();
        assert_eq!(plan.port, 5000);
        assert!(plan.moved);
        assert_eq!(plan.args, strings(&["run", "dev", "--", "--port", "5000"]));
    }

    #[test]
    fn unset_auto_port_respects_a_script_that_pins_the_port() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts": {"dev": "next dev -p 3000", "free": "vite", "env": "cross-env PORT=3000 node s.js"}}"#,
        )
        .unwrap();
        let cwd = dir.path().to_path_buf();
        let pinned = server("npm", &["run", "dev"], AutoPort::Unset, cwd.clone());
        assert!(matches!(
            plan(&pinned, true, || Ok(5000)),
            Err(PortError::BusyPinned { .. })
        ));
        let pinned = server("yarn", &["env"], AutoPort::Unset, cwd.clone());
        assert!(plan(&pinned, true, || Ok(5000)).is_err());
        let free = server("pnpm", &["run", "free"], AutoPort::Unset, cwd.clone());
        assert_eq!(plan(&free, true, || Ok(5000)).unwrap().port, 5000);
        // The port in the arguments overrides the script, so moving works.
        let overridden = server(
            "npm",
            &["run", "dev", "--", "-p", "3000"],
            AutoPort::Unset,
            cwd.clone(),
        );
        assert_eq!(plan(&overridden, true, || Ok(5000)).unwrap().port, 5000);
        // A script that cannot be found counts as pinned.
        let missing = server("npm", &["run", "nope"], AutoPort::Unset, cwd);
        assert!(plan(&missing, true, || Ok(5000)).is_err());
        // Not a package manager: moved.
        let plain = server(
            "python",
            &["-m", "http.server"],
            AutoPort::Unset,
            ".".into(),
        );
        assert_eq!(plan(&plain, true, || Ok(5000)).unwrap().port, 5000);
    }

    #[tokio::test]
    async fn in_use_sees_a_listener() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(in_use(port).await);
        drop(listener);
        let free = free_port().unwrap();
        assert!(!in_use(free).await);
    }
}
