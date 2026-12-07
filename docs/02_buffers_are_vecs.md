# Chapter 02: Buffers Are Vecs

kv-store-c begins with a byte buffer: a pointer, a length, and a capacity, grown geometrically with `realloc` so that appending is cheap on average, and consumed from the front with `memmove`. Its chapter explains why each piece is there.

Rust's `Vec<u8>` is exactly that structure, with the same doubling growth, and it is what this port uses everywhere the C code has a `buffer_t`. The operations map one to one:

| `buffer.c` | `Vec<u8>` |
| :--- | :--- |
| `buffer_append(b, bytes, n)` | `v.extend_from_slice(bytes)` |
| `buffer_reserve(b, n)` | `v.reserve(n)` |
| `buffer_consume(b, n)` (memmove to the front) | `v.drain(..n)` |
| `buffer_free(b)` | dropping the `Vec` |

Two differences matter. A C buffer can fail to grow, and every caller checks `buffer_append`'s result; a `Vec` that cannot allocate aborts the process, which is the standard library's choice for out-of-memory. And a `Vec` cannot be read past its length: the C code's `c->in.data + used` becomes the slice `&self.input[used..]`, which is checked.

A client's input buffer is consumed once per batch of commands, not once per command:

```rust
        self.input.drain(..used);
        progressed
```

`drain` moves the remaining bytes to the front, like `memmove`. Doing it once per batch keeps a client that pipelines thousands of small commands from paying for a move after each one.
