//! A small, blocking Model Context Protocol (MCP) client for the stdio transport.
//!
//! The client spawns a server process, speaks newline-delimited JSON-RPC 2.0 over
//! the child's stdin/stdout, performs the `initialize` handshake (offering
//! MCP 2025-06-18, accepting 2025-03-26 and 2024-11-05 answers) and exposes
//! tools (`tools/list`, `tools/call`), resources (`resources/list`,
//! `resources/read`) and prompts (`prompts/list`, `prompts/get`). Responses are
//! matched by request id; server notifications are ignored; every request has a
//! timeout. A background reader thread feeds lines into a channel, so no async
//! runtime is needed.
//!
//! ```no_run
//! use mcp_client_stdio::{Client, ClientOptions};
//! use serde_json::json;
//!
//! # fn main() -> mcp_client_stdio::Result<()> {
//! let mut client = Client::spawn("my-mcp-server", ["--stdio"], ClientOptions::default())?;
//! println!("{} speaks {}", client.server_info().server_info.name, client.protocol_version());
//! for tool in client.list_tools()? {
//!     println!("{}", tool.name);
//! }
//! let result = client.call_tool("echo", json!({ "text": "hi" }))?;
//! println!("{:?}", result.content);
//! client.shutdown()?;
//! # Ok(())
//! # }
//! ```
//!
//! The framing and parsing functions ([`encode_request`], [`parse_message`],
//! [`read_line_limited`]) are public and work without a server.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// The MCP protocol revision this client offers in `initialize` (the newest it speaks).
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Every protocol revision this client accepts in the server's `initialize`
/// answer, newest first. A server may answer with an older revision than the
/// one offered; the client accepts it if it is in this list.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Default cap on the size of one incoming line (1 MiB), excluding the newline.
pub const DEFAULT_MAX_LINE_BYTES: usize = 1024 * 1024;

/// Upper bound on `tools/list` pages followed, to stop a server that never ends pagination.
pub const MAX_LIST_PAGES: usize = 100;

/// Errors returned by this crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The server process could not be started.
    #[error("failed to spawn server process: {0}")]
    Spawn(#[source] io::Error),
    /// An I/O error while talking to the server.
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    /// A message could not be encoded or decoded as JSON.
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// The server answered with a JSON-RPC `error` object.
    #[error("JSON-RPC error {}: {}", .0.code, .0.message)]
    Rpc(RpcError),
    /// No matching response arrived within the configured timeout.
    #[error("timed out after {after:?} waiting for a response to `{method}`")]
    Timeout {
        /// The request method that timed out.
        method: String,
        /// The configured timeout.
        after: Duration,
    },
    /// The server closed its stdout (usually because it exited).
    #[error("server closed its stdout before responding")]
    ServerExited,
    /// An incoming line exceeded the configured size cap.
    #[error("incoming line exceeds the {limit}-byte limit")]
    LineTooLong {
        /// The configured cap in bytes.
        limit: usize,
    },
    /// A message was valid JSON but not a valid JSON-RPC 2.0 / MCP message.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The server negotiated a protocol version this client does not speak.
    #[error(
        "server replied with unsupported protocol version {0:?} (client accepts {SUPPORTED_PROTOCOL_VERSIONS:?})"
    )]
    UnsupportedProtocolVersion(String),
    /// Tool arguments were not a JSON object.
    #[error("tool arguments must be a JSON object")]
    InvalidArguments,
}

/// Convenience alias.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    /// Error code (for example `-32601` for "method not found").
    pub code: i64,
    /// Short description from the server.
    pub message: String,
    /// Optional extra data from the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Name and version of a client or server (`clientInfo` / `serverInfo`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Implementation {
    /// Programmatic name.
    pub name: String,
    /// Version string.
    pub version: String,
    /// Human-readable title (MCP 2025-06-18).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Result of `initialize`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    /// The protocol revision the server chose.
    pub protocol_version: String,
    /// Server capabilities, kept as raw JSON.
    #[serde(default)]
    pub capabilities: Value,
    /// The server's name and version.
    pub server_info: Implementation,
    /// Optional usage hints from the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// One tool as described by `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    /// Programmatic name, passed back to [`Client::call_tool`].
    pub name: String,
    /// Human-readable title (MCP 2025-06-18).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Free-text description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema of the arguments (required by MCP).
    pub input_schema: Value,
    /// JSON Schema of `structuredContent`, if the tool declares one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    /// Optional behaviour hints, kept as raw JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
}

