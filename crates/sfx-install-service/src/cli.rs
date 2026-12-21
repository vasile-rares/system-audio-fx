//! The command line: what an administrator types to install, add devices, look and repair
//! (D-63). The decisions are in the library; this file reads the arguments, calls it and prints.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use sfx_install_service::adopt::{SettingsMove, adopt};
use sfx_install_service::audio;
use sfx_install_service::config::InstallConfig;
use sfx_install_service::daemon::{self, Sink};
use sfx_install_service::device::{AddOptions, add_device, remove_device};
use sfx_install_service::layout::DLL_NAME;
use sfx_install_service::plan::{apply, plan};
use sfx_install_service::report::{describe_registration, format_status};
use sfx_install_service::setup;
use sfx_install_service::slot::{Slot, SlotValues};
use sfx_install_service::system::{ClassState, DllState, System, observe};
use sfx_install_service::watcher::Event;
use sfx_install_service::winservice;
use sfx_install_service::winsys::WindowsSystem;
use sfx_ipc::{own_config, paths};

#[derive(Debug, Parser)]
#[command(
    name = "sfx-install-service",
    version,
    about = "Installs System Audio FX and repairs it"
)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Put the DLL in Program Files and register the APO classes (administrator).
    Install {
        /// The built DLL. Default: sfx_apo.dll next to this program.
        #[arg(long)]
        dll: Option<PathBuf>,
    },
    /// Replace the installed DLL with a new build; stops audio for a few seconds (administrator).
    Update { dll: PathBuf },
    /// Restore every device, remove the registration and the DLL (administrator).
    Uninstall,
    /// Show what is installed and how each managed device stands.
    Status,
    /// The service loop. The service manager starts it as `run`; in a terminal use `--console`.
    Run {
        /// Run in this terminal until Ctrl+C instead of as a Windows service.
        #[arg(long)]
        console: bool,
        /// Log why each look happened.
        #[arg(long)]
        verbose: bool,
    },
    /// Remove our values from a managed device the way a driver update does, to see the repair.
    SimulateDriverUpdate { id: String },
    /// Endpoints and the devices we manage.
    Device {
        #[command(subcommand)]
        action: DeviceCommand,
    },
}

#[derive(Debug, Subcommand)]
enum DeviceCommand {
    /// List the render endpoints and who holds each effect slot.
    List {
        /// Also the endpoints that are not plugged in or are disabled.
        #[arg(long)]
        all: bool,
    },
    /// Register the APO on an endpoint (administrator).
    Add {
        /// The endpoint GUID, from `device list`.
        id: String,
        /// Use this slot instead of the rule (efx, then mfx, then sfx, whichever is free).
        #[arg(long, value_enum)]
        slot: Option<SlotArg>,
        /// Take the slot even if another APO is in it, and do the same at every repair.
        #[arg(long)]
        replace: bool,
        /// Restart the Windows Audio service afterwards so a running graph takes the APO.
        #[arg(long)]
        restart_audio: bool,
    },
    /// Put the original slot back and stop managing an endpoint (administrator).
    Remove {
        id: String,
        #[arg(long)]
        restart_audio: bool,
    },
    /// A driver update gave a managed device a new endpoint: register the new one in its place
    /// and move its effect settings (administrator). The service does this by itself for devices
    /// whose identity it has learned; this is for the ones it could not follow.
    Adopt {
        /// The managed endpoint that is gone.
        old: String,
        /// The new endpoint of the same hardware, from `device list`.
        new: String,
        #[arg(long)]
        restart_audio: bool,
    },
    /// Check one device (or all) now and repair what was lost (administrator).
    Repair {
        id: Option<String>,
        #[arg(long)]
        restart_audio: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SlotArg {
    Efx,
    Mfx,
    Sfx,
}

impl From<SlotArg> for Slot {
    fn from(arg: SlotArg) -> Self {
        match arg {
            SlotArg::Efx => Slot::Efx,
            SlotArg::Mfx => Slot::Mfx,
            SlotArg::Sfx => Slot::Sfx,
        }
    }
}

pub fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Install { dll } => install(dll),
        Command::Update { dll } => update(&dll),
        Command::Uninstall => uninstall(),
        Command::Status => status(),
        Command::Run { console, verbose } => run_service(console, verbose),
        Command::SimulateDriverUpdate { id } => simulate_driver_update(&id),
        Command::Device { action } => match action {
            DeviceCommand::List { all } => device_list(all),
            DeviceCommand::Add {
                id,
                slot,
                replace,
                restart_audio,
            } => device_add(&id, slot.map(Slot::from), replace, restart_audio),
            DeviceCommand::Remove { id, restart_audio } => device_remove(&id, restart_audio),
            DeviceCommand::Adopt {
                old,
                new,
                restart_audio,
            } => device_adopt(&old, &new, restart_audio),
            DeviceCommand::Repair { id, restart_audio } => {
                device_repair(id.as_deref(), restart_audio)
            }
        },
    }
}

