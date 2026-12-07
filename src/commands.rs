//! The commands, and the store they work on.

use crate::aof::Aof;
use crate::resp;
use crate::table::Table;

pub struct Store {
    pub table: Table,
    /// None while replaying the log, or when persistence is off.
    pub aof: Option<Aof>,
}

/// What the connection should do after a command.
#[derive(Debug, PartialEq, Eq)]
pub enum After {
    KeepOpen,
    /// Close once the reply is sent (QUIT).
    Close,
}

struct Spec {
    name: &'static str,
    /// Including the command name.
    min_args: usize,
    /// None: no limit.
    max_args: Option<usize>,
}

const SPECS: [Spec; 11] = [
    Spec {
        name: "PING",
        min_args: 1,
        max_args: Some(2),
    },
    Spec {
        name: "ECHO",
        min_args: 2,
        max_args: Some(2),
    },
    Spec {
        name: "SET",
        min_args: 3,
        max_args: Some(3),
    },
    Spec {
        name: "GET",
        min_args: 2,
        max_args: Some(2),
    },
    Spec {
        name: "DEL",
        min_args: 2,
        max_args: None,
    },
    Spec {
        name: "EXISTS",
        min_args: 2,
        max_args: None,
    },
    Spec {
        name: "INCR",
        min_args: 2,
        max_args: Some(2),
    },
    Spec {
        name: "DBSIZE",
        min_args: 1,
        max_args: Some(1),
    },
    Spec {
        name: "FLUSHALL",
        min_args: 1,
        max_args: Some(1),
    },
    Spec {
        name: "COMPACT",
        min_args: 1,
        max_args: Some(1),
    },
    Spec {
        name: "QUIT",
        min_args: 1,
        max_args: Some(1),
    },
];

/// An error reply naming the command, at most 32 bytes of it.
fn named_error(out: &mut Vec<u8>, before: &str, name: &[u8], after: &str) {
    let mut message = before.as_bytes().to_vec();
    message.extend_from_slice(&name[..name.len().min(32)]);
    message.extend_from_slice(after.as_bytes());
    resp::error(out, &message);
}

/// A whole stored value as a signed 64-bit integer, as INCR needs: an
/// optional '-' and digits, nothing else (Rust's parse would also take '+').
fn parse_int64(value: &[u8]) -> Option<i64> {
    let digits = value.strip_prefix(b"-").unwrap_or(value);
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(value).ok()?.parse().ok()
}

impl Store {
    /// Writes the command to the log. Returns false (after replying with an
    /// error) if it could not be written: the change must then not be made.
    fn log(&mut self, args: &[&[u8]], out: &mut Vec<u8>) -> bool {
        if let Some(aof) = &mut self.aof {
            if aof.append(args).is_err() {
                resp::error(out, b"ERR could not write to the append-only file");
                return false;
            }
        }
        true
    }

    /// Runs one command: changes the store, appends the change to the log,
    /// and writes the reply to out. The log is written before the reply, so
    /// a client never hears "OK" for a write that is not in the log.
    pub fn execute(&mut self, args: &[&[u8]], out: &mut Vec<u8>) -> After {
        let name = args[0];
        let Some(spec) = SPECS.iter().find(|s| name.eq_ignore_ascii_case(s.name.as_bytes())) else {
            named_error(out, "ERR unknown command '", name, "'");
            return After::KeepOpen;
        };
        if args.len() < spec.min_args || spec.max_args.is_some_and(|max| args.len() > max) {
            named_error(out, "ERR wrong number of arguments for '", name, "' command");
            return After::KeepOpen;
        }
        match spec.name {
            "PING" if args.len() == 2 => resp::bulk(out, args[1]),
            "PING" => resp::simple(out, "PONG"),
            "ECHO" => resp::bulk(out, args[1]),
            "GET" => match self.table.get(args[1]) {
                Some(value) => resp::bulk(out, value),
                None => resp::null(out),
            },
            "EXISTS" => {
                let n = args[1..].iter().filter(|k| self.table.get(k).is_some()).count();
                resp::integer(out, n as i64);
            }
            "DBSIZE" => resp::integer(out, self.table.len() as i64),
            "SET" => {
                if self.log(args, out) {
                    self.table.set(args[1], args[2]);
                    resp::simple(out, "OK");
                }
            }
            "DEL" => {
                // A DEL that removes nothing changes nothing and is not logged.
                let present = args[1..].iter().any(|k| self.table.get(k).is_some());
                if !present || self.log(args, out) {
                    let removed = args[1..].iter().filter(|k| self.table.del(k)).count();
                    resp::integer(out, removed as i64);
                }
            }
            "INCR" => self.incr(args, out),
            "FLUSHALL" => {
                if self.log(args, out) {
                    self.table.clear();
                    resp::simple(out, "OK");
                }
            }
            "COMPACT" => match &mut self.aof {
                None => resp::error(out, b"ERR persistence is off"),
                Some(aof) => match aof.rewrite(&self.table) {
                    Ok(()) => resp::simple(out, "OK"),
                    Err(_) => resp::error(out, b"ERR could not rewrite the append-only file"),
                },
            },
            "QUIT" => {
                resp::simple(out, "OK");
                return After::Close;
            }
            _ => unreachable!("every name in SPECS is handled"),
        }
        After::KeepOpen
    }

