# Key-Value Store in Rust

The key-value server of [kv-store-c](https://github.com/implement-from-scratch/kv-store-c), ported to Rust with no crates: it speaks the Redis protocol (RESP, including inline commands), keeps its data in a chained hash table built by hand, and survives restarts by replaying an append-only file, cutting off a command half written by a crash and compacting on request. It passes kv-store-c's integration tests unchanged. It is an educational implementation, not meant for production use.

```text
$ ./kv_server -p 6379 -f data.aof
Loaded 0 commands from data.aof (0 keys)
Ready to accept connections on port 6379
$ redis-cli SET greeting hello      (or: printf 'SET greeting hello\r\n' | nc localhost 6379)
OK
```

## Architecture Overview

```text
+-----------+    +------------------+    +---------------+    +------------+
| main.rs   | -> | server.rs        | -> | commands.rs   | -> | table.rs   |
| options,  |    | epoll loop,      |    | Store: run a  |    | chained    |
| replay    |    | clients, back-   |    | command, log  |    | hash table |
| at start  |    | pressure         |    | then reply    |    +------------+
+-----------+    +------------------+    +---------------+
                          |                      |
                          v                      v
                   +-------------+        +-------------+
                   | resp.rs     |        | aof.rs      |  append, fsync policy,
                   | parse, reply|        | replay,     |  compaction by rename
                   +-------------+        | rewrite     |
                                          +-------------+
```

- **`src/table.rs`**: buckets of `Option<Box<Entry>>` chains, FNV-1a hashes cached per entry, doubling at load factor 1.
- **`src/resp.rs`**: one command from a byte buffer, its arguments borrowing the buffer; reply writers.
- **`src/commands.rs`**: PING, ECHO, SET, GET, DEL, EXISTS, INCR, DBSIZE, FLUSHALL, COMPACT, QUIT; writes are logged before they are applied and answered.
- **`src/aof.rs`**: the append-only file: append with a fsync policy, replay with torn-tail repair, rewrite by temporary file, sync, and rename.
- **`src/server.rs`**, **`src/sys.rs`**, **`src/main.rs`**: the epoll loop with per-client buffers and an output high-water mark, the system calls, and the command line.

## Memory Layout

```text
Store
  table: Table
    buckets: Vec<Option<Box<Entry>>>     (a power of two in length)
      [0] None
      [1] Some -> Entry { hash, key: Box<[u8]>, value: Vec<u8>, next: Some } -> Entry { next: None }
      [2] Some -> Entry { next: None }
    count
  aof: Option<Aof>                        (None with -n, and during replay)
    file: File, path, policy, dirty, last_fsync: Instant

HashMap<RawFd, Client>
  Client { stream: TcpStream, input: Vec<u8>, output: Vec<u8>, out_pos, quit, peer_closed }

Command<'a> (while a command runs; borrows Client.input)
  args: Vec<&'a [u8]>, consumed
```

## How it Works

1. **Start**: replay the log into the table (cutting off an incomplete last command; refusing a damaged file), then open it for appending.
2. **Read** a client's bytes until the socket would block.
3. **Parse** commands one after another; each runs while its arguments still borrow the input.
4. **Write commands**: append to the log, then change the table, then reply.
5. **Backpressure**: stop running a client's commands while a megabyte of its replies waits; resume when they drain.
6. **COMPACT**: write one SET per key to a temporary file, sync, rename over the log, sync the directory, reopen.
7. **Stop** on SIGINT or SIGTERM; dropping the store syncs the log.

## Building and Testing

Linux. Requires a Rust toolchain (stable) and, for the integration tests, Python 3.

```bash
make build              # ./kv_server (release)
./kv_server -p 6379 -f data.aof -s everysec
make test               # unit tests (cargo test)
make integration-test   # kv-store-c's integration tests against ./kv_server
make check              # fmt-check, clippy -D warnings, docs-check, unit and integration tests
make docker-check       # check inside the Dockerfile's image
```

## Documentation

The guide in [docs/](docs/README.md) covers what changes from C to Rust:

1. [From C to Rust](docs/01_from_c_to_rust.md)
2. [Buffers Are Vecs](docs/02_buffers_are_vecs.md)
3. [A Hash Table That Owns Its Chains](docs/03_a_hash_table_that_owns_its_chains.md)
4. [RESP with Borrowed Arguments](docs/04_resp_with_borrowed_arguments.md)
5. [Commands and the Store](docs/05_commands_and_the_store.md)
6. [The Log on Disk](docs/06_the_log_on_disk.md)
7. [The Event Loop](docs/07_the_event_loop.md)
8. [Testing](docs/08_testing.md)

## Limitations

As in kv-store-c: strings only, no expiry, no replication, the whole log is read into memory at startup, and one thread. Linux only (`epoll`).

## License

MIT. See [LICENSE](LICENSE).