/// One page of `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListToolsResult {
    /// Tools on this page.
    pub tools: Vec<Tool>,
    /// Cursor for the next page, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// One content block of a tool result. `kind` is the MCP `type` field
/// (`text`, `image`, `audio`, `resource_link`, `resource`, ...); every other
/// field is kept in `extra` so unknown block types survive a round trip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Content {
    /// The MCP `type` field.
    #[serde(rename = "type")]
    pub kind: String,
    /// The text of a `text` block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Every other field, unchanged.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Result of `tools/call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolResult {
    /// Unstructured result blocks.
    #[serde(default)]
    pub content: Vec<Content>,
    /// Structured result (MCP 2025-06-18), kept as raw JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    /// `true` when the tool itself reports failure (distinct from a JSON-RPC error).
    #[serde(default)]
    pub is_error: bool,
}

/// One resource as described by `resources/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resource {
    /// The resource URI, passed back to [`Client::read_resource`].
    pub uri: String,
    /// Programmatic name.
    pub name: String,
    /// Human-readable title (MCP 2025-06-18).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Free-text description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// MIME type, if the server knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Size in bytes, if the server knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Optional annotations (audience, priority, ...), kept as raw JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
}

/// One page of `resources/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListResourcesResult {
    /// Resources on this page.
    pub resources: Vec<Resource>,
    /// Cursor for the next page, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// The contents of one resource returned by `resources/read`: exactly one of
/// `text` or `blob` (base64) is normally set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceContents {
    /// URI of this content (may differ from the requested URI for sub-resources).
    pub uri: String,
    /// MIME type, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Text contents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Binary contents, base64-encoded as sent by the server (not decoded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
}

/// Result of `resources/read`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadResourceResult {
    /// One or more content items.
    pub contents: Vec<ResourceContents>,
}

/// One argument a prompt template accepts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptArgument {
    /// Argument name.
    pub name: String,
    /// Human-readable title (MCP 2025-06-18).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Free-text description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether the server requires this argument.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
}

/// One prompt as described by `prompts/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    /// Programmatic name, passed back to [`Client::get_prompt`].
    pub name: String,
    /// Human-readable title (MCP 2025-06-18).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Free-text description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Arguments the prompt accepts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<PromptArgument>,
}

/// One page of `prompts/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListPromptsResult {
    /// Prompts on this page.
    pub prompts: Vec<Prompt>,
    /// Cursor for the next page, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// One message of a prompt returned by `prompts/get`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptMessage {
    /// `user` or `assistant`.
    pub role: String,
    /// The message content (same block shape as tool results).
    pub content: Content,
}

/// Result of `prompts/get`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GetPromptResult {
    /// Optional description of the rendered prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The rendered messages.
    pub messages: Vec<PromptMessage>,
}

/// A paginated list result: items plus an optional next cursor.
trait Page: serde::de::DeserializeOwned {
    type Item;
    fn into_parts(self) -> (Vec<Self::Item>, Option<String>);
}

impl Page for ListToolsResult {
    type Item = Tool;
    fn into_parts(self) -> (Vec<Tool>, Option<String>) {
        (self.tools, self.next_cursor)
    }
}

impl Page for ListResourcesResult {
    type Item = Resource;
    fn into_parts(self) -> (Vec<Resource>, Option<String>) {
        (self.resources, self.next_cursor)
    }
}

impl Page for ListPromptsResult {
    type Item = Prompt;
    fn into_parts(self) -> (Vec<Prompt>, Option<String>) {
        (self.prompts, self.next_cursor)
    }
}

/// A parsed incoming JSON-RPC message.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// A response to one of our requests.
    Response {
        /// The request id this answers.
        id: Value,
        /// `result` on success, `error` on failure.
        outcome: std::result::Result<Value, RpcError>,
    },
    /// A notification from the server (no id).
    Notification {
        /// Notification method.
        method: String,
        /// Notification parameters, if any.
        params: Option<Value>,
    },
    /// A request from the server to the client.
    Request {
        /// Request id, echoed in the client's reply.
        id: Value,
        /// Request method.
        method: String,
        /// Request parameters, if any.
        params: Option<Value>,
    },
}

