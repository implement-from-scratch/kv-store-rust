#!/bin/sh
# Integration tests: run the real server several times on one append-only
# file, so that data must survive restarts.
#
#   1. live       protocol, commands, pipelining, backpressure, COMPACT
#   2. restart    everything written in phase 1 is back
#   3. torn tail  a half-written command at the end of the file is cut off
#   4. final      writes made after the cut survive too
#   5. damage     a corrupt file stops the server from starting
#
# Usage: tests/integration.sh ./kv_server [wrapper...]
# A wrapper (for example "valgrind --error-exitcode=1") runs the server.
set -u

SERVER=$1
shift
case "$SERVER" in
    /*) ;;
    *) SERVER="$(pwd)/$SERVER" ;;
esac
HERE=$(cd "$(dirname "$0")" && pwd)

WORK=$(mktemp -d)
LOG="$WORK/server.log"
AOF="$WORK/data.aof"
SERVER_PID=""
PORT=""
status=0
cleanup() {
    if [ -n "$SERVER_PID" ]; then
        kill "$SERVER_PID" 2> /dev/null
        wait "$SERVER_PID" 2> /dev/null
    fi
    rm -rf "$WORK"
}
trap cleanup EXIT

# start_server [options...]: starts the server on a free port with the
# given options and waits until it is ready. Retries a few ports.
RUNS=0
start_server() {
    attempt=0
    while [ $attempt -lt 5 ]; do
        attempt=$((attempt + 1))
        RUNS=$((RUNS + 1))
        PORT=$(( (($$ + RUNS * 7919) % 20000) + 20000 ))
        : > "$LOG"
        "$@" "$SERVER" -p "$PORT" -f "$AOF" $SERVER_OPTS > "$LOG" 2>&1 &
        SERVER_PID=$!
        i=0
        while [ $i -lt 300 ] && ! grep -q "^Ready" "$LOG" && kill -0 "$SERVER_PID" 2> /dev/null; do
            sleep 0.1
            i=$((i + 1))
        done
        if grep -q "^Ready" "$LOG"; then
            return 0
        fi
        kill "$SERVER_PID" 2> /dev/null
        wait "$SERVER_PID" 2> /dev/null
        SERVER_PID=""
    done
    echo "FAIL: server did not start"
    cat "$LOG"
    return 1
}

# stop_server: SIGINT, then require a clean exit.
stop_server() {
    kill -INT "$SERVER_PID"
    wait "$SERVER_PID"
    server_status=$?
    SERVER_PID=""
    if [ $server_status -ne 0 ] || ! grep -q "^Shutting down" "$LOG"; then
        echo "FAIL: server did not shut down cleanly (status $server_status)"
        tail -n 40 "$LOG"
        status=1
    fi
}

# phase NAME [wrapper...]: one server run with one set of Python checks.
phase() {
    name=$1
    shift
    echo "== $name"
    start_server "$@" || exit 1
    if ! python3 "$HERE/integration.py" "$name" "$PORT" "$AOF"; then
        status=1
        echo "--- server log ---"
        tail -n 40 "$LOG"
    fi
    stop_server
}

SERVER_OPTS="-s always"
phase live "$@"

SERVER_OPTS="-s everysec"
phase restart "$@"
if ! grep -q "^Loaded" "$LOG"; then
    echo "FAIL: restart did not report loading the log"
    status=1
fi

# A crash in the middle of an append leaves part of a command at the end.
printf '*3\r\n$3\r\nSET\r\n$4\r\ntorn\r\n$5\r\nhal' >> "$AOF"
phase torn "$@"
if grep -q "^Removed an incomplete command (30 bytes)" "$LOG"; then
    echo "ok:   the torn command was reported"
else
    echo "FAIL: the torn command was not reported"
    status=1
fi

SERVER_OPTS="-s no"
phase final "$@"

# A file damaged before its end must not be loaded: starting with half the
# data would silently lose the rest.
echo "== damage"
printf 'this is not RESP\r\n' > "$AOF"
"$@" "$SERVER" -p 0 -f "$AOF" > "$LOG" 2>&1
damage_status=$?
if [ $damage_status -ne 0 ] && grep -q "corrupt" "$LOG"; then
    echo "ok:   a damaged file stops the server"
else
    echo "FAIL: server started on a damaged file (status $damage_status)"
    cat "$LOG"
    status=1
fi

if [ $status -eq 0 ]; then
    echo "All integration tests passed."
fi
exit $status
