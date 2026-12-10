#![forbid(unsafe_code)]

use std::process::ExitCode;
use std::time::Duration;

use mcp_client_rust::{Client, ClientOptions};
use serde_json::Value;

const USAGE: &str = "\
usage:
  mcp-client-rust [--timeout-secs N] list -- <server command> [args...]
  mcp-client-rust [--timeout-secs N] call <tool> ['<json object>'] -- <server command> [args...]

Spawns the server, performs the MCP initialize handshake over stdio and prints
the result as JSON on stdout. Exit status: 0 ok, 1 error (or the tool reported
isError), 2 usage error.";

enum Cmd {
    List,
    Call { tool: String, args: Value },
}

struct Cli {
    cmd: Cmd,
    timeout: Duration,
    server: Vec<String>,
}

fn parse(argv: Vec<String>) -> Result<Option<Cli>, String> {
    let (ours, server) = match argv.iter().position(|a| a == "--") {
        Some(i) => (argv[..i].to_vec(), argv[i + 1..].to_vec()),
        None => (argv, Vec::new()),
    };
    let mut timeout = Duration::from_secs(30);
    let mut rest = Vec::new();
    let mut it = ours.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(None),
            "--timeout-secs" => {
                let v = it.next().ok_or("--timeout-secs needs a value")?;
                let secs: u64 = v
                    .parse()
                    .map_err(|_| format!("invalid --timeout-secs value {v:?}"))?;
                if secs == 0 {
                    return Err("--timeout-secs must be at least 1".into());
                }
                timeout = Duration::from_secs(secs);
            }
            _ => rest.push(a),
        }
    }
    let cmd = match rest
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["list"] => Cmd::List,
        ["call", tool] => Cmd::Call {
            tool: tool.to_string(),
            args: Value::Object(Default::default()),
        },
        ["call", tool, json] => {
            let args: Value =
                serde_json::from_str(json).map_err(|e| format!("tool arguments: {e}"))?;
            if !args.is_object() {
                return Err("tool arguments must be a JSON object".into());
            }
            Cmd::Call {
                tool: tool.to_string(),
                args,
            }
        }
        [] => return Err("missing subcommand".into()),
        _ => return Err(format!("unexpected arguments: {}", rest.join(" "))),
    };
    if server.is_empty() {
        return Err("missing server command after `--`".into());
    }
    Ok(Some(Cli {
        cmd,
        timeout,
        server,
    }))
}

fn run(cli: Cli) -> Result<bool, mcp_client_rust::Error> {
    let options = ClientOptions {
        timeout: cli.timeout,
        ..ClientOptions::default()
    };
    let mut client = Client::spawn(&cli.server[0], &cli.server[1..], options)?;
    let (json, ok) = match cli.cmd {
        Cmd::List => (serde_json::to_string_pretty(&client.list_tools()?)?, true),
        Cmd::Call { tool, args } => {
            let res = client.call_tool(&tool, args)?;
            (serde_json::to_string_pretty(&res)?, !res.is_error)
        }
    };
    println!("{json}");
    client.shutdown()?;
    Ok(ok)
}

fn main() -> ExitCode {
    let cli = match parse(std::env::args().skip(1).collect()) {
        Ok(Some(cli)) => cli,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(msg) => {
            eprintln!("error: {msg}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(cli) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}
