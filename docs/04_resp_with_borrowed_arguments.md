# Chapter 04: RESP with Borrowed Arguments

The parser's rules are the C version's: arrays of bulk strings (`*3\r\n$3\r\nSET\r\n...`), inline commands typed by hand (`SET key value\r\n`), limits on the number of arguments (1,024), on a single argument (8 MiB), and on an inline line (64 KiB), and a protocol error for anything malformed.

The C parser fills a `resp_command_t` whose 1,024 argument slots point into the client's input buffer. That struct is 16 KiB, so the server allocates one and reuses it for every command. The Rust parser returns the arguments as slices that borrow the input:

```rust
pub struct Command<'a> {
    /// Empty for an empty line.
    pub args: Vec<&'a [u8]>,
    /// Bytes used, so the caller can drop them.
    pub consumed: usize,
}
```

```rust
pub enum Parse<'a> {
    /// Need more bytes.
    Incomplete,
    Command(Command<'a>),
    /// Malformed: reply with the message, then close the connection.
    Error(&'static str),
}
```

A bulk string's bytes are found by its length, never by scanning, which is what makes the protocol binary-safe:

```rust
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
```

## Using the arguments without copying them

The server runs each command as soon as it is parsed, while its arguments still borrow the client's input buffer, and the command writes its reply into the client's output buffer:

```rust
    fn process(&mut self, store: &mut Store) -> bool {
        let mut used = 0;
        let mut progressed = false;
        while !self.quit && self.output.len() - self.out_pos < OUTPUT_HIGH_WATER {
            match resp::parse_command(&self.input[used..]) {
                Parse::Incomplete => {
                    if self.input.len() - used > INPUT_LIMIT {
                        resp::error(&mut self.output, b"ERR Protocol error: request too large");
                        self.quit = true;
                    }
                    break;
                }
                Parse::Error(message) => {
                    // After a protocol error the stream cannot be resynchronised.
                    resp::error(&mut self.output, format!("ERR {message}").as_bytes());
                    self.quit = true;
                    break;
                }
                Parse::Command(cmd) => {
                    used += cmd.consumed;
                    progressed = true;
                    if !cmd.args.is_empty() && store.execute(&cmd.args, &mut self.output) == After::Close {
                        self.quit = true;
                    }
                }
            }
        }
        self.input.drain(..used);
        progressed
    }
```

`self.input` is borrowed by the parsed command and `self.output` is borrowed mutably by `execute`, at the same time. Rust allows that because they are different fields of the struct: the borrow checker tracks borrows per field within a function. What it would not allow is `drain`ing the input while a command still borrows it; the drain comes after the loop, when no command is alive.
