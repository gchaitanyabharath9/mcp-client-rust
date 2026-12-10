#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::Duration;

use mcp_client_stdio::{Client, ClientOptions};
use serde_json::Value;

const USAGE: &str = "\
usage:
  mcp-client-stdio [--timeout-secs N] <subcommand> -- <server command> [args...]

subcommands:
  info                          print the server's initialize result
  list                          list tools
  call <tool> ['<json object>'] call a tool
  resources                     list resources
  read <uri>                    read one resource
  prompts                       list prompts
  prompt <name> ['<json object of strings>']
                                get a prompt with string arguments

Spawns the server, performs the MCP initialize handshake over stdio and prints
the result as JSON on stdout. Exit status: 0 ok, 1 error (or the tool reported
isError), 2 usage error.";

enum Cmd {
    Info,
    List,
    Call {
        tool: String,
        args: Value,
    },
    Resources,
    Read {
        uri: String,
    },
    Prompts,
    Prompt {
        name: String,
        args: BTreeMap<String, String>,
    },
}

fn prompt_args(json: &str) -> Result<BTreeMap<String, String>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("prompt arguments: {e}"))?;
    let Value::Object(map) = v else {
        return Err("prompt arguments must be a JSON object".into());
    };
    map.into_iter()
        .map(|(k, v)| match v {
            Value::String(s) => Ok((k, s)),
            _ => Err(format!("prompt argument {k:?} must be a string")),
        })
        .collect()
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
        ["info"] => Cmd::Info,
        ["list"] => Cmd::List,
        ["resources"] => Cmd::Resources,
        ["read", uri] => Cmd::Read {
            uri: uri.to_string(),
        },
        ["prompts"] => Cmd::Prompts,
        ["prompt", name] => Cmd::Prompt {
            name: name.to_string(),
            args: BTreeMap::new(),
        },
        ["prompt", name, json] => Cmd::Prompt {
            name: name.to_string(),
            args: prompt_args(json)?,
        },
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

fn run(cli: Cli) -> Result<bool, mcp_client_stdio::Error> {
    let options = ClientOptions {
        timeout: cli.timeout,
        ..ClientOptions::default()
    };
    let mut client = Client::spawn(&cli.server[0], &cli.server[1..], options)?;
    let (json, ok) = match cli.cmd {
        Cmd::Info => (serde_json::to_string_pretty(client.server_info())?, true),
        Cmd::List => (serde_json::to_string_pretty(&client.list_tools()?)?, true),
        Cmd::Resources => (
            serde_json::to_string_pretty(&client.list_resources()?)?,
            true,
        ),
        Cmd::Read { uri } => (
            serde_json::to_string_pretty(&client.read_resource(&uri)?)?,
            true,
        ),
        Cmd::Prompts => (serde_json::to_string_pretty(&client.list_prompts()?)?, true),
        Cmd::Prompt { name, args } => (
            serde_json::to_string_pretty(&client.get_prompt(&name, &args)?)?,
            true,
        ),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 10,000 argument vectors built from a fixed-seed xorshift over CLI
    /// words and junk: `parse` never panics, and anything it accepts has a
    /// server command.
    #[test]
    fn parse_never_panics_on_hostile_argv() {
        const WORDS: &[&str] = &[
            "--",
            "list",
            "call",
            "info",
            "resources",
            "read",
            "prompts",
            "prompt",
            "--help",
            "--timeout-secs",
            "0",
            "5",
            "-1",
            "{}",
            "{\"a\":\"b\"}",
            "{\"a\":1}",
            "[]",
            "x",
            "",
            "\u{e9}",
            "18446744073709551616",
        ];
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut accepted = 0;
        for _ in 0..10_000 {
            let len = (next() % 7) as usize;
            let argv: Vec<String> = (0..len)
                .map(|_| WORDS[(next() % WORDS.len() as u64) as usize].to_string())
                .collect();
            if let Ok(Some(cli)) = parse(argv) {
                accepted += 1;
                assert!(!cli.server.is_empty());
                assert!(cli.timeout >= Duration::from_secs(1));
            }
        }
        assert!(accepted > 0);
    }
}
