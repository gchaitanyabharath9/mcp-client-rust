//! Integration tests: spawn the test-only mock server (tests/support/mock_server.rs)
//! as a real child process and talk to it over stdio.

use std::process::Command;
use std::time::{Duration, Instant};

use std::collections::BTreeMap;

use mcp_client_stdio::{
    Client, ClientOptions, Error, MAX_LIST_PAGES, PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS,
};
use serde_json::{json, Value};

const MOCK: &str = env!("CARGO_BIN_EXE_mock-mcp-server");
const CLI: &str = env!("CARGO_BIN_EXE_mcp-client-stdio");

fn opts(timeout_ms: u64) -> ClientOptions {
    ClientOptions {
        timeout: Duration::from_millis(timeout_ms),
        ..ClientOptions::default()
    }
}

fn connect(mode: &[&str]) -> Client {
    Client::spawn(MOCK, mode, opts(10_000)).expect("connect to mock server")
}

#[test]
fn initialize_handshake_returns_server_info() {
    let client = connect(&[]);
    let info = client.server_info();
    assert_eq!(info.protocol_version, PROTOCOL_VERSION);
    assert_eq!(info.server_info.name, "mock-mcp-server");
    assert_eq!(info.capabilities, json!({"tools": {}}));
    // The mock emits one non-JSON line before each response.
    assert_eq!(client.malformed_lines(), 1);
    assert!(client.shutdown().unwrap().success());
}

#[test]
fn list_tools_follows_pagination_and_answers_server_ping() {
    let mut client = connect(&[]);
    let tools = client.list_tools().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["echo", "add", "fail"]);
    assert_eq!(tools[0].description.as_deref(), Some("mock echo"));
    assert_eq!(tools[0].input_schema, json!({"type": "object"}));
}

#[test]
fn call_tool_success_text_and_structured() {
    let mut client = connect(&[]);
    let r = client
        .call_tool("echo", json!({"text": "hello\nworld"}))
        .unwrap();
    assert!(!r.is_error);
    assert_eq!(r.content[0].kind, "text");
    assert_eq!(r.content[0].text.as_deref(), Some("hello\nworld"));

    let r = client.call_tool("add", json!({"a": 2, "b": 40})).unwrap();
    assert_eq!(r.structured_content, Some(json!({"sum": 42})));
}

#[test]
fn tool_level_error_is_a_result_not_an_rpc_error() {
    let mut client = connect(&[]);
    let r = client.call_tool("tool_error", Value::Null).unwrap();
    assert!(r.is_error);
}

#[test]
fn json_rpc_error_is_surfaced_as_typed_error() {
    let mut client = connect(&[]);
    match client.call_tool("fail", json!({})) {
        Err(Error::Rpc(e)) => {
            assert_eq!(e.code, -32000);
            assert_eq!(e.message, "tool failed on purpose");
        }
        other => panic!("expected Rpc error, got {other:?}"),
    }
    // The connection stays usable after an error response.
    assert!(client.call_tool("echo", json!({"text": "ok"})).is_ok());
    match client.request("no/such/method", None) {
        Err(Error::Rpc(e)) => assert_eq!(e.code, -32601),
        other => panic!("expected Rpc error, got {other:?}"),
    }
}

#[test]
fn non_object_arguments_are_rejected_before_sending() {
    let mut client = connect(&[]);
    assert!(matches!(
        client.call_tool("echo", json!([1, 2])),
        Err(Error::InvalidArguments)
    ));
}

#[test]
fn server_exiting_immediately_fails_initialize() {
    let err = Client::spawn(MOCK, ["--exit-immediately"], opts(10_000))
        .err()
        .expect("initialize must fail");
    assert!(matches!(err, Error::ServerExited), "got {err:?}");
}

