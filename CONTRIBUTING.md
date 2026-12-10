# Contributing

Issues and pull requests are welcome. Keep changes small and focused, and add
a test for any behaviour you change.

Before you open a pull request, run the same checks as CI:

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
```

The minimum supported Rust version is 1.85 (`rust-version` in `Cargo.toml`);
please do not use newer language or library features without raising it.

The integration tests run `tests/support/mock_server.rs` as a real child
process. To test a new protocol method, add a mode or a handler there and a
test in `tests/client.rs`. Tests must not use the network.

Add a line under `[Unreleased]` in `CHANGELOG.md` for user-visible changes.
Security issues: see `SECURITY.md`, not the public issue tracker.