fn load_config() -> Result<InstallConfig> {
    let path = paths::install_path();
    InstallConfig::load(&path).with_context(|| format!("reading {}", path.display()))
}

fn save_config(config: &InstallConfig) -> Result<()> {
    let path = paths::install_path();
    config
        .save(&path)
        .with_context(|| format!("writing {}", path.display()))
}

fn check_dll_file(dll: &std::path::Path) -> Result<()> {
    if !dll.is_file() {
        bail!(
            "DLL not found: {} (build it with `cargo build --release -p sfx-apo` or pass it explicitly)",
            dll.display()
        );
    }
    Ok(())
}

fn install(dll: Option<PathBuf>) -> Result<()> {
    let dll = match dll {
        Some(path) => path,
        None => std::env::current_exe()?
            .parent()
            .map(|dir| dir.join(DLL_NAME))
            .context("cannot find the folder of this program")?,
    };
    check_dll_file(&dll)?;

    setup::prepare_folders()?;
    let mut system = WindowsSystem::machine();
    let layout = system.layout().clone();
    fs::create_dir_all(layout.bin_dir()).context("cannot create the install folder")?;
    fs::copy(&dll, layout.source_dll()).context("cannot copy the DLL to the install folder")?;
    if system.dll()? == DllState::Ok {
        println!("DLL already in place: {}", layout.installed_dll().display());
    } else {
        system.restore_dll().context(
            "the installed DLL could not be replaced; use `update` while audio is stopped",
        )?;
        println!("DLL installed: {}", layout.installed_dll().display());
    }
    system.write_com_class()?;
    system.write_apo_class()?;
    println!("COM class and APO description written.");

    // A running service holds its program, so it stops first and starts again with the new one.
    winservice::stop()?;
    let exe = std::env::current_exe()?;
    if exe != layout.exe() {
        fs::copy(&exe, layout.exe()).context("cannot copy this program to the install folder")?;
    }
    winservice::install(&layout)?;
    println!(
        "Service {} installed and started.",
        winservice::SERVICE_NAME
    );
    println!("Next: `device list`, then `device add <guid>`.");
    Ok(())
}

fn update(dll: &std::path::Path) -> Result<()> {
    check_dll_file(dll)?;
    let mut system = WindowsSystem::machine();
    let layout = system.layout().clone();
    audio::while_stopped(|| {
        fs::create_dir_all(layout.bin_dir()).context("cannot create the install folder")?;
        fs::copy(dll, layout.source_dll()).context("cannot copy the DLL")?;
        system.restore_dll()?;
        system.write_com_class()?;
        system.write_apo_class()?;
        Ok(())
    })?;
    println!("DLL updated: {}", layout.installed_dll().display());
    Ok(())
}

fn uninstall() -> Result<()> {
    // First, so that it does not repair what is being taken away.
    winservice::remove()?;
    println!("Service removed.");
    let mut config = load_config()?;
    let mut system = WindowsSystem::machine();
    let ids: Vec<String> = config.devices.iter().map(|d| d.id.clone()).collect();
    for id in ids {
        match remove_device(&mut config, &mut system, &id) {
            Ok(true) => println!("{id}: original slot put back"),
            Ok(false) => println!("{id}: nothing of ours in the slot, forgotten"),
            Err(e) => println!("{id}: WARNING {e}; it stays in the list"),
        }
    }
    save_config(&config)?;

    let layout = system.layout().clone();
    audio::while_stopped(|| {
        system.remove_classes()?;
        remove_if_there(&layout.installed_dll())?;
        let bin = layout.bin_dir();
        if bin.exists() {
            fs::remove_dir_all(&bin).with_context(|| format!("cannot delete {}", bin.display()))?;
        }
        // Succeeds only while the folder is empty, which is what we want.
        let _ = fs::remove_dir(layout.dir());
        Ok(())
    })?;
    println!("Registration and DLL removed. Config, presets, logs and backups are kept.");
    Ok(())
}

