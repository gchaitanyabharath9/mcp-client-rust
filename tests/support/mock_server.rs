//! Test-only mock MCP stdio server used by the integration tests.
//!
//! Behaviour is selected with one optional flag:
//!   (none)               well-behaved server with three tools over two pages
//!   --exit-immediately   exit before reading anything
//!   --exit-after-init    answer `initialize`, then exit on the next request
//!   --hang-on-list       never answer `tools/list` (other methods still work)
//!   --oversized-list     answer `tools/list` with a 2 MiB line
//!   --endless-cursor     `tools/list` always returns another `nextCursor`
//!   --old-protocol       answer `initialize` with protocolVersion 2024-11-05
//!   --protocol=<V>       answer `initialize` with protocolVersion <V>
//!
//! Every mode except the exit modes also serves two resources over two pages
//! (`resources/list`, `resources/read`) and two prompts (`prompts/list`,
//! `prompts/get` with a required `topic` argument).
//!
//! The well-behaved mode also sends noise the client must tolerate: a
//! notification and a non-JSON line before responses, a response with an
//! unknown id, and a `ping` request whose reply it checks.
#![forbid(unsafe_code)]

use std::io::{self, BufRead, Write};

use serde_json::{json, Value};

fn send(out: &mut impl Write, v: &Value) {
    let mut line = serde_json::to_vec(v).expect("serialize");
    line.push(b'\n');
    // The client may have gone away; exit quietly in that case.
    if out.write_all(&line).and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}

