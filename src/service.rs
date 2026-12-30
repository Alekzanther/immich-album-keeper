//! Installing, removing and running as a Windows service.
use crate::Options;
use anyhow::{Context, Result, bail};
use immich_album_keeper::{keeper::{Keeper, Stop}, store::Store};
use std::{
    ffi::{OsStr, OsString},
    fs,
    path::PathBuf,
    process::Command,
    sync::{OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows_service::{
    define_windows_service,
    service::{
        Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept, ServiceErrorControl,
        ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState,
        ServiceStatus, ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
    service_manager::{ServiceManager, ServiceManagerAccess},
};

const NAME: &str = "ImmichAlbumKeeper";
const DISPLAY_NAME: &str = "Immich Album Keeper";
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SERVICE_DOES_NOT_EXIST: i32 = 1060;

static OPTIONS: OnceLock<Options> = OnceLock::new();

/// In Program Files, which only administrators can write to: the service has high rights.
fn install_dir() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("ProgramFiles").context("ProgramFiles is not set")?).join(DISPLAY_NAME))
}

fn code(e: &windows_service::Error) -> Option<i32> {
    match e {
        windows_service::Error::Winapi(io) => io.raw_os_error(),
        _ => None,
    }
}

/// None if we are not administrator.
fn manager() -> Result<Option<ServiceManager>> {
    match ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE) {
        Ok(m) => Ok(Some(m)),
        Err(e) if code(&e) == Some(ERROR_ACCESS_DENIED) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Starts this program again as administrator (Windows asks the user) and waits for it.
fn elevate(args: &[&OsStr]) -> Result<()> {
    // The values travel as environment variables, so no path can break the quoting.
    let mut line = OsString::new();
    for a in args {
        line.push("\"");
        line.push(a);
        line.push("\" ");
    }
    let done = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg("$ErrorActionPreference='Stop'; $p = Start-Process -FilePath $env:KEEPER_EXE -ArgumentList $env:KEEPER_ARGS -Verb RunAs -Wait -PassThru; exit $p.ExitCode")
        .env("KEEPER_EXE", std::env::current_exe()?)
        .env("KEEPER_ARGS", line)
        .status()?;
    if !done.success() {
        bail!("it needs to run as administrator, and that was refused or failed");
    }
    Ok(())
}

fn open(m: &ServiceManager, access: ServiceAccess) -> Result<Option<Service>> {
    match m.open_service(NAME, access) {
        Ok(s) => Ok(Some(s)),
        Err(e) if code(&e) == Some(ERROR_SERVICE_DOES_NOT_EXIST) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn stop_and_wait(s: &Service) -> Result<()> {
    if s.query_status()?.current_state != ServiceState::Stopped {
        let _ = s.stop();
    }
    let start = Instant::now();
    while s.query_status()?.current_state != ServiceState::Stopped {
        if start.elapsed() > Duration::from_secs(40) {
            bail!("the running service did not stop");
        }
        thread::sleep(Duration::from_millis(300));
    }
    Ok(())
}

pub fn install(o: &Options) -> Result<()> {
    let interval = o.interval.to_string();
    let Some(m) = manager()? else {
        println!("Windows will now ask for permission to install.");
        let args = ["install", "--yes", "--pause", "--interval-secs", &interval, "--config"].map(OsStr::new);
        return elevate(&[&args[..], &[o.config.as_os_str()]].concat());
    };
    immich_album_keeper::config::load(&o.config)?;
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::START | ServiceAccess::STOP | ServiceAccess::CHANGE_CONFIG;
    let existing = open(&m, access)?;
    if let Some(s) = &existing {
        stop_and_wait(s)?;
    }

    let dir = install_dir()?;
    fs::create_dir_all(&dir)?;
    let (from, to) = (std::env::current_exe()?, dir.join("immich-album-keeper.exe"));
    if from.canonicalize()? != to.canonicalize().unwrap_or_default() {
        copy_with_retry(&from, &to)?;
    }

    // Read it first: a mistake in it should be seen here, not in the service's log.
    let details = crate::new_details()?;
    if immich_album_keeper::details::load(&details)?.is_some() && details.parent() != Some(&dir) {
        fs::create_dir_all(dir.join("data"))?;
        fs::copy(&details, dir.join("data").join(immich_album_keeper::details::FILE))?;
    }

    let info = ServiceInfo {
        name: NAME.into(),
        display_name: DISPLAY_NAME.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: to,
        launch_arguments: ["service", "--interval-secs", &interval, "--config"]
            .map(OsString::from)
            .into_iter()
            .chain([o.config.clone().into_os_string()])
            .collect(),
        dependencies: vec![],
        account_name: None,
        account_password: None,
    };
    let s = match existing {
        Some(s) => {
            s.change_config(&info)?;
            s
        }
        None => m.create_service(&info, access)?,
    };
    s.set_description("Gives every photo folder its own Immich album and keeps them matching.")?;
    let restart = |secs| ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(secs) };
    s.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86400)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![restart(60), restart(300), restart(900)]),
    })?;
    s.start::<&str>(&[])?;
    println!("Installed and started. It starts with Windows from now on.\nLog: {}", dir.join("data").join("keeper.log").display());
    Ok(())
}

