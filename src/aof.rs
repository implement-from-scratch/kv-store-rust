//! The append-only file: every command that changes data is appended, in
//! RESP, before the client is told it succeeded. Replaying the file from
//! the start rebuilds the data after a restart.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::resp::{self, Parse};
use crate::table::Table;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsyncPolicy {
    /// fsync after every write: survives a power cut, slowest.
    Always,
    /// fsync once a second: loses at most a second of writes.
    EverySec,
    /// Leave it to the kernel: survives a crash of this process only.
    No,
}

pub struct Aof {
    file: File,
    path: PathBuf,
    policy: FsyncPolicy,
    /// Written since the last fsync.
    pub dirty: bool,
    last_fsync: Instant,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReplayStats {
    /// Commands replayed.
    pub commands: usize,
    /// Bytes of an incomplete last command, removed.
    pub truncated_bytes: usize,
}

fn corrupt(what: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, what.to_string())
}

/// Replays the file at `path`, calling `apply` for each command; `apply`
/// returns false to stop with an error. A missing file is an empty log. An
/// incomplete command at the very end (a write cut short by a crash) is cut
/// off the file and reported. A file that is damaged before its end is an
/// error of kind `InvalidData`, and is left alone.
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
}

impl Aof {
    /// Opens the file for appending, creating it if needed.
    pub fn open(path: &Path, policy: FsyncPolicy) -> io::Result<Aof> {
        let file = OpenOptions::new().append(true).create(true).open(path)?;
        Ok(Aof {
            file,
            path: path.to_path_buf(),
            policy,
            dirty: false,
            last_fsync: Instant::now(),
        })
    }

    /// Appends one command. With `FsyncPolicy::Always`, it is on disk when
    /// this returns.
    pub fn append(&mut self, args: &[&[u8]]) -> io::Result<()> {
        let mut line = Vec::new();
        resp::command(&mut line, args);
        // One write per command, with O_APPEND, so a command is never split
        // across two writes unless the disk fills up mid-write.
        self.file.write_all(&line)?;
        self.dirty = true;
        if self.policy == FsyncPolicy::Always {
            self.file.sync_data()?;
            self.dirty = false;
        }
        Ok(())
    }

    /// Called about once a second: fsyncs if the policy is `EverySec`.
    pub fn tick(&mut self) {
        if self.policy == FsyncPolicy::EverySec && self.dirty && self.last_fsync.elapsed() >= Duration::from_secs(1) {
            if self.file.sync_data().is_ok() {
                self.dirty = false;
            }
            self.last_fsync = Instant::now();
        }
    }

    /// Compacts the log: writes one SET per key to a temporary file, syncs
    /// it, and renames it over the log, so a crash at any moment leaves
    /// either the old log or the new one, never a mix.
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
}

/// The SET commands that recreate `table`, written to `path` and synced.
fn write_snapshot(path: &Path, table: &Table) -> io::Result<()> {
    let mut file = File::create(path)?;
    let mut pending = Vec::new();
    for (key, value) in table.iter() {
        resp::command(&mut pending, &[b"SET", key, value]);
        // Batch commands in memory and write them in large pieces.
        if pending.len() >= 1 << 20 {
            file.write_all(&pending)?;
            pending.clear();
        }
    }
    file.write_all(&pending)?;
    // The new log must be on disk before it replaces the old one.
    file.sync_all()
}

