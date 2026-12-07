# Chapter 07: The Event Loop

The server is tcp-server-rust's loop with kv-store-c's per-client logic: read until the socket would block, run every complete command, write the replies, and repeat while that makes progress.

```rust
    fn handle(&mut self, store: &mut Store) -> Next {
        loop {
            if !self.peer_closed && !self.quit && self.read().is_err() {
                return Next::Close;
            }
            let progressed = self.process(store);
            match self.flush() {
                Err(_) => return Next::Close,
                Ok(false) => break, // the socket is full: wait for EPOLLOUT
                Ok(true) => {}
            }
            if self.quit {
                return Next::Close;
            }
            // All output is sent. Commands held back by the high-water mark
            // may still be waiting; go round again while that makes progress.
            if progressed && !self.input.is_empty() {
                continue;
            }
            // A client that has closed can send nothing more; whatever is
            // left is an incomplete command that will never finish.
            if self.peer_closed {
                return Next::Close;
            }
            break;
        }
        let pending = if self.output.len() > self.out_pos { EPOLLOUT } else { 0 };
        Next::Wait(EPOLLIN | EPOLLET | pending)
    }
```

## Backpressure

A client can pipeline commands faster than it reads replies. If the server kept running them, its output buffer for that client would grow without bound. So `process` stops running commands once a megabyte of replies is waiting, and `handle` comes back to them after the output has drained. The integration test stores a 64 KiB value, pipelines 400 `GET`s of it (about 26 MB of replies) before reading any, and checks that every reply arrives intact and in order. A separate check leaves half a command on one connection and makes sure another client is still served.

## One place that closes

`handle` returns what should happen, and one closure applies it:

```rust
    let settle = |clients: &mut HashMap<RawFd, Client>, fd: RawFd, next: Next| {
        let close = match next {
            Next::Wait(events) => epoll.modify(fd, events, fd as u64).is_err(),
            Next::Close => true,
        };
```

Removing a client from the map drops it, and dropping it closes its socket. The C version closes clients in `client_close`, called from eight places; here there is one.
