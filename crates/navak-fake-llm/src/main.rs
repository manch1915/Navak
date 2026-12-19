//! `navak-fake-llm`: the fake model API as a standalone process, for manual runs.
//!
//! ```text
//! navak-fake-llm [--port N] [--command CMD] [--tool NAME] [--model ID]... [--record-bodies] [--proxy]
//! ```
//!
//! The expected key is read from `NAVAK_FAKE_LLM_KEY` (never from the command line);
//! without it any key is accepted. Prints the server's address (and the proxy's) on
//! stdout, runs until stdin closes, then prints the request log as JSON lines.

use std::process::ExitCode;

use navak_fake_llm::{FakeLlm, Options, ProxyOptions, RecordingProxy};
use tokio::io::{AsyncBufReadExt, BufReader};

/// The environment variable with the key the server expects.
const KEY_ENV: &str = "NAVAK_FAKE_LLM_KEY";

struct Args {
    port: u16,
    options: Options,
    proxy: bool,
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        port: 0,
        options: Options::default(),
        proxy: false,
    };
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--port" => {
                parsed.port = value("--port")?
                    .parse()
                    .map_err(|_| "--port needs a number".to_owned())?;
            }
            "--command" => parsed.options.command = Some(value("--command")?),
            "--tool" => parsed.options.tool = value("--tool")?,
            "--model" => parsed.options.models.push(value("--model")?),
            "--record-bodies" => parsed.options.record_bodies = true,
            "--proxy" => parsed.proxy = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    parsed.options.key = std::env::var(KEY_ENV).ok().filter(|key| !key.is_empty());
    Ok(parsed)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(why) => {
            eprintln!("navak-fake-llm: {why}");
            return ExitCode::from(2);
        }
    };
    let server = match FakeLlm::start_on(args.options, args.port).await {
        Ok(server) => server,
        Err(err) => {
            eprintln!("navak-fake-llm: cannot listen: {err}");
            return ExitCode::FAILURE;
        }
    };
    println!("api {}", server.base_url());
    let proxy = if args.proxy {
        match RecordingProxy::start(ProxyOptions {
            tunnel_loopback: true,
        })
        .await
        {
            Ok(proxy) => {
                println!("proxy {}", proxy.url());
                Some(proxy)
            }
            Err(err) => {
                eprintln!("navak-fake-llm: cannot start the proxy: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    // Runs until stdin closes, so a parent that dies takes the server with it.
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(_)) = lines.next_line().await {}

    for record in server.requests() {
        if let Ok(line) = serde_json::to_string(&record) {
            println!("{line}");
        }
    }
    for record in proxy.iter().flat_map(RecordingProxy::requests) {
        if let Ok(line) = serde_json::to_string(&record) {
            println!("{line}");
        }
    }
    ExitCode::SUCCESS
}
