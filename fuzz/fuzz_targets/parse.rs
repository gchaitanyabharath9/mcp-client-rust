#![no_main]

use libfuzzer_sys::fuzz_target;
use std::io::Cursor;

fuzz_target!(|data: &[u8]| {
    // A hostile server line must never panic the parser.
    let _ = mcp_client_stdio::parse_message(data);

    // The line reader must honour its limit and never return a newline inside a line.
    let limit = 64;
    let mut input = Cursor::new(data);
    while let Ok(Some(line)) = mcp_client_stdio::read_line_limited(&mut input, limit) {
        assert!(line.len() <= limit);
        assert!(!line.contains(&b'\n'));
    }
});