fn remove_if_there(path: &std::path::Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("cannot delete {}", path.display())),
    }
}

fn endpoint_names(system: &WindowsSystem) -> BTreeMap<String, String> {
    system
        .endpoints()
        .map(|list| list.into_iter().map(|e| (e.id, e.name)).collect())
        .unwrap_or_default()
}

fn status() -> Result<()> {
    let config = load_config()?;
    let system = WindowsSystem::machine();
    let observed = observe(&system, &config)?;
    let plan = plan(&config, &observed);
    let service = match winservice::state() {
        Some(state) => format!("{state:?}"),
        None => "not installed".to_string(),
    };
    println!("Service       {service}");
    print!(
        "{}",
        format_status(&observed, &plan, &endpoint_names(&system))
    );
    Ok(())
}

fn run_service(console: bool, verbose: bool) -> Result<()> {
    if !console {
        return winservice::dispatch();
    }
    let stop = Arc::new(Event::new()?);
    let for_handler = Arc::clone(&stop);
    ctrlc::set_handler(move || for_handler.set()).context("cannot listen for Ctrl+C")?;
    println!("Running in this terminal; Ctrl+C stops it.");
    daemon::run(&stop, &Sink::new(true), verbose)
}

fn simulate_driver_update(id: &str) -> Result<()> {
    let id = paths::normalize_endpoint_id(id)
        .with_context(|| format!("{id:?} is not an endpoint GUID"))?;
    let config = load_config()?;
    let device = config
        .device(&id)
        .with_context(|| format!("{id} is not managed"))?;
    let mut system = WindowsSystem::machine();
    if !system.read_slot(&id, device.slot)?.holds_our_apo() {
        bail!(
            "our APO is not in the {} slot of {id}: nothing to remove",
            device.slot
        );
    }
    system.write_slot(&id, device.slot, &SlotValues::default())?;
    println!(
        "Removed our values from the {} slot of {id}, as a driver update would.",
        device.slot
    );
    println!("The service should put them back within a few seconds (`status` shows it).");
    Ok(())
}

fn device_list(all: bool) -> Result<()> {
    let config = load_config()?;
    let system = WindowsSystem::machine();
    let mut endpoints = system.endpoints()?;
    endpoints.sort_by(|a, b| b.active.cmp(&a.active).then_with(|| a.name.cmp(&b.name)));
    for endpoint in endpoints {
        let managed = config.device(&endpoint.id);
        if !all && !endpoint.active && managed.is_none() {
            continue;
        }
        let mut head = format!(
            "{}  {}  [{}]",
            endpoint.id,
            endpoint.name,
            if endpoint.active {
                "active"
            } else {
                "not active"
            }
        );
        if let Some(device) = managed {
            head.push_str(&format!("  MANAGED in {}", device.slot));
        }
        if system.enhancements_off(&endpoint.id).unwrap_or(false) {
            head.push_str("  audio enhancements OFF");
        }
        println!("{head}");
        for slot in Slot::PREFERENCE {
            let holder = match system.read_slot(&endpoint.id, slot) {
                Err(e) => format!("unreadable ({e})"),
                Ok(values) => match values.clsid {
                    None => "-".to_string(),
                    Some(_) if values.holds_our_apo() => "System Audio FX (ours)".to_string(),
                    Some(clsid) => match system.apo_name(&clsid) {
                        Some(name) => format!("{name} {clsid}"),
                        None => clsid,
                    },
                },
            };
            println!("    {slot}: {holder}");
        }
    }
    Ok(())
}