    fn incr(&mut self, args: &[&[u8]], out: &mut Vec<u8>) {
        let value = match self.table.get(args[1]) {
            None => 0,
            Some(v) => match parse_int64(v) {
                Some(n) => n,
                None => {
                    // Validate before logging: a failed INCR must not appear in the log.
                    resp::error(out, b"ERR value is not an integer or out of range");
                    return;
                }
            },
        };
        let Some(value) = value.checked_add(1) else {
            resp::error(out, b"ERR increment or decrement would overflow");
            return;
        };
        if self.log(args, out) {
            self.table.set(args[1], value.to_string().as_bytes());
            resp::integer(out, value);
        }
    }

    /// Applies a command read from the log: same effect, no logging. The
    /// log is taken out of the store while the command runs, so replayed
    /// commands cannot be appended to it again; the reply is thrown away.
    pub fn replay(&mut self, args: &[&[u8]]) -> bool {
        let aof = self.aof.take();
        let mut discard = Vec::new();
        self.execute(args, &mut discard);
        self.aof = aof;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aof::{self, FsyncPolicy};
    use std::path::Path;

    /// Runs an inline command line and returns the reply.
    fn run(store: &mut Store, line: &str) -> String {
        let args: Vec<&[u8]> = line.split(' ').map(str::as_bytes).collect();
        let mut out = Vec::new();
        store.execute(&args, &mut out);
        String::from_utf8(out).unwrap()
    }

    fn memory_store() -> Store {
        Store {
            table: Table::new(),
            aof: None,
        }
    }

    #[test]
    fn replies() {
        let mut s = memory_store();
        let expect = [
            ("PING", "+PONG\r\n"),
            ("ping hi", "$2\r\nhi\r\n"),
            ("ECHO abc", "$3\r\nabc\r\n"),
            ("GET k", "$-1\r\n"),
            ("SET k v", "+OK\r\n"),
            ("get k", "$1\r\nv\r\n"),
            ("EXISTS k k missing", ":2\r\n"),
            ("DBSIZE", ":1\r\n"),
            ("DEL k missing", ":1\r\n"),
            ("DEL k", ":0\r\n"),
            ("INCR n", ":1\r\n"),
            ("INCR n", ":2\r\n"),
            ("SET n -5", "+OK\r\n"),
            ("INCR n", ":-4\r\n"),
            ("SET n 9223372036854775807", "+OK\r\n"),
            ("INCR n", "-ERR increment or decrement would overflow\r\n"),
            ("SET n abc", "+OK\r\n"),
            ("INCR n", "-ERR value is not an integer or out of range\r\n"),
            ("SET n +1", "+OK\r\n"),
            ("INCR n", "-ERR value is not an integer or out of range\r\n"),
            ("FLUSHALL", "+OK\r\n"),
            ("DBSIZE", ":0\r\n"),
            ("COMPACT", "-ERR persistence is off\r\n"),
            ("NOPE x", "-ERR unknown command 'NOPE'\r\n"),
            ("GET", "-ERR wrong number of arguments for 'GET' command\r\n"),
            ("SET a b c", "-ERR wrong number of arguments for 'SET' command\r\n"),
        ];
        for (line, reply) in expect {
            assert_eq!(run(&mut s, line), reply, "{line}");
        }
        let mut out = Vec::new();
        assert_eq!(s.execute(&[b"QUIT"], &mut out), After::Close);
        assert_eq!(out, b"+OK\r\n");
    }

    /// Replays the log at `path` into a new store.
    fn replayed(path: &Path) -> (Store, usize) {
        let mut store = memory_store();
        let stats = aof::replay(path, |args| store.replay(args)).unwrap();
        (store, stats.commands)
    }

    #[test]
    fn log_and_replay() {
        let dir = std::env::temp_dir().join(format!("kv-store-rust-cmd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("log.aof");
        let mut live = memory_store();
        live.aof = Some(Aof::open(&path, FsyncPolicy::No).unwrap());
        for (line, reply) in [
            ("SET a 1", "+OK\r\n"),
            ("SET b 2", "+OK\r\n"),
            ("INCR a", ":2\r\n"),
            ("SET s text", "+OK\r\n"),
            ("INCR s", "-ERR value is not an integer or out of range\r\n"), // not logged
            ("DEL b", ":1\r\n"),
            ("DEL never", ":0\r\n"),  // not logged
            ("GET a", "$1\r\n2\r\n"), // reads are never logged
            ("FLUSHALL", "+OK\r\n"),
            ("SET c 3", "+OK\r\n"),
            ("INCR counter", ":1\r\n"),
        ] {
            assert_eq!(run(&mut live, line), reply, "{line}");
        }
        live.aof = None; // closes the log

        // The log holds exactly the 8 commands that changed data.
        let (mut r, commands) = replayed(&path);
        assert_eq!((commands, r.table.len()), (8, 2));
        assert_eq!(run(&mut r, "GET c"), "$1\r\n3\r\n");
        assert_eq!(run(&mut r, "GET counter"), "$1\r\n1\r\n");
        assert_eq!(run(&mut r, "GET a"), "$-1\r\n");

        // COMPACT leaves a log that replays to the same data.
        live.aof = Some(Aof::open(&path, FsyncPolicy::No).unwrap());
        assert_eq!(run(&mut live, "COMPACT"), "+OK\r\n");
        assert_eq!(run(&mut live, "INCR counter"), ":2\r\n");
        live.aof = None;
        let (mut r, commands) = replayed(&path);
        assert_eq!((commands, r.table.len()), (3, 2)); // two SETs and the INCR
        assert_eq!(run(&mut r, "GET counter"), "$1\r\n2\r\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
