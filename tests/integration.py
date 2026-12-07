"""Integration tests for kv_server, over raw sockets.

Raw sockets rather than a Redis client library, so the tests can send
exactly the bytes they want: pipelined commands, commands split into single
bytes, malformed input, and commands that never finish.

Usage: python3 tests/integration.py PHASE PORT AOF
The phases run in order against one append-only file; see integration.sh.
"""
import os
import socket
import sys
import threading
import time

PHASE = sys.argv[1]
PORT = int(sys.argv[2])
AOF = sys.argv[3]
failures = []

# The data every phase after "live" expects to find.
DATASET_KEYS = 500
BINARY_KEY = b"bin\x00key\r\n"
BINARY_VALUE = b"\x00\x01\r\n\xff" * 100


def check(name, condition, detail=""):
    print(("ok:   " if condition else "FAIL: ") + name + ("" if condition else f"  ({detail})"))
    if not condition:
        failures.append(name)


def encode(*args):
    """Encodes a command as a RESP array of bulk strings."""
    out = [b"*%d\r\n" % len(args)]
    for a in args:
        if isinstance(a, str):
            a = a.encode()
        elif isinstance(a, int):
            a = str(a).encode()
        out.append(b"$%d\r\n%s\r\n" % (len(a), a))
    return b"".join(out)


class Client:
    def __init__(self, timeout=20.0):
        self.sock = socket.create_connection(("127.0.0.1", PORT), timeout=timeout)
        self.buf = bytearray()

    def close(self):
        self.sock.close()

    def send(self, data):
        self.sock.sendall(data)

    def _fill(self):
        chunk = self.sock.recv(1 << 20)
        if not chunk:
            raise ConnectionError("connection closed by the server")
        self.buf += chunk

    def _line(self):
        while b"\r\n" not in self.buf:
            self._fill()
        line, _, _ = bytes(self.buf).partition(b"\r\n")
        del self.buf[: len(line) + 2]
        return line

    def reply(self):
        """Reads one reply. Errors come back as ("error", message)."""
        line = self._line()
        kind, rest = line[:1], line[1:]
        if kind == b"+":
            return rest.decode()
        if kind == b"-":
            return ("error", rest.decode())
        if kind == b":":
            return int(rest)
        if kind == b"$":
            n = int(rest)
            if n < 0:
                return None
            while len(self.buf) < n + 2:
                self._fill()
            data = bytes(self.buf[:n])
            del self.buf[: n + 2]
            return data
        raise ValueError(f"unexpected reply line {line!r}")

    def call(self, *args):
        self.send(encode(*args))
        return self.reply()

    def closed_by_server(self):
        """True if the server closes the connection within the timeout."""
        self.sock.settimeout(5)
        try:
            while True:
                if not self.sock.recv(4096):
                    return True
        except (socket.timeout, ConnectionResetError):
            return False


def is_error(reply, prefix="ERR"):
    return isinstance(reply, tuple) and reply[0] == "error" and reply[1].startswith(prefix)


def write_dataset(c):
    """Writes the data that later phases check, after a FLUSHALL."""
    check("FLUSHALL", c.call("FLUSHALL") == "OK")
    pipeline = b"".join(encode("SET", f"key:{i}", f"value:{i}") for i in range(DATASET_KEYS))
    c.send(pipeline)
    replies = [c.reply() for _ in range(DATASET_KEYS)]
    check("pipelined dataset writes", all(r == "OK" for r in replies))
    check("binary key and value", c.call("SET", BINARY_KEY, BINARY_VALUE) == "OK")
    # Overwrite one key many times, so the log has plenty to compact away.
    for i in range(300):
        c.send(encode("SET", "hot", i))
    check("overwrites", all(c.reply() == "OK" for _ in range(300)))
    check("SET gone", c.call("SET", "gone", "soon") == "OK")


def check_dataset(c, extra_keys=0):
    expected = DATASET_KEYS + 3 + extra_keys  # + binary, hot, counter
    check("DBSIZE after restart", c.call("DBSIZE") == expected, c.call("DBSIZE"))
    pipeline = b"".join(encode("GET", f"key:{i}") for i in range(DATASET_KEYS))
    c.send(pipeline)
    ok = all(c.reply() == f"value:{i}".encode() for i in range(DATASET_KEYS))
    check("every dataset key survived", ok)
    check("binary key survived", c.call("GET", BINARY_KEY) == BINARY_VALUE)
    check("last overwrite survived", c.call("GET", "hot") == b"299")
    check("counter survived", c.call("GET", "counter") == b"3")
    check("deleted key stayed deleted", c.call("EXISTS", "gone") == 0)