/// Encode a JSON-RPC request as one newline-terminated line.
///
/// ```
/// use mcp_client_stdio::encode_request;
/// use serde_json::json;
///
/// let line = encode_request(1, "tools/call", Some(&json!({"name": "a\nb"}))).unwrap();
/// assert_eq!(
///     line,
///     b"{\"id\":1,\"jsonrpc\":\"2.0\",\"method\":\"tools/call\",\"params\":{\"name\":\"a\\nb\"}}\n"
/// );
/// ```
pub fn encode_request(id: u64, method: &str, params: Option<&Value>) -> Result<Vec<u8>> {
    let mut msg = json!({"jsonrpc": "2.0", "id": id, "method": method});
    if let Some(p) = params {
        msg["params"] = p.clone();
    }
    frame(&msg)
}

/// Encode a JSON-RPC notification as one newline-terminated line.
///
/// ```
/// let line = mcp_client_stdio::encode_notification("notifications/initialized", None).unwrap();
/// assert_eq!(line, b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n");
/// ```
pub fn encode_notification(method: &str, params: Option<&Value>) -> Result<Vec<u8>> {
    let mut msg = json!({"jsonrpc": "2.0", "method": method});
    if let Some(p) = params {
        msg["params"] = p.clone();
    }
    frame(&msg)
}

fn frame(msg: &Value) -> Result<Vec<u8>> {
    // serde_json escapes control characters inside strings, so the compact
    // encoding never contains a raw newline.
    let mut out = serde_json::to_vec(msg)?;
    out.push(b'\n');
    Ok(out)
}

/// Read one `\n`-terminated line (a trailing `\r` is stripped) of at most
/// `limit` bytes. The limit applies to the raw bytes before the `\n`, so a
/// trailing `\r` counts towards it. Returns `Ok(None)` at end of stream. A final line without a
/// newline is returned as-is. A line longer than `limit` is an error and the
/// stream should be considered unusable afterwards.
///
/// ```
/// use std::io::Cursor;
/// use mcp_client_stdio::{read_line_limited, Error};
///
/// let mut input = Cursor::new(b"{}\r\nlong line\n".to_vec());
/// assert_eq!(read_line_limited(&mut input, 4).unwrap(), Some(b"{}".to_vec()));
/// assert!(matches!(read_line_limited(&mut input, 4), Err(Error::LineTooLong { limit: 4 })));
/// ```
pub fn read_line_limited<R: BufRead>(reader: &mut R, limit: usize) -> Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let buf = match reader.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        if buf.is_empty() {
            return Ok(if line.is_empty() {
                None
            } else {
                Some(strip_cr(line))
            });
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            if line.len() + pos > limit {
                return Err(Error::LineTooLong { limit });
            }
            line.extend_from_slice(&buf[..pos]);
            reader.consume(pos + 1);
            return Ok(Some(strip_cr(line)));
        }
        let n = buf.len();
        if line.len() + n > limit {
            return Err(Error::LineTooLong { limit });
        }
        line.extend_from_slice(buf);
        reader.consume(n);
    }
}

fn strip_cr(mut line: Vec<u8>) -> Vec<u8> {
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    line
}

/// Parse one line into a JSON-RPC message. Batches (JSON arrays) are rejected,
/// as MCP 2025-06-18 removed batching.
///
/// ```
/// use mcp_client_stdio::{parse_message, Incoming};
/// use serde_json::json;
///
/// let msg = parse_message(br#"{"jsonrpc":"2.0","id":7,"result":{"tools":[]}}"#).unwrap();
/// assert_eq!(msg, Incoming::Response { id: json!(7), outcome: Ok(json!({"tools": []})) });
///
/// let err = parse_message(br#"{"jsonrpc":"2.0","id":7}"#).unwrap_err();
/// assert!(err.to_string().contains("neither"));
/// ```
pub fn parse_message(line: &[u8]) -> Result<Incoming> {
    let value: Value = serde_json::from_slice(line)?;
    let Value::Object(mut obj) = value else {
        return Err(Error::Protocol("message is not a JSON object".into()));
    };
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(Error::Protocol(
            "missing or wrong \"jsonrpc\" version".into(),
        ));
    }
    let params = obj.remove("params");
    match (obj.remove("method"), obj.remove("id")) {
        (Some(Value::String(method)), Some(id)) => Ok(Incoming::Request { id, method, params }),
        (Some(Value::String(method)), None) => Ok(Incoming::Notification { method, params }),
        (Some(_), _) => Err(Error::Protocol("\"method\" is not a string".into())),
        (None, Some(id)) => {
            let outcome = match (obj.remove("result"), obj.remove("error")) {
                (Some(result), None) => Ok(result),
                (None, Some(err)) => Err(serde_json::from_value::<RpcError>(err)
                    .map_err(|e| Error::Protocol(format!("malformed error object: {e}")))?),
                (Some(_), Some(_)) => {
                    return Err(Error::Protocol(
                        "response has both \"result\" and \"error\"".into(),
                    ))
                }
                (None, None) => {
                    return Err(Error::Protocol(
                        "response has neither \"result\" nor \"error\"".into(),
                    ))
                }
            };
            Ok(Incoming::Response { id, outcome })
        }
        (None, None) => Err(Error::Protocol(
            "message has neither \"method\" nor \"id\"".into(),
        )),
    }
}