/// Windows can hold the old exe for a moment after the service stopped.
fn copy_with_retry(from: &PathBuf, to: &PathBuf) -> Result<()> {
    for _ in 0..20 {
        if fs::copy(from, to).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(500));
    }
    fs::copy(from, to).with_context(|| format!("cannot write {}", to.display()))?;
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let Some(m) = manager()? else {
        return elevate(&["uninstall", "--pause"].map(OsStr::new));
    };
    let Some(s) = open(&m, ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE)? else {
        println!("The service is not installed.");
        return Ok(());
    };
    stop_and_wait(&s)?;
    s.delete()?;
    println!("Service removed. Albums and photos in Immich are untouched.");
    println!("You can delete the folder {}.", install_dir()?.display());
    Ok(())
}

pub fn status() -> Result<()> {
    let m = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    match open(&m, ServiceAccess::QUERY_STATUS)? {
        Some(s) => println!("Service: {:?}", s.query_status()?.current_state),
        None => println!("Service: not installed"),
    }
    let log = install_dir()?.join("data").join("keeper.log");
    if let Ok(text) = fs::read_to_string(&log) {
        let lines: Vec<_> = text.lines().collect();
        println!("\n{}", lines[lines.len().saturating_sub(15)..].join("\n"));
    }
    Ok(())
}

define_windows_service!(ffi_service_main, service_main);

pub fn start(o: Options) -> Result<()> {
    let _ = OPTIONS.set(o);
    service_dispatcher::start(NAME, ffi_service_main).context("this command is only for Windows itself")?;
    Ok(())
}

fn service_main(_: Vec<OsString>) {
    // Nobody sees stderr of a service; an error exit makes Windows restart us.
    if serve().is_err() {
        std::process::exit(1);
    }
}

fn serve() -> Result<()> {
    let o = OPTIONS.get().context("no options")?;
    let stop = Stop::default();
    let on_control = {
        let stop = stop.clone();
        move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                stop.set();
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };
    let handle = service_control_handler::register(NAME, on_control)?;
    let report = |state, accept, wait| {
        handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::from_secs(wait),
            process_id: None,
        })
    };
    report(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN, 0)?;

    let store = Store::open(&o.data, false)?;
    let mut keeper = Keeper::new(o.config.clone(), store);
    let panic_log = o.data.clone();
    std::panic::set_hook(Box::new(move |p| {
        if let Ok(s) = Store::open(&panic_log, false) {
            s.log(&format!("CRASHED: {p}"));
        }
    }));

    let (tx, rx) = mpsc::channel();
    let worker_stop = stop.clone();
    let interval = Duration::from_secs(o.interval);
    thread::spawn(move || {
        keeper.run(interval, &worker_stop);
        let _ = tx.send(());
    });
    while !stop.wait(Duration::from_secs(3600)) {}
    report(ServiceState::StopPending, ServiceControlAccept::empty(), 20)?;
    // A request to Immich may be in progress. The saved state survives being cut off.
    let _ = rx.recv_timeout(Duration::from_secs(15));
    report(ServiceState::Stopped, ServiceControlAccept::empty(), 0)?;
    Ok(())
}
