//! Integration tests: spawn the test-only mock server (tests/support/mock_server.rs)
//! as a real child process and talk to it over stdio.

use std::process::Command;
use std::time::{Duration, Instant};

use mcp_client_rust::{Client, ClientOptions, Error, MAX_LIST_PAGES, PROTOCOL_VERSION};
use serde_json::{json, Value};

const MOCK: &str = env!("CARGO_BIN_EXE_mock-mcp-server");
const CLI: &str = env!("CARGO_BIN_EXE_mcp-client-rust");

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
    let err = Client::spawn(MOCK, ["--old-protocol"], opts(10_000))
        .err()
        .expect("must refuse");
    assert!(
        matches!(err, Error::UnsupportedProtocolVersion(ref v) if v == "2024-11-05"),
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