fn device_add(id: &str, slot: Option<Slot>, replace: bool, restart_audio: bool) -> Result<()> {
    let id = paths::normalize_endpoint_id(id)
        .with_context(|| format!("{id:?} is not an endpoint GUID (see `device list`)"))?;
    let mut system = WindowsSystem::machine();
    if system.com_class()? != ClassState::Ok || system.apo_class()? != ClassState::Ok {
        bail!("the APO classes are not registered: run `install` first");
    }
    setup::prepare_folders()?;
    let mut config = load_config()?;

    let backup = setup::export_fx_properties(&id)?;
    println!(
        "Backup of the endpoint's registry key: {}",
        backup.display()
    );
    let used = add_device(&mut config, &mut system, &id, AddOptions { slot, replace })?;
    save_config(&config)
        .context("the registration was written but not saved: run `device remove` for this id")?;
    println!("Registered {id} in the {used} slot.");
    make_own_config(&id);
    after_change(restart_audio)
}

/// The device's own config file (D-87). The registration is done by now, so a failure here is only
/// said: the service makes the file at its next look.
fn make_own_config(id: &str) {
    match own_config::ensure(&paths::config_dir(), id) {
        Ok(true) => println!("Made its own config file: {id}.json (a copy of config.json)."),
        Ok(false) => println!("It already has its own config file."),
        Err(e) => println!("Could not make its own config file ({e}); the service will."),
    }
}

fn device_remove(id: &str, restart_audio: bool) -> Result<()> {
    let mut config = load_config()?;
    let mut system = WindowsSystem::machine();
    let restored = remove_device(&mut config, &mut system, id)?;
    save_config(&config)?;
    if restored {
        println!("The original slot was put back and the device is no longer managed.");
    } else {
        println!("The device is no longer managed (our APO was not in its slot).");
    }
    after_change(restart_audio)
}

fn device_adopt(old: &str, new: &str, restart_audio: bool) -> Result<()> {
    let new_id = paths::normalize_endpoint_id(new)
        .with_context(|| format!("{new:?} is not an endpoint GUID (see `device list`)"))?;
    setup::prepare_folders()?;
    let mut config = load_config()?;
    let mut system = WindowsSystem::machine();

    let backup = setup::export_fx_properties(&new_id)?;
    println!(
        "Backup of the new endpoint's registry key: {}",
        backup.display()
    );
    let (slot, settings) = adopt(
        &mut config,
        &mut system,
        &paths::config_dir(),
        old,
        new,
        daemon::unix_now(),
    )?;
    save_config(&config).context(
        "the registration was written but not saved: run `device remove` for the new id",
    )?;
    println!("Registered {new_id} in the {slot} slot instead of {old}.");
    match settings {
        SettingsMove::Moved => println!("Its effect settings were moved to the new endpoint."),
        SettingsMove::NothingToMove => println!("The old endpoint had no effect settings file."),
        SettingsMove::NewHasItsOwn => {
            println!("The new endpoint already has effect settings; the old file was left alone.")
        }
        SettingsMove::Failed(why) => println!("Could not move the effect settings: {why}"),
    }
    make_own_config(&new_id);
    after_change(restart_audio)
}

fn device_repair(id: Option<&str>, restart_audio: bool) -> Result<()> {
    let mut config = load_config()?;
    if let Some(id) = id {
        let id = paths::normalize_endpoint_id(id)
            .with_context(|| format!("{id:?} is not an endpoint GUID"))?;
        config.devices.retain(|d| d.id == id);
        if config.devices.is_empty() {
            bail!("{id} is not managed");
        }
    }
    let mut system = WindowsSystem::machine();
    let observed = observe(&system, &config)?;
    let plan = plan(&config, &observed);
    if plan.actions.is_empty() {
        println!("Nothing to repair.");
        for device in &plan.devices {
            println!(
                "{}  {}",
                device.id,
                describe_registration(&device.registration)
            );
        }
        return Ok(());
    }
    let mut failed = false;
    for outcome in apply(&plan, &mut system) {
        match outcome.result {
            Ok(()) => println!("done: {:?}", outcome.action),
            Err(e) => {
                failed = true;
                println!("FAILED: {:?}: {e}", outcome.action);
            }
        }
    }
    if failed {
        bail!("some repairs failed");
    }
    after_change(restart_audio)
}

fn after_change(restart_audio: bool) -> Result<()> {
    if restart_audio {
        audio::restart()
    } else {
        println!(
            "A graph that is already running takes the change only after the Windows Audio service restarts (--restart-audio)."
        );
        Ok(())
    }
}
