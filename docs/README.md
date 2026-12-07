# kv-store-rust Documentation

This guide ports the key-value server from [kv-store-c](https://github.com/implement-from-scratch/kv-store-c) to Rust, with no dependencies. Read the C guide's chapters on RESP, durability, and compaction first; these chapters cover what Rust changes.

## Part 1: Data Structures

1. [From C to Rust](./01_from_c_to_rust.md): what maps to what, and the same tests.
2. [Buffers Are Vecs](./02_buffers_are_vecs.md): `buffer.c` and `Vec<u8>`.
3. [A Hash Table That Owns Its Chains](./03_a_hash_table_that_owns_its_chains.md): `Option<Box<Entry>>`, a cursor for deleting, growing, and dropping long chains (`src/table.rs`).

## Part 2: The Server

4. [RESP with Borrowed Arguments](./04_resp_with_borrowed_arguments.md): commands that borrow the input, and borrows per field (`src/resp.rs`, `src/server.rs`).
5. [Commands and the Store](./05_commands_and_the_store.md): log before reply, replay by taking the log out, and INCR's integers (`src/commands.rs`).
6. [The Log on Disk](./06_the_log_on_disk.md): replay with a closure, torn tails, compaction, and syncing on drop (`src/aof.rs`).
7. [The Event Loop](./07_the_event_loop.md): backpressure, and one place that closes clients (`src/server.rs`).

## Part 3: Proving It Works

8. [Testing](./08_testing.md): ported unit tests, and the C version's five-phase integration tests (`tests/`).