#[test]
fn server_exiting_mid_session_is_reported() {
    let mut client = connect(&["--exit-after-init"]);
    let err = client.list_tools().unwrap_err();
    assert!(matches!(err, Error::ServerExited), "got {err:?}");
    // Later calls fail fast instead of hanging.
    let start = Instant::now();
    assert!(client.list_tools().is_err());
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn timeout_fires_and_late_or_missing_reply_does_not_poison_client() {
    let mut client = Client::spawn(MOCK, ["--hang-on-list"], opts(300)).unwrap();
    let start = Instant::now();
    match client.list_tools() {
        Err(Error::Timeout { method, after }) => {
            assert_eq!(method, "tools/list");
            assert_eq!(after, Duration::from_millis(300));
        }
        other => panic!("expected timeout, got {other:?}"),
    }
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    // Next request on the same connection still matches its own id.
    let r = client
        .call_tool("echo", json!({"text": "still here"}))
        .unwrap();
    assert_eq!(r.content[0].text.as_deref(), Some("still here"));
    assert!(client.shutdown().unwrap().success());
}

#[test]
fn oversized_line_is_rejected() {
    let mut client = connect(&["--oversized-list"]);
    let err = client.list_tools().unwrap_err();
    assert!(
        matches!(err, Error::LineTooLong { limit } if limit == 1024 * 1024),
        "got {err:?}"
    );
    // Drop must kill the server even though it is blocked writing to the pipe.
}

#[test]
fn endless_pagination_is_capped() {
    let mut client = connect(&["--endless-cursor"]);
    match client.list_tools() {
        Err(Error::Protocol(msg)) => assert!(msg.contains(&MAX_LIST_PAGES.to_string())),
        other => panic!("expected protocol error, got {other:?}"),
    }
}

#[test]
fn unsupported_protocol_version_is_refused() {
    // 2024-11-05 is now negotiated (see `older_protocol_versions_are_accepted`),
    // so this uses a revision the client does not know.
    let err = Client::spawn(MOCK, ["--protocol=1999-01-01"], opts(10_000))
        .err()
        .expect("must refuse");
    assert!(
        matches!(err, Error::UnsupportedProtocolVersion(ref v) if v == "1999-01-01"),
        "got {err:?}"
    );
}

#[test]
fn spawn_failure_is_typed() {
    let err = Client::spawn("definitely-not-a-real-program-xyz", [""; 0], opts(1000))
        .err()
        .expect("must fail");
    assert!(matches!(err, Error::Spawn(_)), "got {err:?}");
}

#[test]
fn cli_list_prints_json_array() {
    let out = Command::new(CLI)
        .args(["list", "--", MOCK])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let names: Vec<_> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["echo", "add", "fail"]);
}

