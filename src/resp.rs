//! RESP, the Redis serialization protocol (version 2). Clients send commands
//! as arrays of bulk strings:
//!
//! ```text
//! *3\r\n$3\r\nSET\r\n$3\r\nkey\r\n$5\r\nvalue\r\n
//! ```
//!
//! or, typed by hand, as one "inline" line: `SET key value\r\n`.

pub const MAX_ARGS: usize = 1024;
/// Largest single argument.
pub const MAX_BULK: usize = 8 * 1024 * 1024;
/// Longest inline command line.
pub const MAX_INLINE: usize = 64 * 1024;

/// One parsed command. The arguments borrow the input buffer.
#[derive(Debug, PartialEq, Eq)]
pub struct Command<'a> {
    /// Empty for an empty line.
    pub args: Vec<&'a [u8]>,
    /// Bytes used, so the caller can drop them.
    pub consumed: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parse<'a> {
    /// Need more bytes.
    Incomplete,
    Command(Command<'a>),
    /// Malformed: reply with the message, then close the connection.
    Error(&'static str),
}

/// The offset of the first "\r\n" in buf at or after `from`.
fn find_crlf(buf: &[u8], from: usize) -> Option<usize> {
    buf.get(from..)?.windows(2).position(|w| w == b"\r\n").map(|i| from + i)
}

/// The decimal number in `digits`, with one optional leading '-'. At most
/// 18 digits, so it cannot overflow.
fn parse_number(digits: &[u8]) -> Option<i64> {
    let (negative, digits) = match digits.split_first() {
        Some((b'-', rest)) => (true, rest),
        _ => (false, digits),
    };
    if digits.is_empty() || digits.len() > 18 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let n = digits.iter().fold(0i64, |n, &d| n * 10 + i64::from(d - b'0'));
    Some(if negative { -n } else { n })
}

/// "SET key value\r\n": arguments separated by spaces or tabs.
fn parse_inline(buf: &[u8]) -> Parse<'_> {
    let Some(nl) = buf.iter().position(|&c| c == b'\n') else {
        return if buf.len() > MAX_INLINE {
            Parse::Error("Protocol error: too big inline request")
        } else {
            Parse::Incomplete
        };
    };
    // Accept both "\r\n" and a bare "\n", as Redis does.
    let line = buf[..nl].strip_suffix(b"\r").unwrap_or(&buf[..nl]);
    let args: Vec<&[u8]> = line
        .split(|&c| c == b' ' || c == b'\t')
        .filter(|a| !a.is_empty())
        .collect();
    if args.len() > MAX_ARGS {
        return Parse::Error("Protocol error: too many arguments");
    }
    Parse::Command(Command { args, consumed: nl + 1 })
}

/// Parses one command from the start of buf. Binary-safe: bulk strings may
/// contain any bytes, including CR, LF, and NUL.
pub fn parse_command(buf: &[u8]) -> Parse<'_> {
    match buf.first() {
        None => return Parse::Incomplete,
        Some(b'*') => {}
        Some(_) => return parse_inline(buf),
    }
    // *<count>\r\n
    let Some(eol) = find_crlf(buf, 1) else {
        return if buf.len() > 32 {
            Parse::Error("Protocol error: invalid multibulk length")
        } else {
            Parse::Incomplete
        };
    };
    let count = match parse_number(&buf[1..eol]) {
        Some(n) if n <= MAX_ARGS as i64 => n,
        _ => return Parse::Error("Protocol error: invalid multibulk length"),
    };
    let mut pos = eol + 2;
    let mut args = Vec::new();
    // "*0" or "*-1" is an empty command.
    for _ in 0..count.max(0) {
        // $<length>\r\n<bytes>\r\n
        match buf.get(pos) {
            None => return Parse::Incomplete,
            Some(b'$') => {}
            Some(_) => return Parse::Error("Protocol error: expected '$'"),
        }
        let Some(eol) = find_crlf(buf, pos + 1) else {
            return if buf.len() - pos > 32 {
                Parse::Error("Protocol error: invalid bulk length")
            } else {
                Parse::Incomplete
            };
        };
        let len = match parse_number(&buf[pos + 1..eol]) {
            Some(n) if (0..=MAX_BULK as i64).contains(&n) => n as usize,
            _ => return Parse::Error("Protocol error: invalid bulk length"),
        };
        let data = eol + 2;
        if buf.len() < data + len + 2 {
            return Parse::Incomplete;
        }
        // The length says where the bytes end; the CRLF after them must be
        // there, but nothing inside them is interpreted.
        if &buf[data + len..data + len + 2] != b"\r\n" {
            return Parse::Error("Protocol error: bad bulk string terminator");
        }
        args.push(&buf[data..data + len]);
        pos = data + len + 2;
    }
    Parse::Command(Command { args, consumed: pos })
}

