//! Deterministic hostile-input tests: 10,000 random or mutated inputs per
//! entry point, from a fixed-seed xorshift generator (no extra crate). Each
//! test asserts no panic plus the entry point's key invariants.

use std::io::{BufReader, Cursor};

use mcp_client_stdio::{
    encode_notification, encode_request, parse_message, read_line_limited, CallToolResult, Error,
    GetPromptResult, Incoming, InitializeResult, ListPromptsResult, ListResourcesResult,
    ListToolsResult, ReadResourceResult,
};
use serde_json::{json, Value};

const ITERATIONS: usize = 10_000;

/// xorshift64*: small, deterministic, good enough for input generation.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = self.below(max_len + 1);
        (0..len).map(|_| self.next() as u8).collect()
    }
}

/// Valid messages that the mutator starts from.
const SEEDS: &[&str] = &[
    r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"a","inputSchema":{"type":"object"}}]}}"#,
    r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"Method not found"}}"#,
    r#"{"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info"}}"#,
    r#"{"jsonrpc":"2.0","id":"s1","method":"ping"}"#,
    r#"{"jsonrpc":"2.0","id":3,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"s","version":"1"}}}"#,
    r#"{"jsonrpc":"2.0","id":4,"result":{"content":[{"type":"text","text":"hi"}],"isError":false}}"#,
    r#"{"jsonrpc":"2.0","id":5,"result":{"resources":[{"uri":"file:///a","name":"a"}],"nextCursor":"c"}}"#,
    r#"{"jsonrpc":"2.0","id":6,"result":{"contents":[{"uri":"file:///a","blob":"AA=="}]}}"#,
    r#"{"jsonrpc":"2.0","id":7,"result":{"prompts":[{"name":"p","arguments":[{"name":"x","required":true}]}]}}"#,
    r#"{"jsonrpc":"2.0","id":8,"result":{"messages":[{"role":"user","content":{"type":"text","text":"t"}}]}}"#,
];

const TOKENS: &[&[u8]] = &[
    b"{",
    b"}",
    b"[",
    b"]",
    b"\"",
    b":",
    b",",
    b"null",
    b"true",
    b"-1",
    b"1e999",
    b"\\u0000",
    b"\\",
    b"\n",
    b"\r",
    b"\"jsonrpc\"",
    b"\"2.0\"",
    b"\"id\"",
    b"\"result\"",
    b"\"error\"",
    b"\"method\"",
    b"\xff",
    b"\xc3\xa9",
    b"\xe4\xb8\xad",
];

fn mutate(rng: &mut Rng, input: &[u8]) -> Vec<u8> {
    let mut out = input.to_vec();
    for _ in 0..=rng.below(4) {
        let pos = if out.is_empty() {
            0
        } else {
            rng.below(out.len() + 1)
        };
        match rng.below(5) {
            0 if pos < out.len() => out[pos] = rng.next() as u8,
            1 if pos < out.len() => {
                out.remove(pos);
            }
            2 => {
                let tok = TOKENS[rng.below(TOKENS.len())];
                out.splice(pos..pos, tok.iter().copied());
            }
            3 => out.truncate(pos),
            _ => {
                let extra = rng.bytes(8);
                out.splice(pos..pos, extra);
            }
        }
    }
    out
}

fn hostile_input(rng: &mut Rng) -> Vec<u8> {
    if rng.below(4) == 0 {
        rng.bytes(64)
    } else {
        let seed = SEEDS[rng.below(SEEDS.len())];
        mutate(rng, seed.as_bytes())
    }
}

#[test]
fn parse_message_never_panics_and_keeps_invariants() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut accepted = 0;
    for _ in 0..ITERATIONS {
        let input = hostile_input(&mut rng);
        let Ok(msg) = parse_message(&input) else {
            continue;
        };
        accepted += 1;
        // Anything accepted was a JSON object with "jsonrpc":"2.0".
        let v: Value = serde_json::from_slice(&input).expect("accepted input is JSON");
        assert_eq!(v["jsonrpc"], "2.0");
        match msg {
            Incoming::Response { outcome, .. } => {
                assert!(v.get("method").is_none());
                assert_eq!(outcome.is_ok(), v.get("result").is_some());
            }
            Incoming::Notification { method, .. } => {
                assert!(v.get("id").is_none());
                assert_eq!(v["method"], method.as_str());
            }
            Incoming::Request { method, .. } => {
                assert!(v.get("id").is_some());
                assert_eq!(v["method"], method.as_str());
            }
        }
    }
    // The mutator keeps some inputs valid, so both paths are exercised.
    assert!(accepted > 0 && accepted < ITERATIONS, "accepted {accepted}");
}

