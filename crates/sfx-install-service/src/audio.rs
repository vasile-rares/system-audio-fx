//! Stopping and starting the Windows Audio service, which cuts the sound for a few seconds.
//!
//! A DLL that `audiodg.exe` has loaded cannot be replaced, and a slot value written under a
//! running graph is only taken after a restart (D-66), so `update`, `uninstall` and
//! `--restart-audio` need this. `net` and `sc` are used instead of the service API: the commands
//! are the same ones the old scripts ran, and it keeps `unsafe` out of the crate.

use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const SERVICE: &str = "audiosrv";

fn output(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("cannot run {program}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn wait_until(what: &str, seconds: u64, mut done: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if done()? {
            return Ok(());
        }
        sleep(Duration::from_millis(250));
    }
    bail!("timed out waiting for {what}")
}

fn service_state_is(word: &str) -> Result<bool> {
    Ok(output("sc", &["query", SERVICE])?.contains(word))
}

fn audiodg_is_running() -> Result<bool> {
    let list = output(
        "tasklist",
        &["/FI", "IMAGENAME eq audiodg.exe", "/NH", "/FO", "CSV"],
    )?;
    Ok(list.to_ascii_lowercase().contains("audiodg.exe"))
}

fn stop_quietly() -> Result<()> {
    output("net", &["stop", SERVICE, "/y"])?;
    wait_until("the audio service to stop", 30, || {
        service_state_is("STOPPED")
    })?;
    wait_until("audiodg.exe to exit", 15, || Ok(!audiodg_is_running()?))
}

fn start_quietly() -> Result<()> {
    output("net", &["start", SERVICE])?;
    wait_until("the audio service to run", 30, || {
        service_state_is("RUNNING")
    })
}

/// Stops the service and waits until `audiodg.exe` has let go of its DLLs.
pub fn stop() -> Result<()> {
    println!("Stopping the Windows Audio service (sound stops for a few seconds)...");
    stop_quietly()
}

pub fn start() -> Result<()> {
    start_quietly()?;
    println!("Windows Audio service is running again.");
    Ok(())
}

/// Runs `work` with the audio service stopped, and starts it again whatever `work` returns.
pub fn while_stopped<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    let stopped = stop();
    let result = stopped.and_then(|()| work());
    let started = start();
    let value = result?;
    started?;
    Ok(value)
}

/// A plain restart, for `--restart-audio`.
pub fn restart() -> Result<()> {
    while_stopped(|| Ok(()))
}

/// The restart the install service does by itself (D-72). It prints nothing, because a service
/// has no console. The audio service is started again even when stopping it failed, and once
/// more if the first start failed: sound must not stay dead because of this program.
pub fn restart_quietly() -> Result<()> {
    let stopped = stop_quietly();
    let started = start_quietly().or_else(|_| start_quietly());
    stopped.and(started)
}
