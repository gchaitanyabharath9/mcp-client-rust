# mcp-client-rust

A small blocking MCP stdio client library and CLI in Rust: spawn a server, initialize, list tools, call tools.

> **Not published.** The crates.io name `mcp-client-rust` belongs to someone else, so this crate has `publish = false`. It will need a different name if it is ever published. Use it as a git dependency or build from source.

## What it does today

- Spawns an MCP server process (`command` + `args`) and speaks newline-delimited JSON-RPC 2.0 over its stdin/stdout. The server's stderr is passed through.
- Sends `initialize` offering `protocolVersion` `2025-06-18` and `clientInfo`, then the `notifications/initialized` notification. A server may answer `2025-06-18`, `2025-03-26` or `2024-11-05` (`Client::protocol_version` reports which); any other answer is refused (`Error::UnsupportedProtocolVersion`).
- `tools/list`, `resources/list` and `prompts/list` (each follows `nextCursor`, at most 100 pages), `tools/call` with a JSON-object `arguments` value, `resources/read` and `prompts/get`. Results are parsed into typed structs (`InitializeResult`, `Tool`, `CallToolResult`, `Content`); unknown content fields are kept.
- Matches responses by request id; responses with unknown ids (for example a reply that arrives after a timeout) are ignored. Server notifications are ignored. Lines that are not valid JSON-RPC are skipped and counted (`Client::malformed_lines`).
- Answers server-to-client `ping` requests with `{}` and any other server request with JSON-RPC error `-32601`.
- JSON-RPC `error` objects become `Error::Rpc(RpcError { code, message, data })`. Other failures are typed too: `Timeout`, `ServerExited`, `LineTooLong`, `Protocol`, `Spawn`, `Io`, `Json`, `InvalidArguments`.
- Per-request timeout (default 30 s) using a reader thread and a channel; no async runtime.
- Incoming lines are capped at 1 MiB by default (`ClientOptions::max_line_bytes`); a longer line ends the session with `Error::LineTooLong`.
- Clean shutdown: `Client::shutdown` (and `Drop`) close stdin, wait up to 2 s for the server to exit, then kill it.

Dependencies: `serde`, `serde_json`, `thiserror`. `#![forbid(unsafe_code)]`.

## CLI

```
mcp-client-rust [--timeout-secs N] list -- <server command> [args...]
mcp-client-rust [--timeout-secs N] call <tool> ['<json object>'] -- <server command> [args...]
```

Exit status: 0 ok, 1 error (including a tool result with `isError: true`, which is still printed), 2 usage error.

Example, run against the test-only mock server in this repo (`tests/support/mock_server.rs`):

```
$ cargo build
$ mcp-client-rust list -- mock-mcp-server
[
  {
    "name": "echo",
    "description": "mock echo",
    "inputSchema": {
      "type": "object"
    }
  },
  {
    "name": "add",
    "description": "mock add",
    "inputSchema": {
      "type": "object"
    }
  },
  {
    "name": "fail",
    "description": "mock fail",
    "inputSchema": {
      "type": "object"
    }
  }
]
$ mcp-client-rust call add '{"a":2,"b":40}' -- mock-mcp-server
{
  "content": [
    {
      "type": "text",
      "text": "42"
    }
  ],
  "structuredContent": {
    "sum": 42
  },
  "isError": false
}
$ mcp-client-rust call fail '{}' -- mock-mcp-server
error: JSON-RPC error -32000: tool failed on purpose
$ echo $?
1
```

(Binary paths shortened; both binaries are in the cargo target directory after `cargo build`.)

## Library

```rust
use mcp_client_rust::{Client, ClientOptions};
use serde_json::json;

let mut client = Client::spawn("my-mcp-server", ["--stdio"], ClientOptions::default())?;
println!("{}", client.server_info().server_info.name);
for tool in client.list_tools()? {
    println!("{}", tool.name);
}
let result = client.call_tool("echo", json!({ "text": "hi" }))?;
client.shutdown()?;
```

## Tests

`cargo test` runs unit tests (framing, parsing, error mapping, malformed and hostile lines, the 1 MiB line cap) and integration tests that spawn the mock server as a real child process: initialize handshake, `tools/list` with pagination and a server `ping`, `tools/call` success, JSON-RPC error, tool-level `isError`, server exiting before and after initialize, timeout followed by a successful request, oversized line, endless pagination, protocol version mismatch, and the CLI. Gate output from the last local run is in `upgrade-evidence/gates.txt`.

## Limitations

- Only the stdio transport. No Streamable HTTP or SSE.
- Typed helpers cover tools, resources (list/read) and prompts (list/get). Resource templates, subscriptions, sampling, roots, elicitation, completion, logging control, progress and cancellation are not implemented (`Client::request` can send other methods and returns raw JSON).
- The client does not change its behaviour per negotiated revision; fields a 2024-11-05 server never sends simply stay empty.
- Blocking API, one request in flight at a time (`&mut self`); no async interface.
- A response with `id: null` (a server's reply to a request it could not parse) is ignored, so the request ends in a timeout rather than an error.
- After a line exceeds the size cap the session is unusable; open a new client.
- The mock server is built as a second binary (`mock-mcp-server`) of this package so tests can find it via `CARGO_BIN_EXE_mock-mcp-server`; `cargo install` would install it too.
- The gates were run locally on Windows only. The CI workflow targets ubuntu-latest but has not run on this branch yet; macOS is not tested.

License: Apache-2.0. © Chaitanya Bharath Gopu.
