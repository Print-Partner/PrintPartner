//! Private Codex transport. All workshop reads and proposals still go through /mcp.
use printpartner_next::assistant;
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};
use std::time::Duration;

const OFFLINE: &str =
    "Open Print Partner on this Linux desktop and choose Settings → Codex → Connect Codex.";
const CHANGED: &str =
    "The workshop connection changed. Start a fresh Codex session before sending more data.";
const FAILED: &str =
    "The workshop did not confirm the result. Check Review proposals before retrying.";
const LIMIT: u64 = 8 * 1024 * 1024;

#[cfg(target_os = "linux")]
async fn grant() -> Option<String> {
    use printpartner_next::codex;
    use tokio::io::AsyncReadExt;
    let socket = std::os::unix::net::UnixStream::connect_addr(&codex::address().ok()?).ok()?;
    socket.set_nonblocking(true).ok()?;
    let socket = tokio::net::UnixStream::from_std(socket).ok()?;
    if !codex::same_user(&socket) {
        return None;
    }
    let mut data = String::new();
    socket.take(72).read_to_string(&mut data).await.ok()?;
    Some(data)
}
#[cfg(not(target_os = "linux"))]
async fn grant() -> Option<String> {
    None
}

struct Bridge {
    http: reqwest::Client,
    session: Option<String>,
}
impl Bridge {
    async fn call(&mut self, message: &Value) -> Result<Value, &'static str> {
        let data = tokio::time::timeout(Duration::from_secs(2), grant())
            .await
            .ok()
            .flatten()
            .ok_or(OFFLINE)?;
        if self.session.as_ref().is_some_and(|old| old != &data) {
            return Err(CHANGED);
        }
        let (port, key) = data.split_once(' ').ok_or(OFFLINE)?;
        let port = port.parse::<u16>().ok().filter(|v| *v > 0).ok_or(OFFLINE)?;
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(OFFLINE);
        }
        self.session.get_or_insert_with(|| data.clone());
        let response = self
            .http
            .post(format!("http://127.0.0.1:{port}/mcp"))
            .bearer_auth(key)
            .json(message)
            .send()
            .await
            .map_err(|_| FAILED)?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(OFFLINE);
        }
        let mut response = response.error_for_status().map_err(|_| FAILED)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| FAILED)? {
            if bytes.len() + chunk.len() > LIMIT as usize {
                return Err("The result is too large. Use Print Partner to inspect it locally.");
            }
            bytes.extend_from_slice(&chunk);
        }
        let mut r: Value = serde_json::from_slice(&bytes).map_err(|_| FAILED)?;
        if r["jsonrpc"] != "2.0" || r["id"] != message["id"] || !r["result"]["content"].is_array() {
            return Err(FAILED);
        }
        Ok(r["result"].take())
    }

    async fn reply(&mut self, message: Value) -> Option<Value> {
        let id = message.get("id")?;
        let result = match message["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion":"2025-06-18", "capabilities":{"tools":{"listChanged":false}},
                "serverInfo":{"name":"print-partner","version":env!("CARGO_PKG_VERSION")}
            }),
            Some("ping") => json!({}),
            // Descriptions are public. Every call needs a live grant from this login.
            Some("tools/list") => assistant::tools(assistant::Scope::Planner),
            Some("tools/call") => self.call(&message).await.unwrap_or_else(
                |reason| json!({"content":[{"type":"text","text":reason}],"isError":true}),
            ),
            _ => {
                return Some(
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unknown method"}}),
                );
            }
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut bridge = Bridge {
        http: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(12))
            .build()?,
        session: None,
    };
    let mut stdin = io::stdin().lock();
    let mut out = io::stdout().lock();
    loop {
        let mut data = Vec::new();
        if stdin
            .by_ref()
            .take(LIMIT + 1)
            .read_until(b'\n', &mut data)?
            == 0
        {
            break;
        }
        if data.len() as u64 > LIMIT {
            return Err("MCP request exceeds 8 MiB.".into());
        }
        let response = match serde_json::from_slice(&data) {
            Ok(msg) => bridge.reply(msg).await,
            Err(_) => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Invalid JSON"}}),
            ),
        };
        if let Some(r) = response {
            serde_json::to_writer(&mut out, &r)?;
            writeln!(out)?;
            out.flush()?;
        }
    }
    Ok(())
}