fn result(id: &Value, r: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": r})
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn tool(name: &str) -> Value {
    json!({"name": name, "description": format!("mock {name}"),
           "inputSchema": {"type": "object"}})
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode == "--exit-immediately" {
        return;
    }
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut initialized = false;
    let mut handled_init = false;
    let mut line = String::new();
    loop {
        line.clear();
        match input.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let method = msg["method"].as_str().unwrap_or_default().to_string();
        let id = msg.get("id").cloned();
        if method == "notifications/initialized" {
            initialized = true;
            continue;
        }
        let Some(id) = id else { continue };
        if method.is_empty() {
            continue; // a response from the client; ignore
        }
        if handled_init && mode == "--exit-after-init" {
            return;
        }

        // Noise before every response.
        send(
            &mut out,
            &json!({"jsonrpc": "2.0", "method": "notifications/message",
                               "params": {"level": "info", "data": "noise"}}),
        );
        if out.write_all(b"this line is not JSON\n").is_err() {
            return;
        }
        send(&mut out, &result(&json!(999_999), json!({"stale": true})));

        let reply = match method.as_str() {
            "initialize" => {
                handled_init = true;
                if msg["params"]["protocolVersion"] != "2025-06-18" {
                    error(&id, -32602, "mock expects protocolVersion 2025-06-18")
                } else if msg["params"]["clientInfo"]["name"].as_str().is_none() {
                    error(&id, -32602, "missing clientInfo.name")
                } else {
                    let version = if mode == "--old-protocol" {
                        "2024-11-05"
                    } else {
                        mode.strip_prefix("--protocol=").unwrap_or("2025-06-18")
                    };
                    result(
                        &id,
                        json!({
                            "protocolVersion": version,
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "mock-mcp-server", "version": "0.0.1"}
                        }),
                    )
                }
            }
            _ if !initialized => error(&id, -32002, "notifications/initialized not received"),
            "tools/list" => match mode.as_str() {
                "--hang-on-list" => continue,
                "--oversized-list" => {
                    let big = "x".repeat(2 * 1024 * 1024);
                    result(&id, json!({"tools": [], "pad": big}))
                }
                "--endless-cursor" => result(&id, json!({"tools": [], "nextCursor": "again"})),
                _ => {
                    // Ask the client for a ping and check its reply first.
                    send(
                        &mut out,
                        &json!({"jsonrpc": "2.0", "id": "srv-ping", "method": "ping"}),
                    );
                    let mut reply_line = String::new();
                    if input.read_line(&mut reply_line).unwrap_or(0) == 0 {
                        return;
                    }
                    let reply: Value = serde_json::from_str(&reply_line).unwrap_or(Value::Null);
                    if reply["id"] != "srv-ping" || reply["result"] != json!({}) {
                        error(&id, -32603, "client did not answer ping")
                    } else if msg["params"]["cursor"] == "page2" {
                        result(&id, json!({"tools": [tool("add"), tool("fail")]}))
                    } else {
                        result(&id, json!({"tools": [tool("echo")], "nextCursor": "page2"}))
                    }
                }
            },
            "tools/call" => {
                let args = &msg["params"]["arguments"];
                match msg["params"]["name"].as_str() {
                    Some("echo") => result(
                        &id,
                        json!({
                            "content": [{"type": "text", "text": args["text"].as_str().unwrap_or("")}]
                        }),
                    ),
                    Some("add") => {
                        let sum = args["a"].as_i64().unwrap_or(0) + args["b"].as_i64().unwrap_or(0);
                        result(
                            &id,
                            json!({
                                "content": [{"type": "text", "text": sum.to_string()}],
                                "structuredContent": {"sum": sum}
                            }),
                        )
                    }
                    Some("fail") => error(&id, -32000, "tool failed on purpose"),
                    Some("tool_error") => result(
                        &id,
                        json!({
                            "content": [{"type": "text", "text": "bad input"}], "isError": true
                        }),
                    ),
                    _ => error(&id, -32602, "Unknown tool"),
                }
            }
            "resources/list" => {
                if msg["params"]["cursor"] == "r2" {
                    result(
                        &id,
                        json!({"resources": [{
                            "uri": "file:///logo.png", "name": "logo",
                            "mimeType": "image/png", "size": 3
                        }]}),
                    )
                } else {
                    result(
                        &id,
                        json!({"resources": [{
                            "uri": "file:///readme.txt", "name": "readme",
                            "title": "Read me", "mimeType": "text/plain"
                        }], "nextCursor": "r2"}),
                    )
                }
            }
            "resources/read" => match msg["params"]["uri"].as_str() {
                Some("file:///readme.txt") => result(
                    &id,
                    json!({"contents": [{
                        "uri": "file:///readme.txt", "mimeType": "text/plain",
                        "text": "hello from a resource\n"
                    }]}),
                ),
                Some("file:///logo.png") => result(
                    &id,
                    json!({"contents": [{
                        "uri": "file:///logo.png", "mimeType": "image/png", "blob": "AAEC"
                    }]}),
                ),
                _ => error(&id, -32002, "Resource not found"),
            },
            "prompts/list" => result(
                &id,
                json!({"prompts": [
                    {"name": "summarize", "description": "Summarize a topic",
                     "arguments": [{"name": "topic", "required": true}]},
                    {"name": "greet"}
                ]}),
            ),
            "prompts/get" => {
                let params = &msg["params"];
                match params["name"].as_str() {
                    Some("summarize") => match params["arguments"]["topic"].as_str() {
                        Some(topic) => result(
                            &id,
                            json!({"description": "Summary prompt", "messages": [{
                                "role": "user",
                                "content": {"type": "text", "text": format!("Summarize {topic}.")}
                            }]}),
                        ),
                        None => error(&id, -32602, "missing required argument: topic"),
                    },
                    Some("greet") if params.get("arguments").is_none() => result(
                        &id,
                        json!({"messages": [{
                            "role": "assistant", "content": {"type": "text", "text": "Hello."}
                        }]}),
                    ),
                    Some("greet") => error(&id, -32602, "greet takes no arguments"),
                    _ => error(&id, -32602, "Unknown prompt"),
                }
            }
            _ => error(&id, -32601, "Method not found"),
        };
        send(&mut out, &reply);
    }
}
