# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.3.1] - 2026-12-16

No change to the library or its behavior; you can skip this release if you are on 0.3.0.

### Changed

- Published on crates.io as `mcp-client-stdio` (the name is free; the earlier
  "name taken" note referred to the old name). `publish = false` removed; the
  README installs from crates.io.
- The crates.io page links the repository homepage and docs.rs.
- The `v0.3.0` tag predates the removal of `publish = false`, so it differs from the package on crates.io in `Cargo.toml` only; the library code is the same. `v0.3.1` is tagged on the commit that matches what is published.

## [0.3.0] - 2026-12-10

### Changed

- Renamed from `mcp-client-rust` to `mcp-client-stdio` (repository, package). GitHub redirects the old repository URL.

### Added

- Protocol version negotiation: the client offers `2025-06-18` and accepts a
  server answering `2025-06-18`, `2025-03-26` or `2024-11-05`
  (`SUPPORTED_PROTOCOL_VERSIONS`, `Client::protocol_version`).
- `Client::list_resources`, `Client::read_resource`, `Client::list_prompts`
  and `Client::get_prompt`, with typed results.
- CLI subcommands `info`, `resources`, `read`, `prompts` and `prompt`.
- Deterministic hostile-input tests (fixed-seed xorshift, 10,000 inputs per
  parser and for the CLI argument parser).
- API documentation for every public item, with runnable doctests.
- CI on Linux, Windows and macOS, an MSRV job (Rust 1.82) and a `cargo doc`
  job; Dependabot for cargo and GitHub Actions.

### Changed

- A server answering `2024-11-05` or `2025-03-26` is now accepted instead of
  refused with `Error::UnsupportedProtocolVersion`.

### Documented

- The incoming line cap counts a trailing `\r` (behaviour unchanged).

## [0.2.0] - 2026-12-10

### Changed

- Rewrite: the earlier placeholder code was replaced by a working blocking MCP
  stdio client library and CLI. It spawns a server, performs the `initialize`
  handshake (MCP `2025-06-18` only), and supports `tools/list` (with
  pagination) and `tools/call`.

### Added

- Request/response matching by id, per-request timeouts, a 1 MiB line cap,
  typed errors, answers to server `ping`, and shutdown that kills a server
  that does not exit.
- A test-only mock server and integration tests that run it as a real child
  process.

[Unreleased]: https://github.com/gchaitanyabharath9/mcp-client-stdio/compare/v0.3.1...HEAD
[0.3.1]: https://github.com/gchaitanyabharath9/mcp-client-stdio/releases/tag/v0.3.1
[0.3.0]: https://github.com/gchaitanyabharath9/mcp-client-stdio/releases/tag/v0.3.0
[0.2.0]: https://github.com/gchaitanyabharath9/mcp-client-stdio/commits/main
