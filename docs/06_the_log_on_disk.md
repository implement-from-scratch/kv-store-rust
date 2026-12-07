# Chapter 06: The Log on Disk

`src/aof.rs` is the C `aof.c` with standard library types: a `File` instead of a descriptor, `write_all` instead of a loop around `write`, `sync_data` for `fdatasync`, and `set_len` for `ftruncate`.

## Replay

`replay` takes the action to perform for each command as a closure, where the C version takes a function pointer and a `void *` argument:

```rust
pub fn replay(path: &Path, mut apply: impl FnMut(&[&[u8]]) -> bool) -> io::Result<ReplayStats> {
    let mut stats = ReplayStats::default();
    let mut file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(stats), // no log yet
        Err(e) => return Err(e),
    };
    // Read the whole file. The log of a store that fits in memory fits in
    // memory too.
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;

    let mut pos = 0;
    while pos < data.len() {
        match resp::parse_command(&data[pos..]) {
            Parse::Incomplete => {
                // A crash in the middle of an append leaves a partial command
                // at the end. Everything before it is intact, so cut it off.
                stats.truncated_bytes = data.len() - pos;
                file.set_len(pos as u64)?;
                file.sync_all()?;
                break;
            }
            // The log only ever contains RESP arrays; anything else, or an
            // error before the end of the file, means it is damaged.
            Parse::Error(_) => return Err(corrupt("damaged command in the log")),
            Parse::Command(_) if data[pos] != b'*' => return Err(corrupt("not a RESP array")),
            Parse::Command(cmd) => {
                if !cmd.args.is_empty() {
                    if !apply(&cmd.args) {
                        return Err(corrupt("a command in the log was refused"));
                    }
                    stats.commands += 1;
                }
                pos += cmd.consumed;
            }
        }
    }
    Ok(stats)
```

The closure captures the store directly, so `main` can write:

```rust
        let stats = match aof::replay(&path, |args| store.replay(args)) {
            Ok(stats) => stats,
            Err(_) => {
                eprintln!("cannot load {}: the file is unreadable or corrupt", path.display());
                return ExitCode::FAILURE;
            }
        };
```

The three outcomes of the C version are all here: a missing file is an empty log; an incomplete command at the very end, the trace of a crash in the middle of an append, is cut off with `set_len` and synced; anything malformed before the end is an `InvalidData` error and the file is left untouched, because starting with half the data would silently lose the rest. The integration test appends 30 bytes of a half-written `SET` to the log and checks that the restarted server reports `Removed an incomplete command (30 bytes)`.

## Compaction

`COMPACT` writes one `SET` per key to a temporary file, syncs it, renames it over the log, and syncs the directory so that the rename itself survives a crash:

```rust
    pub fn rewrite(&mut self, table: &Table) -> io::Result<()> {
        let mut tmp_name = self.path.clone().into_os_string();
        tmp_name.push(".tmp");
        let tmp = PathBuf::from(tmp_name);
        let result = write_snapshot(&tmp, table);
        if let Err(e) = result {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        // rename replaces the old file atomically: anyone opening the path
        // sees either the old log or the new one.
        if let Err(e) = fs::rename(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        // Sync the directory, so that the rename itself is durable.
        if let Some(dir) = self.path.parent() {
            let dir = if dir.as_os_str().is_empty() {
                Path::new(".")
            } else {
                dir
            };
            if let Ok(d) = File::open(dir) {
                let _ = d.sync_all();
            }
        }
        // Our file still refers to the old, now unlinked, log: reopen.
        self.file = OpenOptions::new().append(true).open(&self.path)?;
        self.dirty = false;
        Ok(())
    }
```

After the rename, the open `File` still refers to the old log, which no longer has a name. Assigning a new `File` to `self.file` drops the old one, which closes it. In C, the same step is an explicit `close` followed by `open`, and forgetting the `close` would leak a descriptor to a file that takes up disk space until the server exits.

## Closing

```rust
impl Drop for Aof {
    fn drop(&mut self) {
        // Flush to disk when the server stops; the file closes itself.
        let _ = self.file.sync_all();
    }
```

The log is synced when the `Aof` is dropped: when the server stops, `main` returns, the store goes out of scope, and its log with it. There is no shutdown path that forgets to call `aof_close`.