def phase_live():
    c = Client()
    check("PING", c.call("PING") == "PONG")
    check("PING with message", c.call("PING", "hi") == b"hi")
    check("ECHO", c.call("ECHO", "hello world") == b"hello world")
    check("command names ignore case", c.call("echo", "x") == b"x")
    check("GET missing", c.call("GET", "nothing") is None)
    check("SET", c.call("SET", "greeting", "hello") == "OK")
    check("GET", c.call("GET", "greeting") == b"hello")
    check("empty value", c.call("SET", "empty", "") == "OK" and c.call("GET", "empty") == b"")
    check("EXISTS counts", c.call("EXISTS", "greeting", "greeting", "nothing") == 2)
    check("DEL counts", c.call("DEL", "greeting", "nothing") == 1)
    check("INCR new key", c.call("INCR", "n") == 1)
    check("INCR again", c.call("INCR", "n") == 2)
    check("INCR non-integer", is_error(c.call("INCR", "empty")))
    check("unknown command", is_error(c.call("NOPE"), "ERR unknown command"))
    check("wrong arity", is_error(c.call("GET"), "ERR wrong number of arguments"))
    check("connection still usable after errors", c.call("PING") == "PONG")

    # Inline commands, as typed into telnet or nc.
    c.send(b"SET  inline   works\r\n")
    check("inline SET", c.reply() == "OK")
    c.send(b"GET inline\n")
    check("inline GET with bare LF", c.reply() == b"works")

    # A command split into single bytes is the same command.
    for byte in encode("SET", "split", "bytes"):
        c.send(bytes([byte]))
    check("command sent one byte at a time", c.reply() == "OK")

    # A value containing CR, LF, and NUL comes back unchanged.
    tricky = b"a\r\nb\x00c\r\n"
    check("binary-safe value", c.call("SET", "tricky", tricky) == "OK" and c.call("GET", "tricky") == tricky)

    # A large value, sent slowly in pieces.
    big = os.urandom(3 * 1024 * 1024)
    frame = encode("SET", "big", big)
    for i in range(0, len(frame), 256 * 1024):
        c.send(frame[i : i + 256 * 1024])
        time.sleep(0.01)
    check("3 MiB value stored", c.reply() == "OK")
    check("3 MiB value read back", c.call("GET", "big") == big)
    c.close()

    # Backpressure: pipeline many large replies without reading any. The
    # server must stop at its output high-water mark, wait for the socket to
    # drain, then carry on, with every reply complete and in order.
    c = Client()
    value = os.urandom(64 * 1024)
    check("SET 64 KiB value", c.call("SET", "chunk", value) == "OK")
    count = 400  # about 26 MB of replies
    c.send(b"".join(encode("GET", "chunk") for _ in range(count)) + encode("ECHO", "end"))
    time.sleep(0.5)  # let the server fill the socket and stall
    replies = [c.reply() for _ in range(count)]
    check("all pipelined replies arrive intact", all(r == value for r in replies))
    check("and in order", c.reply() == b"end")
    c.close()

    # Clients are served side by side, not one after another.
    a, b = Client(), Client()
    a.send(b"*2\r\n$3\r\nGET\r\n")  # a half-finished command
    check("second client is not blocked by the first", b.call("PING") == "PONG")
    a.send(b"$5\r\nsplit\r\n")
    check("first client finishes later", a.reply() == b"bytes")
    a.close()
    b.close()

    # Many clients at once.
    results = []

    def worker(n):
        cl = Client()
        ok = all(cl.call("INCR", "shared") > 0 for _ in range(50))
        results.append(ok)
        cl.close()

    threads = [threading.Thread(target=worker, args=(n,)) for n in range(10)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    c = Client()
    check("concurrent INCRs are not lost", len(results) == 10 and all(results) and c.call("GET", "shared") == b"500")

    # QUIT replies, then closes.
    check("QUIT", c.call("QUIT") == "OK")
    check("QUIT closes the connection", c.closed_by_server())
    c.close()

    # Protocol errors cannot be recovered from: reply, then close.
    for name, raw in [
        ("bad array length", b"*x\r\n"),
        ("too many arguments", b"*100000\r\n"),
        ("bulk string over the limit", b"*2\r\n$3\r\nGET\r\n$999999999\r\n"),
        ("missing CRLF after a bulk string", b"*1\r\n$4\r\nPINGxx"),
    ]:
        c = Client()
        c.send(raw)
        check(f"{name}: error reply", is_error(c.reply(), "ERR Protocol error"))
        check(f"{name}: connection closed", c.closed_by_server())
        c.close()

    # A client that disconnects mid-command does not disturb anyone else.
    c = Client()
    c.send(b"*3\r\n$3\r\nSET\r\n$7\r\nnever")
    c.close()
    c = Client()
    check("half a command from a gone client is dropped", c.call("EXISTS", "never") == 0)

    # The data later phases check, then COMPACT, then writes after it.
    write_dataset(c)
    before = os.path.getsize(AOF)
    check("COMPACT", c.call("COMPACT") == "OK")
    after = os.path.getsize(AOF)
    check("COMPACT shrinks the log", after < before, f"{before} -> {after}")
    check("DEL after COMPACT", c.call("DEL", "gone") == 1)
    for _ in range(3):
        c.call("INCR", "counter")
    check("INCR after COMPACT", c.call("GET", "counter") == b"3")
    check_dataset(c)
    c.close()


def phase_restart():
    c = Client()
    check_dataset(c)
    c.close()


def phase_torn():
    c = Client()
    check("the torn SET was not applied", c.call("EXISTS", "torn") == 0)
    check_dataset(c)
    check("writes work after the cut", c.call("SET", "after", "cut") == "OK")
    c.close()


def phase_final():
    c = Client()
    check("a write made after the cut survived", c.call("GET", "after") == b"cut")
    check_dataset(c, extra_keys=1)
    c.close()


PHASES = {"live": phase_live, "restart": phase_restart, "torn": phase_torn, "final": phase_final}
try:
    PHASES[PHASE]()
except (OSError, ValueError) as e:
    check(f"{PHASE}: no socket or protocol error", False, repr(e))

if failures:
    print(f"{len(failures)} check(s) failed in phase {PHASE}.")
    sys.exit(1)
