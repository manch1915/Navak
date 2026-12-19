//! The agent keeps this stdio transport open. Only tool calls start the local reader process.
mod input;
mod worker;

use navak_core::model::SessionId;
use navak_desktop::stdio::{MAX_FRAME as MAX_STDIO_FRAME, offered_tools};
use navak_ipc::Client;
use serde_json::{Value, json};
use std::process::ExitCode;
use tokio::io::{AsyncWriteExt, BufReader};
use worker::Worker;

fn encode_response(id: &Value, response: &Value) -> serde_json::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(response)?;
    if bytes.len() >= MAX_STDIO_FRAME {
        let mut error = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":"Desktop response exceeds the frame limit"}});
        bytes = serde_json::to_vec(&error)?;
        if bytes.len() >= MAX_STDIO_FRAME {
            error["id"] = Value::Null;
            bytes = serde_json::to_vec(&error)?;
        }
    }
    bytes.push(b'\n');
    Ok(bytes)
}

fn error(id: &Value, code: i32, message: &'static str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

async fn call(worker: &mut Option<Worker>, session: &str, id: &Value, params: &Value) -> Value {
    let invalid = match params["name"].as_str() {
        Some("desktop_apps") => "Invalid desktop application list request",
        Some("desktop_snapshot") => "Invalid desktop snapshot request",
        Some("desktop_request_access") => "Invalid desktop request",
        _ => return error(id, -32601, "Unknown method or tool"),
    };
    let args = match params.get("arguments") {
        Some(value) if value.is_object() => value.clone(),
        None => json!({}),
        _ => return error(id, -32602, invalid),
    };
    let params = json!({"name":params["name"],"arguments":args});
    if worker.as_mut().is_some_and(|child| !child.is_running())
        && let Some(finished) = worker.take()
    {
        finished.stop().await;
    }
    let active = match worker {
        Some(child) => child,
        None => {
            let Ok(child) = Worker::start(session).await else {
                return error(id, -32603, "Desktop worker unavailable");
            };
            worker.insert(child)
        }
    };
    match active.call(&params).await {
        Ok(mut reply) => {
            reply["id"] = id.clone();
            reply
        }
        Err(_) => {
            // The worker may have posted an access card before it lost the reply.
            // This request is never replayed.
            if let Some(active) = worker.take() {
                active.stop().await;
            }
            error(id, -32603, "Desktop worker unavailable")
        }
    }
}

pub(super) async fn serve(
    client: Client,
    session: String,
    worker_mode: bool,
) -> anyhow::Result<ExitCode> {
    navak_win::desktop_window::activate_manifest_dpi()?;
    if worker_mode {
        Box::pin(navak_desktop::stdio::serve(client, SessionId(session))).await?;
        return Ok(ExitCode::SUCCESS);
    }
    let minor = client.welcome().protocol_version.minor;
    drop(client);
    let mut input = input::Input::new(BufReader::new(tokio::io::stdin()));
    let mut output = tokio::io::stdout();
    let mut worker: Option<Worker> = None;
    let mut reader = navak_win::pipe_peer::PipeReaderProbe::new(&std::io::stdout());
    loop {
        let line = {
            let next = input.next();
            tokio::pin!(next);
            if let Some(active) = worker.as_ref() {
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(active.idle_at) => {
                        if let Some(active) = worker.take() { active.stop().await; }
                        next.await?
                    }
                    line = &mut next => line?,
                }
            } else {
                next.await?
            }
        };
        let Some(line) = line else {
            break;
        };
        let message: Value = serde_json::from_slice(&line)
            .map_err(|_| anyhow::anyhow!("Invalid desktop MCP frame"))?;
        let Some(id) = message.get("id") else {
            continue;
        };
        let response = match message["method"].as_str() {
            Some("initialize") => json!({"jsonrpc":"2.0","id":id,"result":{
                "protocolVersion":"2025-06-18","capabilities":{"tools":{}},
                "serverInfo":{"name":"navak-desktop","version":env!("CARGO_PKG_VERSION")}}}),
            Some("ping") => json!({"jsonrpc":"2.0","id":id,"result":{}}),
            Some("tools/list") => {
                json!({"jsonrpc":"2.0","id":id,"result":{"tools":offered_tools(minor)}})
            }
            Some("tools/call") => {
                match input
                    .until_result(
                        id,
                        &mut reader,
                        call(&mut worker, &session, id, &message["params"]),
                    )
                    .await?
                {
                    input::Wait::Reply(reply) => reply,
                    stopped => {
                        if let Some(active) = worker.take() {
                            active.abort().await;
                        }
                        if matches!(stopped, input::Wait::Disconnected) {
                            break;
                        }
                        error(id, -32800, "Request cancelled")
                    }
                }
            }
            _ => error(id, -32601, "Unknown method or tool"),
        };
        output.write_all(&encode_response(id, &response)?).await?;
        output.flush().await?;
    }
    if let Some(active) = worker {
        active.stop().await;
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stdio_inventory_is_advertised_only_from_1_78() {
        for (minor, expected) in [(76, 1), (77, 2), (78, 3)] {
            let tools = offered_tools(minor);
            assert_eq!(tools.len(), expected);
            assert!(tools.iter().any(|t| t["name"] == "desktop_request_access"));
            assert_eq!(
                tools.iter().any(|t| t["name"] == "desktop_snapshot"),
                minor >= 77
            );
            assert_eq!(
                tools.iter().any(|t| t["name"] == "desktop_apps"),
                minor >= 78
            );
        }
    }
    #[test]
    fn oversized_stdio_replies_remain_complete_json_lines() {
        for id in [json!(7), json!("x".repeat(MAX_STDIO_FRAME - 8))] {
            let payload = json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"Ж".repeat(MAX_STDIO_FRAME)}]}});
            let wire = encode_response(&id, &payload).unwrap();
            assert!(wire.len() <= MAX_STDIO_FRAME && wire.ends_with(b"\n"));
            let value: Value = serde_json::from_slice(&wire).unwrap();
            assert!(value.get("result").is_none());
            assert_eq!(value["error"]["code"], -32603);
            if id.is_number() {
                assert_eq!(value["id"], id)
            } else {
                assert!(value["id"].is_null())
            }
        }
    }
}
