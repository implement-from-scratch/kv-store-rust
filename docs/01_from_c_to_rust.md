# Chapter 01: From C to Rust

This guide ports the key-value server from [kv-store-c](https://github.com/implement-from-scratch/kv-store-c) to Rust: a server that speaks the Redis protocol (RESP), keeps its data in a hash table, and survives restarts by replaying an append-only log. The design does not change. What changes is who keeps track of memory, ownership, and cleanup.

Read the C guide first, or alongside: it explains RESP, the commands, durability and `fsync`, and compaction. This one concentrates on what Rust does differently. The epoll and signal code comes from [tcp-server-rust](https://github.com/implement-from-scratch/tcp-server-rust).

## What maps to what

| C (kv-store-c) | Rust (this repository) |
| :--- | :--- |
| `buffer.c`: a growable byte buffer | `Vec<u8>` (chapter 2) |
| `hashtable.c`: chained entries, `malloc` and `free` per entry | `src/table.rs`: `Option<Box<Entry>>` chains that own each other |
| `resp.c`: `resp_command_t` with 1,024 pointer slots | `src/resp.rs`: `Command<'a>` with a `Vec<&'a [u8]>` |
| `commands.c`: `store_t`, a `NULL` reply buffer during replay | `src/commands.rs`: `Store` with `Option<Aof>`, taken out during replay |
| `aof.c`: `open`, `write`, `fsync`, `ftruncate`, `rename` | `src/aof.rs`: `File`, `write_all`, `sync_data`, `set_len`, `fs::rename` |
| `server.c`: `client_t`, `g_clients[4096]` | `src/server.rs`: `Client`, a `HashMap` that owns every client |
| `table_free`, `buffer_free`, `aof_close` on every exit path | `Drop` |

## No dependencies, and no HashMap for the data

`Cargo.toml` has no dependencies. More notably, the store does not use `std::collections::HashMap`, though it could. The hash table is the heart of the C guide, and building it in Rust is the best part of the port: a linked structure where every node is owned by exactly one other is where Rust's ownership rules are felt most (chapter 3). The server does use a `HashMap` for its clients, as tcp-server-rust does; that one is plumbing.

## The same tests

`tests/integration.sh` and `tests/integration.py` are copied from kv-store-c unchanged. They run the server five times on one append-only file: live commands and protocol errors, a restart, a restart after a command was half written to the end of the file, a final run, and a file damaged in the middle, which must stop the server from starting. All 77 checks pass against the Rust binary. From CI:

```text
== live
ok:   binary-safe value
ok:   3 MiB value read back
ok:   all pipelined replies arrive intact
ok:   second client is not blocked by the first
ok:   concurrent INCRs are not lost
ok:   missing CRLF after a bulk string: connection closed
ok:   COMPACT shrinks the log
...
== torn
ok:   the torn SET was not applied
ok:   the torn command was reported
== final
ok:   a write made after the cut survived
== damage
ok:   a damaged file stops the server
All integration tests passed.
```

The C unit tests are ported too, case for case, as `#[test]` functions next to the code.
