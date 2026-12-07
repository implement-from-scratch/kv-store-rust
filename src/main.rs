use std::path::PathBuf;
use std::process::ExitCode;

use kv_store_rust::aof::{self, Aof, FsyncPolicy};
use kv_store_rust::commands::Store;
use kv_store_rust::table::Table;
use kv_store_rust::{server, sys};

fn usage(prog: &str) {
    eprintln!(
        "Usage: {prog} [-p port] [-f file] [-s always|everysec|no] [-n]\n  \
         -p  port to listen on (default 6379)\n  \
         -f  append-only file (default appendonly.aof)\n  \
         -s  when to fsync the file (default everysec)\n  \
         -n  no persistence: keep data in memory only"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let mut port: u16 = 6379;
    let mut path = PathBuf::from("appendonly.aof");
    let mut policy = FsyncPolicy::EverySec;
    let mut persist = true;

    let mut i = 1;
    while i < args.len() {
        let value = args.get(i + 1).map(String::as_str);
        match (args[i].as_str(), value) {
            ("-p", Some(v)) => match v.parse() {
                Ok(p) => port = p,
                Err(_) => {
                    usage(&args[0]);
                    return ExitCode::FAILURE;
                }
            },
            ("-f", Some(v)) => path = PathBuf::from(v),
            ("-s", Some("always")) => policy = FsyncPolicy::Always,
            ("-s", Some("everysec")) => policy = FsyncPolicy::EverySec,
            ("-s", Some("no")) => policy = FsyncPolicy::No,
            ("-n", _) => {
                persist = false;
                i += 1;
                continue;
            }
            ("-h", _) => {
                usage(&args[0]);
                return ExitCode::SUCCESS;
            }
            _ => {
                usage(&args[0]);
                return ExitCode::FAILURE;
            }
        }
        i += 2;
    }

    let mut store = Store {
        table: Table::new(),
        aof: None,
    };
    if persist {
        // Rebuild the data from the log before accepting any client.
        let stats = match aof::replay(&path, |args| store.replay(args)) {
            Ok(stats) => stats,
            Err(_) => {
                eprintln!("cannot load {}: the file is unreadable or corrupt", path.display());
                return ExitCode::FAILURE;
            }
        };
        if stats.truncated_bytes > 0 {
            println!(
                "Removed an incomplete command ({} bytes) from the end of {}",
                stats.truncated_bytes,
                path.display()
            );
        }
        println!(
            "Loaded {} commands from {} ({} keys)",
            stats.commands,
            path.display(),
            store.table.len()
        );
        match Aof::open(&path, policy) {
            Ok(aof) => store.aof = Some(aof),
            Err(e) => {
                eprintln!("{}: {e}", path.display());
                return ExitCode::FAILURE;
            }
        }
    }

    // The Rust runtime already ignores SIGPIPE.
    if let Err(e) = sys::install_stop_handler() {
        eprintln!("signal: {e}");
        return ExitCode::FAILURE;
    }
    match server::run(port, &mut store) {
        Ok(()) => ExitCode::SUCCESS, // dropping the store syncs and closes the log
        Err(e) => {
            eprintln!("server: {e}");
            ExitCode::FAILURE
        }
    }
}
