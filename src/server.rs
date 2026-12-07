//! The event loop and the clients: one thread, non-blocking sockets,
//! edge-triggered epoll.

use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::io::{AsRawFd, RawFd};

use crate::commands::{After, Store};
use crate::resp::{self, Parse, MAX_BULK};
use crate::sys::{self, Epoll, EpollEvent, EPOLLERR, EPOLLET, EPOLLIN, EPOLLOUT};

const MAX_EVENTS: usize = 128;
const LISTENER: u64 = u64::MAX;
/// Stop running a client's commands while this much of its output waits.
const OUTPUT_HIGH_WATER: usize = 1024 * 1024;
/// Largest input a client may buffer without completing a command.
const INPUT_LIMIT: usize = MAX_BULK + 64 * 1024;

struct Client {
    stream: TcpStream,
    /// Bytes read, not yet run as commands.
    input: Vec<u8>,
    /// Replies not yet sent: `output[out_pos..]`.
    output: Vec<u8>,
    out_pos: usize,
    /// Close once the output is sent (QUIT, or a protocol error).
    quit: bool,
    peer_closed: bool,
}

enum Next {
    Wait(u32),
    Close,
}

impl Client {
    fn new(stream: TcpStream) -> Client {
        Client {
            stream,
            input: Vec::new(),
            output: Vec::new(),
            out_pos: 0,
            quit: false,
            peer_closed: false,
        }
    }

    /// Reads until the socket would block or the client closes, or more
    /// than INPUT_LIMIT is buffered (parsing will then reject the command).
    fn read(&mut self) -> io::Result<()> {
        let mut chunk = [0u8; 16384];
        while self.input.len() <= INPUT_LIMIT {
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.peer_closed = true;
                    break;
                }
                Ok(n) => self.input.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Writes pending output. Ok(true) when all is sent.
    fn flush(&mut self) -> io::Result<bool> {
        while self.out_pos < self.output.len() {
            match self.stream.write(&self.output[self.out_pos..]) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => self.out_pos += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(false),
                Err(e) => return Err(e),
            }
        }
        self.output.clear();
        self.out_pos = 0;
        Ok(true)
    }

    /// Runs every complete command in the input, in order, until the output
    /// reaches the high-water mark. Returns true if it ran any.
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
}

/// Serves `store` until SIGINT or SIGTERM.
pub fn run(port: u16, store: &mut Store) -> io::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", port))?;
    listener.set_nonblocking(true)?;
    let epoll = Epoll::new()?;
    epoll.add(listener.as_raw_fd(), EPOLLIN | EPOLLET, LISTENER)?;
    let mut clients: HashMap<RawFd, Client> = HashMap::new();
    let mut events = [EpollEvent::zeroed(); MAX_EVENTS];

    println!("Ready to accept connections on port {port}");
    io::stdout().flush()?;

    // What `handle` decided, applied in one place.
    let settle = |clients: &mut HashMap<RawFd, Client>, fd: RawFd, next: Next| {
        let close = match next {
            Next::Wait(events) => epoll.modify(fd, events, fd as u64).is_err(),
            Next::Close => true,
        };
        if close {
            let _ = epoll.delete(fd);
            clients.remove(&fd); // drops the Client: closes the socket
        }
    };

    while sys::running() {
        // Wake at least once a second, so the everysec fsync can run.
        let n = match epoll.wait(&mut events, 1000) {
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        for event in &events[..n] {
            let (token, flags) = (event.data, event.events);
            if token == LISTENER {
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if stream.set_nonblocking(true).is_err() {
                                continue;
                            }
                            let fd = stream.as_raw_fd();
                            if epoll.add(fd, EPOLLIN | EPOLLET, fd as u64).is_err() {
                                continue;
                            }
                            let mut client = Client::new(stream);
                            let next = client.handle(store); // data may have arrived already
                            clients.insert(fd, client);
                            settle(&mut clients, fd, next);
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) => {
                            eprintln!("accept: {e}");
                            break;
                        }
                    }
                }
            } else {
                let fd = token as RawFd;
                let Some(client) = clients.get_mut(&fd) else {
                    continue;
                };
                let next = if flags & EPOLLERR != 0 {
                    Next::Close
                } else {
                    client.handle(store)
                };
                settle(&mut clients, fd, next);
            }
        }
        if let Some(aof) = &mut store.aof {
            aof.tick();
        }
    }
    println!("Shutting down");
    Ok(())
}
