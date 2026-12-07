//! The few Linux system calls the standard library does not wrap: `epoll`
//! and `signal`. Each is declared by hand with `extern "C"`, which is all a
//! crate like `libc` does, and wrapped in a safe type.

use std::io;
use std::os::raw::c_int;
use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};

pub const EPOLLIN: u32 = 0x001;
pub const EPOLLOUT: u32 = 0x004;
pub const EPOLLERR: u32 = 0x008;
pub const EPOLLHUP: u32 = 0x010;
pub const EPOLLET: u32 = 1 << 31;

const EPOLL_CTL_ADD: c_int = 1;
const EPOLL_CTL_DEL: c_int = 2;
const EPOLL_CTL_MOD: c_int = 3;
const EPOLL_CLOEXEC: c_int = 0o2_000_000;

/// `struct epoll_event` from `<sys/epoll.h>`. On x86-64 the kernel declares
/// it packed (12 bytes, no padding before `data`); elsewhere it has the
/// natural C layout (16 bytes). Getting this wrong would make the kernel and
/// this program disagree about where each event starts.
#[cfg_attr(target_arch = "x86_64", repr(C, packed))]
#[cfg_attr(not(target_arch = "x86_64"), repr(C))]
#[derive(Clone, Copy)]
pub struct EpollEvent {
    pub events: u32,
    pub data: u64,
}

impl EpollEvent {
    pub const fn zeroed() -> EpollEvent {
        EpollEvent { events: 0, data: 0 }
    }
}

extern "C" {
    fn epoll_create1(flags: c_int) -> c_int;
    fn epoll_ctl(epfd: c_int, op: c_int, fd: c_int, event: *mut EpollEvent) -> c_int;
    fn epoll_wait(epfd: c_int, events: *mut EpollEvent, maxevents: c_int, timeout: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn signal(signum: c_int, handler: usize) -> usize;
}

/// An epoll instance. The descriptor is closed when the value is dropped.
pub struct Epoll {
    fd: RawFd,
}

impl Epoll {
    pub fn new() -> io::Result<Epoll> {
        // SAFETY: epoll_create1 takes no pointers.
        let fd = unsafe { epoll_create1(EPOLL_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Epoll { fd })
    }

    /// Starts watching fd for `events`; `token` comes back with each event.
    pub fn add(&self, fd: RawFd, events: u32, token: u64) -> io::Result<()> {
        self.ctl(EPOLL_CTL_ADD, fd, events, token)
    }

    pub fn modify(&self, fd: RawFd, events: u32, token: u64) -> io::Result<()> {
        self.ctl(EPOLL_CTL_MOD, fd, events, token)
    }

    pub fn delete(&self, fd: RawFd) -> io::Result<()> {
        // Linux before 2.6.9 required a non-null event even for DEL.
        self.ctl(EPOLL_CTL_DEL, fd, 0, 0)
    }

    fn ctl(&self, op: c_int, fd: RawFd, events: u32, token: u64) -> io::Result<()> {
        let mut event = EpollEvent { events, data: token };
        // SAFETY: `event` is a valid, live EpollEvent for the whole call.
        let r = unsafe { epoll_ctl(self.fd, op, fd, &mut event) };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Waits up to `timeout_ms` (-1: forever) and fills the front of
    /// `events`. Returns how many were filled.
    pub fn wait(&self, events: &mut [EpollEvent], timeout_ms: i32) -> io::Result<usize> {
        let max = c_int::try_from(events.len()).unwrap_or(c_int::MAX);
        // SAFETY: the kernel writes at most `max` events, and `events` has
        // room for that many.
        let n = unsafe { epoll_wait(self.fd, events.as_mut_ptr(), max, timeout_ms) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }
}

impl Drop for Epoll {
    fn drop(&mut self) {
        // SAFETY: we own the descriptor and close it exactly once.
        unsafe {
            close(self.fd);
        }
    }
}

static RUNNING: AtomicBool = AtomicBool::new(true);

extern "C" fn on_stop_signal(_signum: c_int) {
    // Storing to an atomic is async-signal-safe; almost nothing else is.
    RUNNING.store(false, Ordering::SeqCst);
}

/// Makes SIGINT and SIGTERM ask the server to stop instead of killing it.
pub fn install_stop_handler() -> io::Result<()> {
    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;
    const SIG_ERR: usize = usize::MAX;
    for signum in [SIGINT, SIGTERM] {
        // SAFETY: the handler is an extern "C" fn that only touches an
        // atomic, which is safe to do from a signal handler.
        let handler = on_stop_signal as extern "C" fn(c_int) as usize;
        let previous = unsafe { signal(signum, handler) };
        if previous == SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// False once a stop signal has arrived.
pub fn running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}