/// Options for [`Client::spawn`].
#[derive(Debug, Clone)]
pub struct ClientOptions {
    /// Per-request timeout (default 30 s).
    pub timeout: Duration,
    /// Cap on one incoming line (default [`DEFAULT_MAX_LINE_BYTES`]).
    pub max_line_bytes: usize,
    /// How long [`Client::shutdown`] waits after closing stdin before killing (default 2 s).
    pub shutdown_grace: Duration,
    /// Sent as `clientInfo`.
    pub client_info: Implementation,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            max_line_bytes: DEFAULT_MAX_LINE_BYTES,
            shutdown_grace: Duration::from_secs(2),
            client_info: Implementation {
                name: env!("CARGO_PKG_NAME").to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                title: None,
            },
        }
    }
}

enum Event {
    Message(Incoming),
    Malformed,
    Failed(Error),
    Eof,
}

/// A connected, initialized MCP stdio client.
pub struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Event>,
    next_id: u64,
    timeout: Duration,
    shutdown_grace: Duration,
    server: Option<InitializeResult>,
    malformed_lines: u64,
}

impl Client {
    /// Spawn `program args...`, then run the `initialize` handshake and send
    /// `notifications/initialized`. The child's stderr is inherited.
    ///
    /// Fails with [`Error::Spawn`] if the program cannot be started, and with
    /// [`Error::UnsupportedProtocolVersion`] if the server answers with a
    /// revision not in [`SUPPORTED_PROTOCOL_VERSIONS`].
    ///
    /// ```
    /// use mcp_client_stdio::{Client, ClientOptions, Error};
    ///
    /// let err = Client::spawn("no-such-mcp-server-xyz", [""; 0], ClientOptions::default())
    ///     .err()
    ///     .unwrap();
    /// assert!(matches!(err, Error::Spawn(_)));
    /// ```
    pub fn spawn<P, I, S>(program: P, args: I, options: ClientOptions) -> Result<Self>
    where
        P: AsRef<OsStr>,
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(Error::Spawn)?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let (tx, rx) = mpsc::channel();
        let mut client = Client {
            child,
            stdin,
            rx,
            next_id: 1,
            timeout: options.timeout,
            shutdown_grace: options.shutdown_grace,
            server: None,
            malformed_lines: 0,
        };
        let Some(stdout) = stdout else {
            return Err(Error::Protocol("child stdout was not captured".into()));
        };
        let limit = options.max_line_bytes;
        thread::Builder::new()
            .name("mcp-stdout-reader".into())
            .spawn(move || reader_loop(stdout, limit, tx))?;

        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": options.client_info,
        });
        let result = client.request("initialize", Some(params))?;
        let init: InitializeResult = serde_json::from_value(result)?;
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&init.protocol_version.as_str()) {
            return Err(Error::UnsupportedProtocolVersion(init.protocol_version));
        }
        client.notify("notifications/initialized", None)?;
        client.server = Some(init);
        Ok(client)
    }

    /// The server's `initialize` result.
    pub fn server_info(&self) -> &InitializeResult {
        self.server
            .as_ref()
            .expect("Client is only returned after a successful initialize")
    }

    /// The protocol revision the server answered with (one of
    /// [`SUPPORTED_PROTOCOL_VERSIONS`]).
    pub fn protocol_version(&self) -> &str {
        &self.server_info().protocol_version
    }

    /// Number of incoming lines skipped because they were not valid JSON-RPC.
    pub fn malformed_lines(&self) -> u64 {
        self.malformed_lines
    }

    /// `tools/list`, following `nextCursor` up to [`MAX_LIST_PAGES`] pages.
    pub fn list_tools(&mut self) -> Result<Vec<Tool>> {
        self.list_all::<ListToolsResult>("tools/list")
    }

    /// `resources/list`, following `nextCursor` up to [`MAX_LIST_PAGES`] pages.
    pub fn list_resources(&mut self) -> Result<Vec<Resource>> {
        self.list_all::<ListResourcesResult>("resources/list")
    }

    /// `resources/read` for one URI.
    pub fn read_resource(&mut self, uri: &str) -> Result<ReadResourceResult> {
        let params = json!({ "uri": uri });
        Ok(serde_json::from_value(
            self.request("resources/read", Some(params))?,
        )?)
    }

    /// `prompts/list`, following `nextCursor` up to [`MAX_LIST_PAGES`] pages.
    pub fn list_prompts(&mut self) -> Result<Vec<Prompt>> {
        self.list_all::<ListPromptsResult>("prompts/list")
    }

    /// `prompts/get`. MCP prompt arguments are string-to-string; an empty map
    /// sends no `arguments` field.
    pub fn get_prompt(
        &mut self,
        name: &str,
        arguments: &BTreeMap<String, String>,
    ) -> Result<GetPromptResult> {
        let params = if arguments.is_empty() {
            json!({ "name": name })
        } else {
            json!({ "name": name, "arguments": arguments })
        };
        Ok(serde_json::from_value(
            self.request("prompts/get", Some(params))?,
        )?)
    }

    fn list_all<P: Page>(&mut self, method: &str) -> Result<Vec<P::Item>> {
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let page: P = serde_json::from_value(self.request(method, params)?)?;
            let (page_items, next) = page.into_parts();
            items.extend(page_items);
            match next {
                Some(next) => cursor = Some(next),
                None => return Ok(items),
            }
        }
        Err(Error::Protocol(format!(
            "{method} did not finish within {MAX_LIST_PAGES} pages"
        )))
    }

    /// `tools/call`. `arguments` must be a JSON object (or `null` for none).
    pub fn call_tool(&mut self, name: &str, arguments: Value) -> Result<CallToolResult> {
        let params = match arguments {
            Value::Object(_) => json!({ "name": name, "arguments": arguments }),
            Value::Null => json!({ "name": name }),
            _ => return Err(Error::InvalidArguments),
        };
        Ok(serde_json::from_value(
            self.request("tools/call", Some(params))?,
        )?)
    }

    /// Send a request and wait for the response with the same id.
    pub fn request(&mut self, method: &str, params: Option<Value>) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.write(&encode_request(id, method, params.as_ref())?)?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let event = match self.rx.recv_timeout(remaining) {
                Ok(ev) => ev,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(Error::Timeout {
                        method: method.to_string(),
                        after: self.timeout,
                    })
                }
                Err(RecvTimeoutError::Disconnected) => return Err(Error::ServerExited),
            };
            match event {
                Event::Message(Incoming::Response { id: rid, outcome }) => {
                    if rid.as_u64() == Some(id) {
                        return outcome.map_err(Error::Rpc);
                    }
                    // Late or unknown response (e.g. after an earlier timeout): ignore.
                }
                Event::Message(Incoming::Notification { .. }) => {}
                Event::Message(Incoming::Request {
                    id: rid, method: m, ..
                }) => {
                    self.answer_server_request(rid, &m)?;
                }
                Event::Malformed => self.malformed_lines += 1,
                Event::Failed(e) => return Err(e),
                Event::Eof => return Err(Error::ServerExited),
            }
        }
    }

    /// Send a notification (no response expected).
    pub fn notify(&mut self, method: &str, params: Option<Value>) -> Result<()> {
        self.write(&encode_notification(method, params.as_ref())?)
    }

    /// Close stdin, wait up to the grace period for the server to exit, then kill it.
    pub fn shutdown(mut self) -> Result<ExitStatus> {
        self.shutdown_inner()
    }

    fn answer_server_request(&mut self, id: Value, method: &str) -> Result<()> {
        // This client offers no capabilities; answer `ping` and refuse the rest.
        let reply = if method == "ping" {
            json!({"jsonrpc": "2.0", "id": id, "result": {}})
        } else {
            json!({"jsonrpc": "2.0", "id": id,
                   "error": {"code": -32601, "message": "Method not found"}})
        };
        self.write(&frame(&reply)?)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let stdin = self.stdin.as_mut().ok_or(Error::ServerExited)?;
        match stdin.write_all(bytes).and_then(|()| stdin.flush()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Err(Error::ServerExited),
            Err(e) => Err(e.into()),
        }
    }

    fn shutdown_inner(&mut self) -> Result<ExitStatus> {
        drop(self.stdin.take());
        let deadline = Instant::now() + self.shutdown_grace;
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        // Ignore the error: the child may have exited between try_wait and kill.
        let _ = self.child.kill();
        Ok(self.child.wait()?)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.shutdown_inner();
        }
    }
}

