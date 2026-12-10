# mcp-client-stdio

A small blocking Model Context Protocol (MCP) stdio client library and CLI in Rust.

[![ci](https://github.com/gchaitanyabharath9/mcp-client-stdio/actions/workflows/ci.yml/badge.svg)](https://github.com/gchaitanyabharath9/mcp-client-stdio/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/mcp-client-stdio.svg)](https://crates.io/crates/mcp-client-stdio)
[![docs.rs](https://docs.rs/mcp-client-stdio/badge.svg)](https://docs.rs/mcp-client-stdio)
[![license](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![OpenSSF Scorecard](https://api.securityscorecards.dev/projects/github.com/gchaitanyabharath9/mcp-client-stdio/badge)](https://securityscorecards.dev/viewer/?uri=github.com/gchaitanyabharath9/mcp-client-stdio)

It spawns an MCP server as a child process, performs the `initialize` handshake over stdin/stdout and gives you tools, resources and prompts, as a Rust library or from the command line. No async runtime; three dependencies (`serde`, `serde_json`, `thiserror`); `#![forbid(unsafe_code)]`.

## Install

Requires Rust 1.82 or newer.

```
cargo install mcp-client-stdio --bin mcp-client-stdio
```

(`--bin` skips `mock-mcp-server`, a test helper that ships in the same package.)

As a library dependency:

```toml
[dependencies]
mcp-client-stdio = "0.3"
```

## Quick start

Build the CLI and the test-only mock server, then talk to the mock (run from the cargo target's `debug` directory; on Windows the binaries end in `.exe`):

```
$ cargo build
$ mcp-client-stdio call add '{"a":2,"b":40}' -- mock-mcp-server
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
$ mcp-client-stdio read file:///readme.txt -- mock-mcp-server
{
  "contents": [
    {
      "uri": "file:///readme.txt",
      "mimeType": "text/plain",
      "text": "hello from a resource\n"
    }
  ]
}
$ mcp-client-stdio prompt summarize '{"topic":"MCP"}' -- mock-mcp-server
{
  "description": "Summary prompt",
  "messages": [
    {
      "role": "user",
      "content": {
        "type": "text",
        "text": "Summarize MCP."
      }
    }
  ]
}
```

## CLI

```
mcp-client-stdio [--timeout-secs N] <subcommand> -- <server command> [args...]

  info                          print the server's initialize result
  list                          list tools
  call <tool> ['<json object>'] call a tool
  resources                     list resources
  read <uri>                    read one resource
  prompts                       list prompts
  prompt <name> ['<json object of strings>']
                                get a prompt with string arguments
```

Output is pretty-printed JSON on stdout. Exit status: 0 ok, 1 error (including a tool result with `isError: true`, which is still printed), 2 usage error. The server's stderr is passed through.

## Library

```rust
use mcp_client_stdio::{Client, ClientOptions};
use serde_json::json;
use std::collections::BTreeMap;

let mut client = Client::spawn("my-mcp-server", ["--stdio"], ClientOptions::default())?;
println!("{} speaks {}", client.server_info().server_info.name, client.protocol_version());
for tool in client.list_tools()? {
    println!("{}", tool.name);
}
let result = client.call_tool("echo", json!({ "text": "hi" }))?;
let readme = client.read_resource("file:///readme.txt")?;
let prompt = client.get_prompt("summarize", &BTreeMap::from([("topic".into(), "MCP".into())]))?;
client.shutdown()?;
```

API docs: `cargo doc --no-deps --open`.

## Features

- **Protocol negotiation.** Offers `2025-06-18`; accepts a server that answers `2025-06-18`, `2025-03-26` or `2024-11-05` (`Client::protocol_version` reports which). Any other answer is refused with `Error::UnsupportedProtocolVersion`.
- **Tools:** `tools/list` and `tools/call` (arguments must be a JSON object).
- **Resources:** `resources/list` and `resources/read` (text and base64 `blob` contents; blobs are not decoded).
- **Prompts:** `prompts/list` and `prompts/get` with string arguments.
- List methods follow `nextCursor`, at most 100 pages.
- Typed results (`InitializeResult`, `Tool`, `CallToolResult`, `Resource`, `ReadResourceResult`, `Prompt`, `GetPromptResult`, ...); unknown content-block fields are kept.
- Responses are matched by request id; late or unknown responses (for example after a timeout) are ignored. Server notifications are ignored. Lines that are not valid JSON-RPC are skipped and counted (`Client::malformed_lines`).
- Server-to-client `ping` is answered with `{}`; any other server request gets JSON-RPC error `-32601`.
- Typed errors: `Rpc(RpcError { code, message, data })`, `Timeout`, `ServerExited`, `LineTooLong`, `Protocol`, `UnsupportedProtocolVersion`, `Spawn`, `Io`, `Json`, `InvalidArguments`.
- Per-request timeout (default 30 s) through a reader thread and a channel.
- Incoming lines are capped at 1 MiB by default (`ClientOptions::max_line_bytes`; a trailing `\r` counts towards the cap).
- `Client::shutdown` (and `Drop`) close stdin, wait up to 2 s for the server to exit, then kill it.
- Framing and parsing (`encode_request`, `parse_message`, `read_line_limited`) are public and usable without a server.

## Tested against mcp-guard-mcp 0.1.0

`mcp-guard-mcp` 0.1.0 built from the `mcp-guard-cli` repository (`cargo build --release` of its `mcp-guard-mcp` package) with that repository's `policies/example.yaml`. Paths shortened; the full output is in `upgrade-evidence/gates.txt`.

```
$ mcp-client-stdio info -- mcp-guard-mcp --policy policies/example.yaml
{
  "protocolVersion": "2025-06-18",
  "capabilities": {
    "tools": {}
  },
  "serverInfo": {
    "name": "mcp-guard-mcp",
    "version": "0.1.0",
    "title": "mcp-guard: policy checks for MCP tool calls"
  },
  "instructions": "..."
}
$ mcp-client-stdio list -- mcp-guard-mcp --policy policies/example.yaml | grep '^    "name"'
    "name": "check_tool_call",
    "name": "get_guard_status",
    "name": "inspect_tool_schema",
    "name": "validate_policy",
$ mcp-client-stdio call check_tool_call '{"tool_name":"exec_shell","arguments":{"cmd":"ls"}}' \
    -- mcp-guard-mcp --policy policies/example.yaml \
    | grep -E '^    "(outcome|policy_sha256)"|^      "(allow|reason|tool|code)"'
      "allow": false,
      "reason": "tool is on the blocklist",
      "tool": "exec_shell"
    "outcome": "deny",
    "policy_sha256": "78485d3d70acf0c908d4d7f01079d7aa1bf1fe54f3c74b58296e8a64166ae314",
      "code": "TOOL_BLOCKLISTED",
$ mcp-client-stdio resources -- mcp-guard-mcp --policy policies/example.yaml
error: JSON-RPC error -32601: resources/list
```

(The `instructions` text is elided above. The server offers tools only, so `resources/list` is answered with "method not found".)

## Limitations

- Only the stdio transport. No Streamable HTTP or SSE.
- Not implemented: resource templates and subscriptions, sampling, roots, elicitation, completion, logging control, progress and cancellation. `Client::request` can send any method and returns raw JSON.
- The client does not change behaviour per negotiated revision; fields an older server never sends stay empty.
- Blocking API, one request in flight at a time (`&mut self`); no async interface.
- A response with `id: null` (a server's reply to a request it could not parse) is ignored, so that request ends in a timeout rather than an error.
- After a line exceeds the size cap the session is unusable; open a new client.
- The mock server is a second binary (`mock-mcp-server`) of this package so tests can find it; `cargo install` installs it too.
- Tested locally on Windows only. CI is set up for Linux, Windows and macOS plus an MSRV (1.82) job.

## Contributing

Issues and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for the checks to run, and [CHANGELOG.md](CHANGELOG.md) for history. Report security issues as described in [SECURITY.md](SECURITY.md).

## Licence

Apache-2.0. See [LICENSE](LICENSE). © Chaitanya Bharath Gopu.
