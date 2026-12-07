# Chapter 08: Testing

```bash
make test               # unit tests (cargo test)
make integration-test   # kv-store-c's integration tests against ./kv_server
make check              # fmt, clippy -D warnings, docs-check, both of the above
```

## Unit tests

The C unit tests are ported case for case, 19 in all, from CI:

```text
test result: ok. 19 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

- `table.rs`: set, replace, and delete; binary keys; growth to 100,000 entries; FNV-1a known values; and deleting from the middle of a chain.
- `resp.rs`: arrays, every prefix of a command being incomplete, binary bulk strings, two commands back to back, inline commands, six kinds of malformed input, and the reply writers.
- `commands.rs`: every reply of every command, including the error replies, and a log written by live commands replayed into a fresh store, before and after `COMPACT`.
- `aof.rs`: a missing file, append and replay under two fsync policies, a torn tail cut off, damage refused, and compaction.

## kv-store-c's integration tests

They run unchanged, in five phases against one log file (chapter 1). Because they are the C version's own tests, passing them says the port behaves like the original where it matters: on the wire, on disk, and across restarts.

## Where to go from here

The C guide's suggestions apply: expiring keys, more data types, and replication. A Rust-specific one: make `Client` generic over the stream, as tcp-server-rust's `Connection` is, so that backpressure and partial reads can be unit tested with a scripted fake socket.
