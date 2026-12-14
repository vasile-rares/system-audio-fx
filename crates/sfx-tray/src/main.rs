//! `sfx-tray`, console build (M4 step 2): runs the pipe server until Ctrl+C. The tray icon and
//! the menu come in step 3.

use anyhow::Context;
use sfx_ipc::paths::PIPE_NAME;
use sfx_tray::presets::PresetStore;
use sfx_tray::server::ServerHandle;
use sfx_tray::service::{Locations, Service};

fn main() -> anyhow::Result<()> {
    let locations = Locations::system();
    if PresetStore::new(locations.presets_dir.clone())
        .install_defaults()
        .context("cannot write the first presets")?
    {
        println!(
            "wrote the first presets to {}",
            locations.presets_dir.display()
        );
    }
    let service = Service::new(locations);
    let server = ServerHandle::spawn(PIPE_NAME, service)
        .with_context(|| format!("cannot listen on {PIPE_NAME}; is another sfx-tray running?"))?;
    println!("sfx-tray listening on {PIPE_NAME} (Ctrl+C to stop)");

    // The server has its own thread; this one only waits for Ctrl+C.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(tokio::signal::ctrl_c())?;
    server.stop();
    println!("stopped");
    Ok(())
}
