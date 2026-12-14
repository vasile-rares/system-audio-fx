//! The Windows service itself: the entry the Service Control Manager calls, and the commands
//! that create, start, stop and delete the service (`install` and `uninstall` use them).

use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_dispatcher;
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{Error as ServiceError, define_windows_service};

use crate::daemon::{self, Sink};
use crate::layout::Layout;
use crate::watcher::Event;
use sfx_ipc::log::Level;

pub const SERVICE_NAME: &str = "SfxInstallService";
const DISPLAY_NAME: &str = "System Audio FX install service";
const DESCRIPTION: &str = "Keeps the System Audio FX audio effect registered after driver updates.";

/// `ERROR_FAILED_SERVICE_CONTROLLER_CONNECT`: the program was not started by the service manager.
const NOT_A_SERVICE: i32 = 1063;

define_windows_service!(ffi_service_main, service_main);

/// Hands the thread to the service manager; returns when the service has stopped.
pub fn dispatch() -> Result<()> {
    match service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
        Ok(()) => Ok(()),
        Err(ServiceError::Winapi(e)) if e.raw_os_error() == Some(NOT_A_SERVICE) => {
            anyhow::bail!("this is not the Windows service: use `run --console` in a terminal")
        }
        Err(e) => Err(e).context("cannot connect to the service manager"),
    }
}

fn service_main(_arguments: Vec<OsString>) {
    let sink = Sink::new(false);
    if let Err(e) = run_service(&sink) {
        sink.line(Level::Error, &format!("the install service failed: {e:#}"));
    }
}

fn run_service(sink: &Sink) -> Result<()> {
    let stop = Arc::new(Event::new()?);
    let for_handler = Arc::clone(&stop);
    let status = service_control_handler::register(SERVICE_NAME, move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            for_handler.set();
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;

    let report = |state: ServiceState, accept: ServiceControlAccept, code: u32| ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(code),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    };
    status.set_service_status(report(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        0,
    ))?;
    let result = daemon::run(&stop, sink, false);
    status.set_service_status(report(
        ServiceState::Stopped,
        ServiceControlAccept::empty(),
        u32::from(result.is_err()),
    ))?;
    result
}

fn manager() -> Result<ServiceManager> {
    ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .context("cannot open the service manager")
}

const ACCESS: ServiceAccess = ServiceAccess::QUERY_STATUS
    .union(ServiceAccess::START)
    .union(ServiceAccess::STOP)
    .union(ServiceAccess::CHANGE_CONFIG)
    .union(ServiceAccess::DELETE);

fn wait_for(
    service: &windows_service::service::Service,
    wanted: ServiceState,
    seconds: u64,
) -> Result<()> {
    for _ in 0..seconds * 4 {
        if service.query_status()?.current_state == wanted {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    anyhow::bail!("the service did not reach {wanted:?} in {seconds} s")
}

/// Stops the service if it exists and runs; `false` if there is no such service.
pub fn stop() -> Result<bool> {
    let Ok(service) = manager()?.open_service(SERVICE_NAME, ACCESS) else {
        return Ok(false);
    };
    if service.query_status()?.current_state != ServiceState::Stopped {
        let _ = service.stop();
        wait_for(&service, ServiceState::Stopped, 30)?;
    }
    Ok(true)
}

/// Creates the service (or corrects an existing one), copies nothing: the program must already
/// be at `layout.exe()`. Starts it.
pub fn install(layout: &Layout) -> Result<()> {
    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: layout.exe(),
        launch_arguments: vec![OsString::from("run")],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };
    let manager = manager()?;
    let service = match manager.open_service(SERVICE_NAME, ACCESS) {
        Ok(existing) => {
            existing
                .change_config(&info)
                .context("cannot update the service")?;
            existing
        }
        Err(_) => manager
            .create_service(&info, ACCESS)
            .context("cannot create the service")?,
    };
    service.set_description(DESCRIPTION)?;
    // Restart after a crash (after 5 s, then 30 s, then 60 s); forget the count after a day.
    service.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
        reboot_msg: None,
        command: None,
        actions: Some(
            [5, 30, 60]
                .into_iter()
                .map(|secs| ServiceAction {
                    action_type: ServiceActionType::Restart,
                    delay: Duration::from_secs(secs),
                })
                .collect(),
        ),
    })?;
    service
        .start::<OsString>(&[])
        .context("cannot start the service")?;
    wait_for(&service, ServiceState::Running, 15)
}

/// Stops and deletes the service; nothing happens if it does not exist.
pub fn remove() -> Result<()> {
    if !stop()? {
        return Ok(());
    }
    manager()?
        .open_service(SERVICE_NAME, ACCESS)?
        .delete()
        .context("cannot delete the service")
}

/// `Running`, `Stopped`, ... or `None` if the service is not installed. Needs no rights.
pub fn state() -> Option<ServiceState> {
    let manager =
        ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).ok()?;
    let service = manager
        .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
        .ok()?;
    service.query_status().ok().map(|s| s.current_state)
}
