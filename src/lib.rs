pub fn jsonrpc_ping(id: u64) -> String { format!("ping:{id}") }
#[cfg(test)] mod tests { use super::*; #[test] fn t() { assert_eq!(jsonrpc_ping(1), "ping:1"); } }
