//! Stand-in for the tray while M4 is being built (sfx-ctl replaces it in step 2).
//!
//! ```text
//! cargo run -p sfx-ipc --example poke -- show
//! cargo run -p sfx-ipc --example poke -- set pre.gain_db -12
//! cargo run -p sfx-ipc --example poke -- clear
//! ```
//!
//! Works on `%ProgramData%\system-audio-fx\run\default.bin`, the file the APO shares with the
//! tray; a path as the last argument overrides it.

use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::Ordering::{Acquire, Release};

use sfx_ipc::SharedFile;
use sfx_ipc::layout::{LIVE_ENTRIES, LiveCursor, key_hash};

fn default_path() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    base.join("system-audio-fx").join("run").join("default.bin")
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, rest) = args
        .split_first()
        .ok_or("usage: poke show | set <name> <value> | clear [path]")?;
    let path_arg = |index: usize| {
        rest.get(index)
            .map(PathBuf::from)
            .unwrap_or_else(default_path)
    };

    match command.as_str() {
        "show" => show(&SharedFile::open_or_create(&path_arg(0))?),
        "set" => {
            let name = rest.first().ok_or("set needs a name")?;
            let value: f32 = rest.get(1).ok_or("set needs a value")?.parse()?;
            let shared = SharedFile::open_or_create(&path_arg(2))?;
            shared
                .block()
                .live
                .set(key_hash(name), value)
                .map_err(|_| "the live table is full")?;
            println!("{name} ({:#010x}) = {value}", key_hash(name));
            Ok(())
        }
        "clear" => {
            // What the tray does after it saved the file: empty the table, then raise the
            // generation so the engine drops the live values it holds.
            let shared = SharedFile::open_or_create(&path_arg(0))?;
            shared.block().live.clear();
            shared.block().header.generation.fetch_add(1, Release);
            println!("live table cleared, generation raised");
            Ok(())
        }
        other => Err(format!("unknown command {other}").into()),
    }
}

fn show(shared: &SharedFile) -> Result<(), Box<dyn Error>> {
    let block = shared.block();
    let status = &block.status;
    let mode = match status.mode.load(Acquire) {
        0 => "stopped",
        1 => "active",
        2 => "bypass",
        3 => "faulted",
        _ => "unknown",
    };
    println!("engine   : {mode}");
    println!(
        "stream   : {} Hz, {} ch",
        status.sample_rate.load(Acquire),
        status.channels.load(Acquire)
    );
    println!("heartbeat: {}", status.heartbeat.load(Acquire));
    println!("live seen: {}", status.live_seen.load(Acquire));
    println!(
        "blocks   : {}   swaps: {}",
        status.blocks.load(Acquire),
        status.swaps.load(Acquire)
    );
    let meters = &block.meters;
    let level = |values: &[std::sync::atomic::AtomicU32]| {
        values
            .iter()
            .take(2)
            .map(|v| format!("{:.3}", f32::from_bits(v.load(Acquire))))
            .collect::<Vec<_>>()
            .join(" / ")
    };
    println!(
        "in peak  : {}   rms: {}",
        level(&meters.in_peak),
        level(&meters.in_rms)
    );
    println!(
        "out peak : {}   rms: {}",
        level(&meters.out_peak),
        level(&meters.out_rms)
    );
    let mut entries = 0;
    block.live.changes(&mut LiveCursor::new(), |key, value| {
        entries += 1;
        println!("live     : {key:#010x} = {value}");
    });
    println!("live table: {entries} of {LIVE_ENTRIES} entries");
    Ok(())
}
