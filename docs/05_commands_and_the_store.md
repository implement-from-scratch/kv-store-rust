# Chapter 05: Commands and the Store

## Dispatch

The C version looks a command up in a table of names and argument counts, checks the count, and then dispatches with a chain of name comparisons. The Rust version keeps the table and dispatches with a `match` on the spec's name:

```rust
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
```

Every write command follows the rule of the C guide: write to the log first, change the table only if the log write succeeded, and reply last. So a client never hears `OK` for a write that is not in the log, and a failed write is never half applied:

```rust
    fn log(&mut self, args: &[&[u8]], out: &mut Vec<u8>) -> bool {
        if let Some(aof) = &mut self.aof {
            if aof.append(args).is_err() {
                resp::error(out, b"ERR could not write to the append-only file");
                return false;
            }
        }
        true
    }
```

## Replay without a flag

Replaying the log at startup runs the same commands with two differences: their replies are thrown away, and they must not be appended to the log again. The C version expresses the second by setting the store's `aof` pointer to `NULL` for the duration of the call and restoring it after. The Rust store holds its log as an `Option<Aof>`, and does the same thing with `take`:

```rust
    pub fn replay(&mut self, args: &[&[u8]]) -> bool {
        let aof = self.aof.take();
        let mut discard = Vec::new();
        self.execute(args, &mut discard);
        self.aof = aof;
        true
    }
```

`take` moves the log out, leaving `None`; the command runs against a store with no log; the log is put back.

## INCR's integers

`INCR` must refuse a value that is not exactly an integer. Rust's `str::parse::<i64>` is almost the right tool, but it accepts a leading `+`, which Redis (and the C version, whose unit test stores `+1` and expects `INCR` to fail) does not. So the check comes first:

```rust
/// A whole stored value as a signed 64-bit integer, as INCR needs: an
/// optional '-' and digits, nothing else (Rust's parse would also take '+').
fn parse_int64(value: &[u8]) -> Option<i64> {
    let digits = value.strip_prefix(b"-").unwrap_or(value);
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(value).ok()?.parse().ok()
}
```

Overflow is `checked_add`, which returns `None` instead of wrapping.
