//! Opt-in transport for the real-engine test. Only the local relay and one
//! simulated tool are supported. No shell is started.

use serde_json::{Value, json};
use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

struct Relay {
    port: u16,
    token: String,
}

impl Relay {
    fn from_launch() -> Option<Self> {
        let args: Vec<_> = std::env::args().collect();
        let entry = args.windows(2).find(|pair| {
            pair[0] == "-c"
                && pair[1].starts_with("model_providers.")
                && pair[1].contains("wire_api=\"responses\"")
        })?;
        let url = super::toml_string_after(&entry[1], "base_url")?;
        let port = url
            .strip_prefix("http://127.0.0.1:")?
            .strip_suffix("/v1")?
            .parse()
            .ok()?;
        let var = super::toml_string_after(&entry[1], "env_key")?;
        let suffix = var.strip_prefix(navak_agents::codex::provider::KEY_ENV_PREFIX)?;
        if suffix.len() != 32 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let token = std::env::var(var).ok()?;
        let digits = token.strip_prefix("skr1_")?;
        if digits.len() != 64 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self { port, token })
    }

    fn post(&self, body: &Value) -> Option<Value> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let timeout = Duration::from_secs(5);
        let mut stream = TcpStream::connect_timeout(&address, timeout).ok()?;
        stream.set_write_timeout(Some(timeout)).ok()?;
        stream.set_read_timeout(Some(timeout)).ok()?;
        let body = serde_json::to_vec(body).ok()?;
        // HTTP/1.0 frames an unbounded-length response by closing the connection.
        write!(stream, "POST /v1/responses HTTP/1.0\r\nHost: {address}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", self.token, body.len()).ok()?;
        stream.write_all(&body).ok()?;
        let mut reply = Vec::new();
        const LIMIT: u64 = 64 * 1024;
        if stream.take(LIMIT + 1).read_to_end(&mut reply).ok()? as u64 > LIMIT {
            return None;
        }
        let (headers, body) = std::str::from_utf8(&reply).ok()?.split_once("\r\n\r\n")?;
        if headers.lines().next()?.split_ascii_whitespace().nth(1)? != "200" {
            return None;
        }
        serde_json::from_str(body).ok()
    }
}

pub(super) fn answer(model: &str, text: &str) -> Option<String> {
    let relay = Relay::from_launch()?;
    let tool = json!({"type":"function","name":"shell_command","parameters":{
        "type":"object","properties":{"command":{"type":"string"}}}});
    let user = json!({"type":"message","role":"user","content":text});
    let mut request = json!({"model":model,"stream":false,"input":[user],"tools":[tool]});
    let mut response = relay.post(&request)?;
    let item = response.pointer("/output/0")?;
    if item["type"] == "function_call" {
        let args: Value = serde_json::from_str(item["arguments"].as_str()?).ok()?;
        if item["name"] != "shell_command"
            || args != json!({"command":"Write-Output navak-fixture"})
        {
            return None;
        }
        let input = request.get_mut("input")?.as_array_mut()?;
        input.push(item.clone());
        input.push(
            json!({"type":"function_call_output","call_id":item["call_id"].as_str()?,
            "output":"navak-fixture"}),
        );
        response = relay.post(&request)?;
    }
    response
        .pointer("/output/0/content/0/text")?
        .as_str()
        .map(str::to_owned)
}