/// Reply writers: each appends one RESP value to `out`.
pub fn simple(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(format!("+{s}\r\n").as_bytes());
}

pub fn error(out: &mut Vec<u8>, message: &[u8]) {
    out.push(b'-');
    out.extend_from_slice(message);
    out.extend_from_slice(b"\r\n");
}

pub fn integer(out: &mut Vec<u8>, n: i64) {
    out.extend_from_slice(format!(":{n}\r\n").as_bytes());
}

pub fn bulk(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(format!("${}\r\n", bytes.len()).as_bytes());
    out.extend_from_slice(bytes);
    out.extend_from_slice(b"\r\n");
}

pub fn null(out: &mut Vec<u8>) {
    out.extend_from_slice(b"$-1\r\n");
}

/// Encodes a command as a RESP array (used to write the append-only log).
pub fn command(out: &mut Vec<u8>, args: &[&[u8]]) {
    out.extend_from_slice(format!("*{}\r\n", args.len()).as_bytes());
    for arg in args {
        bulk(out, arg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args_of(buf: &[u8]) -> (Vec<&[u8]>, usize) {
        match parse_command(buf) {
            Parse::Command(c) => (c.args, c.consumed),
            other => panic!("{other:?}"),
        }
    }

    fn is_error(buf: &[u8]) -> bool {
        matches!(parse_command(buf), Parse::Error(_))
    }

    #[test]
    fn array() {
        let text = b"*3\r\n$3\r\nSET\r\n$3\r\nkey\r\n$5\r\nvalue\r\n";
        let (args, consumed) = args_of(text);
        assert_eq!(args, [&b"SET"[..], b"key", b"value"]);
        assert_eq!(consumed, text.len());
    }

    #[test]
    fn every_prefix_is_incomplete() {
        let text = b"*2\r\n$4\r\nECHO\r\n$11\r\nhello world\r\n";
        for i in 0..text.len() {
            assert_eq!(parse_command(&text[..i]), Parse::Incomplete, "{i} bytes");
        }
        assert!(matches!(parse_command(text), Parse::Command(_)));
    }

    #[test]
    fn binary_bulk() {
        // The length decides where the bytes end, so CR, LF, and NUL inside
        // a bulk string are just data.
        let (args, _) = args_of(b"*2\r\n$3\r\nGET\r\n$5\r\na\r\n\0b\r\n");
        assert_eq!(args[1], b"a\r\n\0b");
    }

    #[test]
    fn two_commands_back_to_back() {
        let text = b"*1\r\n$4\r\nPING\r\n*1\r\n$6\r\nDBSIZE\r\n";
        let (args, used) = args_of(text);
        assert_eq!(args, [&b"PING"[..]]);
        let (args, _) = args_of(&text[used..]);
        assert_eq!(args, [&b"DBSIZE"[..]]);
    }

    #[test]
    fn inline() {
        let (args, _) = args_of(b"SET  greeting\thello\r\n");
        assert_eq!(args, [&b"SET"[..], b"greeting", b"hello"]);
        assert_eq!(args_of(b"PING\n").0.len(), 1);
        assert_eq!(args_of(b"\r\n"), (vec![], 2));
        assert_eq!(parse_command(b"PING"), Parse::Incomplete);
    }

    #[test]
    fn errors() {
        assert!(is_error(b"*x\r\n"));
        assert!(is_error(b"*2000\r\n")); // too many arguments
        assert!(is_error(b"*1\r\n+PING\r\n")); // not a bulk string
        assert!(is_error(b"*1\r\n$-5\r\n"));
        assert!(is_error(b"*1\r\n$999999999\r\n")); // over 8 MiB
        assert!(is_error(b"*1\r\n$4\r\nPINGxx")); // no CRLF after the bytes
        assert!(is_error(&vec![b'a'; MAX_INLINE + 10])); // an inline line with no end
    }

    #[test]
    fn writers() {
        let mut out = Vec::new();
        simple(&mut out, "OK");
        error(&mut out, b"ERR no");
        integer(&mut out, -42);
        bulk(&mut out, b"a\0b");
        null(&mut out);
        assert_eq!(out, b"+OK\r\n-ERR no\r\n:-42\r\n$3\r\na\0b\r\n$-1\r\n");

        let mut encoded = Vec::new();
        command(&mut encoded, &[b"DEL", b"k\r\n"]);
        let (args, consumed) = args_of(&encoded);
        assert_eq!(args, [&b"DEL"[..], b"k\r\n"]);
        assert_eq!(consumed, encoded.len());
    }
}