#[test]
fn cli_call_prints_result_and_maps_errors_to_exit_codes() {
    let out = Command::new(CLI)
        .args(["call", "add", r#"{"a":1,"b":2}"#, "--", MOCK])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["structuredContent"]["sum"], 3);

    let out = Command::new(CLI)
        .args(["call", "fail", "{}", "--", MOCK])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("tool failed on purpose"));

    let out = Command::new(CLI)
        .args(["call", "echo", "[1]", "--", MOCK])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));

    let out = Command::new(CLI).args(["list"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn older_protocol_versions_are_accepted() {
    for (mode, want) in [
        ("--old-protocol", "2024-11-05"),
        ("--protocol=2025-03-26", "2025-03-26"),
        ("--protocol=2025-06-18", "2025-06-18"),
    ] {
        let mut client = Client::spawn(MOCK, [mode], opts(10_000)).expect(mode);
        assert_eq!(client.protocol_version(), want);
        // The session works after negotiating down.
        let r = client.call_tool("echo", json!({"text": want})).unwrap();
        assert_eq!(r.content[0].text.as_deref(), Some(want));
        assert!(client.shutdown().unwrap().success());
    }
    assert_eq!(SUPPORTED_PROTOCOL_VERSIONS[0], PROTOCOL_VERSION);
}

#[test]
fn unsupported_version_error_names_accepted_versions() {
    let err = Client::spawn(MOCK, ["--protocol=2099-01-01"], opts(10_000))
        .err()
        .expect("must refuse");
    let msg = err.to_string();
    for v in SUPPORTED_PROTOCOL_VERSIONS {
        assert!(msg.contains(v), "{msg}");
    }
}

#[test]
fn list_resources_follows_pagination() {
    let mut client = connect(&[]);
    let resources = client.list_resources().unwrap();
    let uris: Vec<_> = resources.iter().map(|r| r.uri.as_str()).collect();
    assert_eq!(uris, ["file:///readme.txt", "file:///logo.png"]);
    assert_eq!(resources[0].title.as_deref(), Some("Read me"));
    assert_eq!(resources[0].mime_type.as_deref(), Some("text/plain"));
    assert_eq!(resources[1].size, Some(3));
}

#[test]
fn read_resource_text_blob_and_not_found() {
    let mut client = connect(&[]);
    let r = client.read_resource("file:///readme.txt").unwrap();
    assert_eq!(r.contents.len(), 1);
    assert_eq!(
        r.contents[0].text.as_deref(),
        Some("hello from a resource\n")
    );
    assert_eq!(r.contents[0].blob, None);

    let r = client.read_resource("file:///logo.png").unwrap();
    assert_eq!(r.contents[0].blob.as_deref(), Some("AAEC"));
    assert_eq!(r.contents[0].mime_type.as_deref(), Some("image/png"));

    match client.read_resource("file:///missing") {
        Err(Error::Rpc(e)) => assert_eq!(e.code, -32002),
        other => panic!("expected Rpc error, got {other:?}"),
    }
    // Still usable afterwards.
    assert!(client.read_resource("file:///readme.txt").is_ok());
}

#[test]
fn list_prompts_returns_arguments() {
    let mut client = connect(&[]);
    let prompts = client.list_prompts().unwrap();
    let names: Vec<_> = prompts.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["summarize", "greet"]);
    assert_eq!(prompts[0].arguments[0].name, "topic");
    assert_eq!(prompts[0].arguments[0].required, Some(true));
    assert!(prompts[1].arguments.is_empty());
}

#[test]
fn get_prompt_with_and_without_arguments() {
    let mut client = connect(&[]);
    let mut args = BTreeMap::new();
    args.insert("topic".to_string(), "MCP".to_string());
    let r = client.get_prompt("summarize", &args).unwrap();
    assert_eq!(r.description.as_deref(), Some("Summary prompt"));
    assert_eq!(r.messages[0].role, "user");
    assert_eq!(
        r.messages[0].content.text.as_deref(),
        Some("Summarize MCP.")
    );

    // An empty map sends no `arguments` field (the mock refuses one for `greet`).
    let r = client.get_prompt("greet", &BTreeMap::new()).unwrap();
    assert_eq!(r.messages[0].role, "assistant");

    match client.get_prompt("summarize", &BTreeMap::new()) {
        Err(Error::Rpc(e)) => assert_eq!(e.code, -32602),
        other => panic!("expected Rpc error, got {other:?}"),
    }
}

fn cli(args: &[&str]) -> std::process::Output {
    Command::new(CLI).args(args).output().unwrap()
}

fn cli_json(args: &[&str]) -> Value {
    let out = cli(args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn cli_info_reports_negotiated_version() {
    let v = cli_json(&["info", "--", MOCK, "--protocol=2025-03-26"]);
    assert_eq!(v["protocolVersion"], "2025-03-26");
    assert_eq!(v["serverInfo"]["name"], "mock-mcp-server");
}

#[test]
fn cli_resources_and_read() {
    let v = cli_json(&["resources", "--", MOCK]);
    assert_eq!(v[0]["uri"], "file:///readme.txt");
    assert_eq!(v[1]["uri"], "file:///logo.png");
    let v = cli_json(&["read", "file:///readme.txt", "--", MOCK]);
    assert_eq!(v["contents"][0]["text"], "hello from a resource\n");
    let out = cli(&["read", "file:///missing", "--", MOCK]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Resource not found"));
}

#[test]
fn cli_prompts_and_prompt() {
    let v = cli_json(&["prompts", "--", MOCK]);
    assert_eq!(v[0]["name"], "summarize");
    let v = cli_json(&["prompt", "summarize", r#"{"topic":"MCP"}"#, "--", MOCK]);
    assert_eq!(v["messages"][0]["content"]["text"], "Summarize MCP.");
    let v = cli_json(&["prompt", "greet", "--", MOCK]);
    assert_eq!(v["messages"][0]["role"], "assistant");
    // Non-string prompt arguments are a usage error, caught before spawning.
    let out = cli(&["prompt", "summarize", r#"{"topic":1}"#, "--", MOCK]);
    assert_eq!(out.status.code(), Some(2));
    let out = cli(&["prompt", "summarize", "[]", "--", MOCK]);
    assert_eq!(out.status.code(), Some(2));
}