fn reader_loop<R: Read>(stdout: R, limit: usize, tx: Sender<Event>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let event = match read_line_limited(&mut reader, limit) {
            Ok(None) => {
                let _ = tx.send(Event::Eof);
                return;
            }
            Ok(Some(line)) if line.iter().all(u8::is_ascii_whitespace) => continue,
            Ok(Some(line)) => match parse_message(&line) {
                Ok(msg) => Event::Message(msg),
                Err(_) => Event::Malformed,
            },
            Err(e) => {
                let _ = tx.send(Event::Failed(e));
                return;
            }
        };
        if tx.send(event).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn lines(input: &[u8], limit: usize) -> Vec<Result<Option<Vec<u8>>>> {
        let mut r = BufReader::with_capacity(4, Cursor::new(input.to_vec()));
        let mut out = Vec::new();
        loop {
            let item = read_line_limited(&mut r, limit);
            let stop = !matches!(item, Ok(Some(_)));
            out.push(item);
            if stop {
                return out;
            }
        }
    }

    #[test]
    fn encode_request_is_one_line_even_with_newlines_in_strings() {
        let params = json!({"name": "a\nb", "arguments": {"s": "x\r\ny"}});
        let bytes = encode_request(7, "tools/call", Some(&params)).unwrap();
        assert_eq!(bytes.iter().filter(|&&b| b == b'\n').count(), 1);
        assert_eq!(bytes.last(), Some(&b'\n'));
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["jsonrpc"], "2.0");
        assert_eq!(v["id"], 7);
        assert_eq!(v["method"], "tools/call");
        assert_eq!(v["params"]["name"], "a\nb");
    }

    #[test]
    fn encode_notification_has_no_id_and_omits_absent_params() {
        let bytes = encode_notification("notifications/initialized", None).unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(v.get("id").is_none());
        assert!(v.get("params").is_none());
        assert_eq!(v["method"], "notifications/initialized");
    }

    #[test]
    fn read_line_splits_strips_cr_and_handles_missing_final_newline() {
        let got = lines(b"{\"a\":1}\r\n\n{\"b\":2}", 64);
        let got: Vec<_> = got.into_iter().map(|r| r.unwrap()).collect();
        assert_eq!(
            got,
            vec![
                Some(b"{\"a\":1}".to_vec()),
                Some(Vec::new()),
                Some(b"{\"b\":2}".to_vec()),
                None
            ]
        );
    }

    #[test]
    fn read_line_accepts_exactly_limit_and_rejects_one_more() {
        let ok = lines(b"abcd\n", 4);
        assert_eq!(ok[0].as_ref().unwrap().as_deref(), Some(&b"abcd"[..]));
        let too_long = lines(b"abcde\n", 4);
        assert!(matches!(too_long[0], Err(Error::LineTooLong { limit: 4 })));
        // Also when the over-long line never ends (no newline before EOF).
        let unterminated = lines(&[b'x'; 100], 10);
        assert!(matches!(
            unterminated[0],
            Err(Error::LineTooLong { limit: 10 })
        ));
    }

    #[test]
    fn read_line_rejects_line_over_one_mib_default() {
        let mut big = vec![b'a'; DEFAULT_MAX_LINE_BYTES + 1];
        big.push(b'\n');
        let mut r = BufReader::new(Cursor::new(big));
        assert!(matches!(
            read_line_limited(&mut r, DEFAULT_MAX_LINE_BYTES),
            Err(Error::LineTooLong { .. })
        ));
    }

    #[test]
    fn parse_success_response() {
        let m = parse_message(br#"{"jsonrpc":"2.0","id":3,"result":{"tools":[]}}"#).unwrap();
        assert_eq!(
            m,
            Incoming::Response {
                id: json!(3),
                outcome: Ok(json!({"tools": []}))
            }
        );
    }

    #[test]
    fn parse_error_response_maps_to_rpc_error() {
        let m = parse_message(
            br#"{"jsonrpc":"2.0","id":4,"error":{"code":-32602,"message":"bad","data":{"x":1}}}"#,
        )
        .unwrap();
        let Incoming::Response {
            outcome: Err(e), ..
        } = m
        else {
            panic!("expected error response, got {m:?}");
        };
        assert_eq!(e.code, -32602);
        assert_eq!(e.message, "bad");
        assert_eq!(e.data, Some(json!({"x": 1})));
        assert_eq!(Error::Rpc(e).to_string(), "JSON-RPC error -32602: bad");
    }

    #[test]
    fn parse_notification_and_server_request() {
        let n = parse_message(br#"{"jsonrpc":"2.0","method":"notifications/message","params":{}}"#)
            .unwrap();
        assert!(
            matches!(n, Incoming::Notification { ref method, .. } if method == "notifications/message")
        );
        let r = parse_message(br#"{"jsonrpc":"2.0","id":"s1","method":"ping"}"#).unwrap();
        assert!(matches!(r, Incoming::Request { ref id, .. } if id == "s1"));
    }

    #[test]
    fn parse_rejects_malformed_and_hostile_messages() {
        let cases: &[&[u8]] = &[
            b"not json",
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":",
            b"[{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}]",
            b"42",
            b"{\"id\":1,\"result\":{}}",
            b"{\"jsonrpc\":\"1.0\",\"id\":1,\"result\":{}}",
            b"{\"jsonrpc\":\"2.0\",\"id\":1}",
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{},\"error\":{\"code\":1,\"message\":\"m\"}}",
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":\"x\"}}",
            b"{\"jsonrpc\":\"2.0\",\"method\":5}",
            b"{\"jsonrpc\":\"2.0\"}",
            b"\xff\xfe\x00",
        ];
        for case in cases {
            assert!(
                parse_message(case).is_err(),
                "accepted: {}",
                String::from_utf8_lossy(case)
            );
        }
    }

    #[test]
    fn call_tool_result_keeps_unknown_content_fields() {
        let raw = json!({
            "content": [
                {"type": "text", "text": "hi"},
                {"type": "image", "data": "AAAA", "mimeType": "image/png"}
            ],
            "structuredContent": {"n": 1},
            "isError": false
        });
        let r: CallToolResult = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(r.content[0].text.as_deref(), Some("hi"));
        assert_eq!(r.content[1].kind, "image");
        assert_eq!(r.content[1].extra["mimeType"], "image/png");
        assert_eq!(serde_json::to_value(&r).unwrap(), raw);
    }

    #[test]
    fn resource_and_prompt_types_accept_minimal_2024_11_05_shapes() {
        let r: ListResourcesResult =
            serde_json::from_value(json!({"resources": [{"uri": "a://b", "name": "b"}]})).unwrap();
        assert_eq!(r.resources[0].title, None);
        assert_eq!(r.next_cursor, None);
        let p: ListPromptsResult =
            serde_json::from_value(json!({"prompts": [{"name": "p"}]})).unwrap();
        assert!(p.prompts[0].arguments.is_empty());
        let g: GetPromptResult = serde_json::from_value(json!({"messages": [
            {"role": "user", "content": {"type": "image", "data": "AA", "mimeType": "image/png"}}
        ]}))
        .unwrap();
        assert_eq!(g.messages[0].content.kind, "image");
        assert_eq!(g.messages[0].content.extra["mimeType"], "image/png");
        // A resource without a URI is not a resource.
        assert!(serde_json::from_value::<ListResourcesResult>(
            json!({"resources": [{"name": "x"}]})
        )
        .is_err());
    }

    #[test]
    fn tool_without_input_schema_is_rejected() {
        let raw = json!({"tools": [{"name": "x"}]});
        assert!(serde_json::from_value::<ListToolsResult>(raw).is_err());
    }
}
