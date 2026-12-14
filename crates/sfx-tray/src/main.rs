//! `sfx-tray`: the icon, the menu and the pipe the controllers talk to (M4 step 3b).
//!
//! In release it is a program without a console window; the log is
//! `%ProgramData%\system-audio-fx\logs\tray.log`. In debug it keeps its console.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;
use std::sync::Arc;

use anyhow::Context;
use sfx_ipc::paths::PIPE_NAME;
use sfx_tray::app::App;
use sfx_tray::autostart::Autostart;
use sfx_tray::devices::SystemDevices;
use sfx_tray::instance::{SingleInstance, TRAY_MUTEX};
use sfx_tray::presets::PresetStore;
use sfx_tray::server::ServerHandle;
use sfx_tray::service::{Locations, Service};
use sfx_tray::sessions::SystemSessions;
use sfx_tray::{gui, log};

fn main() -> ExitCode {
    log::init();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::error(&format!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run() -> anyhow::Result<()> {
    let Some(_instance) = SingleInstance::acquire(TRAY_MUTEX)? else {
        log::warn("the tray is already running; this one exits");
        return Ok(());
    };
    let locations = Locations::system();
    if PresetStore::new(locations.presets_dir.clone())
        .install_defaults()
        .context("cannot write the first presets")?
    {
        log::info(&format!(
            "wrote the first presets to {}",
            locations.presets_dir.display()
        ));
    }

    let service = || Service::new(locations.clone()).with_devices(Arc::new(SystemDevices));
    for line in service().apply_rules() {
        log::info(&line);
    }

    let server = ServerHandle::spawn(PIPE_NAME, service())
        .with_context(|| format!("cannot listen on {PIPE_NAME}"))?;
    log::info(&format!("listening on {PIPE_NAME}"));

    let app = App::new(
        service(),
        locations,
        Autostart::system(),
        std::env::current_exe().context("cannot find the program's own path")?,
    )
    .with_sessions(Arc::new(SystemSessions));
    let shown = gui::run(&app);
    server.stop();
    log::info("the tray stopped");
    shown.map_err(anyhow::Error::msg)
}