impl Drop for Aof {
    fn drop(&mut self) {
        // Flush to disk when the server stops; the file closes itself.
        let _ = self.file.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!("kv-store-rust-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Replays the file and returns its commands as "SET k v\n" lines.
    fn replay_lines(path: &Path) -> (String, ReplayStats) {
        let mut seen = String::new();
        let stats = replay(path, |args| {
            let words: Vec<String> = args.iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect();
            seen.push_str(&words.join(" "));
            seen.push('\n');
            true
        })
        .unwrap();
        (seen, stats)
    }

    #[test]
    fn a_missing_file_is_an_empty_log() {
        let dir = TempDir::new("missing");
        let (seen, stats) = replay_lines(&dir.0.join("none.aof"));
        assert_eq!((seen.as_str(), stats), ("", ReplayStats::default()));
    }

    #[test]
    fn append_then_replay() {
        let dir = TempDir::new("append");
        let path = dir.0.join("log.aof");
        {
            let mut aof = Aof::open(&path, FsyncPolicy::Always).unwrap();
            aof.append(&[b"SET", b"k", b"v1"]).unwrap();
            aof.append(&[b"DEL", b"k"]).unwrap();
            assert!(!aof.dirty); // Always synced already
        }
        assert_eq!(replay_lines(&path).0, "SET k v1\nDEL k\n");
        let mut aof = Aof::open(&path, FsyncPolicy::EverySec).unwrap();
        aof.append(&[b"SET", b"k", b"v1"]).unwrap();
        assert!(aof.dirty);
        drop(aof);
        let (seen, stats) = replay_lines(&path);
        assert_eq!(seen, "SET k v1\nDEL k\nSET k v1\n");
        assert_eq!(stats.commands, 3);
    }

    #[test]
    fn a_torn_tail_is_cut_off() {
        let dir = TempDir::new("torn");
        let path = dir.0.join("log.aof");
        let good = b"*3\r\n$3\r\nSET\r\n$1\r\na\r\n$1\r\n1\r\n";
        let torn = b"*3\r\n$3\r\nSET\r\n$1\r\nb\r\n$5\r\nhel";
        fs::write(&path, [&good[..], &torn[..]].concat()).unwrap();
        let (seen, stats) = replay_lines(&path);
        assert_eq!(seen, "SET a 1\n");
        assert_eq!(
            stats,
            ReplayStats {
                commands: 1,
                truncated_bytes: torn.len()
            }
        );
        assert_eq!(fs::metadata(&path).unwrap().len(), good.len() as u64); // cut off the file
                                                                           // A second replay finds nothing to cut.
        assert_eq!(replay_lines(&path).1.truncated_bytes, 0);
    }

    #[test]
    fn damage_is_an_error() {
        let dir = TempDir::new("damage");
        let path = dir.0.join("log.aof");
        // Not RESP at all; the damaged file is left alone.
        fs::write(&path, "hello\r\n").unwrap();
        assert_eq!(replay(&path, |_| true).unwrap_err().kind(), ErrorKind::InvalidData);
        assert_eq!(fs::metadata(&path).unwrap().len(), 7);
        // Damage in the middle, followed by a valid command.
        fs::write(&path, "*1\r\n$4\r\nPINGxx*1\r\n$4\r\nPING\r\n").unwrap();
        assert!(replay(&path, |_| true).is_err());
        // The apply function refusing a command stops the replay.
        fs::write(&path, "*1\r\n$4\r\nPING\r\n").unwrap();
        assert!(replay(&path, |_| false).is_err());
    }

    #[test]
    fn rewrite_compacts_the_log() {
        let dir = TempDir::new("rewrite");
        let path = dir.0.join("log.aof");
        let mut aof = Aof::open(&path, FsyncPolicy::No).unwrap();
        let mut table = Table::new();
        for i in 0..1000 {
            let value = i.to_string();
            aof.append(&[b"SET", b"x", value.as_bytes()]).unwrap();
            table.set(b"x", value.as_bytes());
        }
        table.set(b"bin\0key", b"a\r\nb");
        let before = fs::metadata(&path).unwrap().len();
        aof.rewrite(&table).unwrap();
        assert!(fs::metadata(&path).unwrap().len() < before / 10);
        assert!(!dir.0.join("log.aof.tmp").exists()); // renamed away
                                                      // Appends after the rewrite go to the new file.
        aof.append(&[b"DEL", b"x"]).unwrap();
        drop(aof);
        let (seen, stats) = replay_lines(&path);
        assert_eq!(stats.commands, 3);
        assert!(seen.contains("SET x 999\n"));
        assert!(seen.contains("SET bin\0key a\r\nb\n"));
        assert!(seen.ends_with("DEL x\n"));
    }
}