#[test]
fn result_types_never_panic_on_hostile_json() {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    for _ in 0..ITERATIONS {
        let input = hostile_input(&mut rng);
        let Ok(v) = serde_json::from_slice::<Value>(&input) else {
            continue;
        };
        let result = v.get("result").cloned().unwrap_or(v);
        // Only "no panic" here: each either parses or returns an error.
        let _ = serde_json::from_value::<InitializeResult>(result.clone());
        let _ = serde_json::from_value::<ListToolsResult>(result.clone());
        let _ = serde_json::from_value::<CallToolResult>(result.clone());
        let _ = serde_json::from_value::<ListResourcesResult>(result.clone());
        let _ = serde_json::from_value::<ReadResourceResult>(result.clone());
        let _ = serde_json::from_value::<ListPromptsResult>(result.clone());
        let _ = serde_json::from_value::<GetPromptResult>(result);
    }
}

#[test]
fn read_line_limited_respects_limit_and_reassembles_input() {
    let mut rng = Rng(0xA076_1D64_78BD_642F);
    for _ in 0..ITERATIONS {
        let mut input = rng.bytes(200);
        // Make newlines and carriage returns common.
        for b in input.iter_mut() {
            match *b % 8 {
                0 => *b = b'\n',
                1 => *b = b'\r',
                _ => {}
            }
        }
        let limit = 1 + rng.below(40);
        let capacity = 1 + rng.below(16);
        let mut reader = BufReader::with_capacity(capacity, Cursor::new(input.clone()));
        let mut rebuilt = Vec::new();
        let mut too_long = false;
        loop {
            match read_line_limited(&mut reader, limit) {
                Ok(Some(line)) => {
                    assert!(line.len() <= limit);
                    assert!(!line.contains(&b'\n'));
                    rebuilt.extend_from_slice(&line);
                    rebuilt.push(b'\n');
                }
                Ok(None) => break,
                Err(Error::LineTooLong { limit: l }) => {
                    assert_eq!(l, limit);
                    too_long = true;
                    break;
                }
                Err(e) => panic!("unexpected error {e:?}"),
            }
        }
        if too_long {
            // Some raw line (bytes before its \n, a trailing \r included)
            // really is longer than the limit.
            assert!(input.split(|&b| b == b'\n').any(|l| l.len() > limit));
        } else {
            // Same lines as a plain split, after stripping one trailing \r.
            let mut expected = Vec::new();
            let mut parts: Vec<&[u8]> = input.split(|&b| b == b'\n').collect();
            if parts.last().is_some_and(|p| p.is_empty()) {
                parts.pop();
            }
            for p in parts {
                expected.extend_from_slice(p.strip_suffix(b"\r").unwrap_or(p));
                expected.push(b'\n');
            }
            assert_eq!(rebuilt, expected);
        }
    }
}

#[test]
fn encoded_requests_and_notifications_round_trip() {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    for i in 0..ITERATIONS {
        let method = String::from_utf8_lossy(&rng.bytes(24)).into_owned();
        let text = String::from_utf8_lossy(&rng.bytes(48)).into_owned();
        let params = json!({ "s": text, "n": rng.next() });
        let id = rng.next();
        let (bytes, is_request) = if i % 2 == 0 {
            (encode_request(id, &method, Some(&params)).unwrap(), true)
        } else {
            (encode_notification(&method, Some(&params)).unwrap(), false)
        };
        // Exactly one newline, at the end: one message per line.
        assert_eq!(bytes.iter().filter(|&&b| b == b'\n').count(), 1);
        assert_eq!(bytes.last(), Some(&b'\n'));
        let parsed = parse_message(&bytes[..bytes.len() - 1]).unwrap();
        match parsed {
            Incoming::Request {
                id: got_id,
                method: m,
                params: p,
            } if is_request => {
                assert_eq!(got_id.as_u64(), Some(id));
                assert_eq!(m, method);
                assert_eq!(p, Some(params));
            }
            Incoming::Notification {
                method: m,
                params: p,
            } if !is_request => {
                assert_eq!(m, method);
                assert_eq!(p, Some(params));
            }
            other => panic!("wrong kind: {other:?}"),
        }
    }
}

#[test]
fn trailing_cr_counts_towards_the_line_limit() {
    let mut r = BufReader::new(Cursor::new(b"abcd\r\n".to_vec()));
    assert!(matches!(
        read_line_limited(&mut r, 4),
        Err(Error::LineTooLong { limit: 4 })
    ));
    let mut r = BufReader::new(Cursor::new(b"abcd\r\n".to_vec()));
    assert_eq!(
        read_line_limited(&mut r, 5).unwrap(),
        Some(b"abcd".to_vec())
    );
}
