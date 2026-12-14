//! The interactive client owns WinINet settings; only the service owns WFP.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    net::SocketAddrV4,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    ptr::null,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_PIPE_BUSY, ERROR_SERVICE_DOES_NOT_EXIST},
        Storage::FileSystem::SECURITY_IDENTIFICATION,
        System::{Pipes::GetNamedPipeServerProcessId, Services::*},
    },
    core::w,
};
mod host;
mod notification;
pub use host::dispatch;
pub(super) const PIPE: &str = r"\\.\pipe\veto.control.v1";
const LIMIT: usize = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
enum Command {
    Import(BTreeSet<String>),
    List,
    Update { host: String, block: bool },
    Start { port: u16, minutes: u32 },
    Stop,
    Status,
}
#[derive(Serialize, Deserialize, Debug)]
enum Reply {
    ImportRequired,
    Rules(BTreeSet<String>),
    Updated(String),
    Ok,
    Status {
        port: Option<u16>,
        locked_minutes: u64,
        #[serde(default)]
        locked_seconds: Option<u64>,
    },
    Error(String),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Stopped,
    Running,
    Locked(u64),
    Incomplete,
}

/// Verify the peer before sending the user's blocklist to a local pipe.
fn service_pid() -> Result<Option<u32>> {
    struct Handle(SC_HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                CloseServiceHandle(self.0);
            }
        }
    }
    let manager = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) };
    ensure!(
        !manager.is_null(),
        "opening service manager: {}",
        io::Error::last_os_error()
    );
    let manager = Handle(manager);
    let handle = unsafe { OpenServiceW(manager.0, w!("Veto"), SERVICE_QUERY_STATUS) };
    if handle.is_null() {
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) {
            return Ok(None);
        }
        return Err(e.into());
    }
    let handle = Handle(handle);
    let mut status = SERVICE_STATUS_PROCESS::default();
    let mut needed = 0;
    if unsafe {
        QueryServiceStatusEx(
            handle.0,
            SC_STATUS_PROCESS_INFO,
            (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
            size_of_val(&status) as u32,
            &mut needed,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(
        status.dwCurrentState == SERVICE_RUNNING && status.dwProcessId != 0,
        "Veto service is not ready. Start the Veto Windows service and retry."
    );
    Ok(Some(status.dwProcessId))
}
fn exchange(pid: u32, cmd: &Command) -> Result<Reply> {
    exchange_at(PIPE, pid, cmd)
}
fn exchange_at(path: &str, pid: u32, cmd: &Command) -> Result<Reply> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut pipe = loop {
        match OpenOptions::new()
            .access_mode(0x00100003)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(path)
        {
            Ok(f) => break f,
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(e) => return Err(e).context("connecting to Veto service"),
        }
    };
    let mut peer = 0;
    ensure!(
        unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut peer) } != 0 && peer == pid,
        "unexpected Veto service peer"
    );
    let data = serde_json::to_vec(cmd)?;
    ensure!(data.len() <= LIMIT, "request too large");
    pipe.write_all(&(data.len() as u32).to_le_bytes())?;
    pipe.write_all(&data)?;
    let mut size = [0u8; 4];
    pipe.read_exact(&mut size)?;
    let size = u32::from_le_bytes(size) as usize;
    ensure!(size <= LIMIT, "service response too large");
    let mut data = vec![0; size];
    pipe.read_exact(&mut data)?;
    match serde_json::from_slice(&data)? {
        Reply::Error(e) => bail!("{e}"),
        reply => Ok(reply),
    }
}
fn request(pid: u32, cmd: &Command) -> Result<Reply> {
    let reply = exchange(pid, cmd)?;
    if matches!(reply, Reply::ImportRequired) {
        let rules = crate::policy::Store::open(&crate::data_dir()?)?.read()?;
        exchange(pid, &Command::Import(rules))?;
        return exchange(pid, cmd);
    }
    Ok(reply)
}
// Custom data directories are isolated offline profiles, including CLI test fixtures.
fn profile_service() -> Result<Option<u32>> {
    if std::env::var_os("VETO_HOME").is_some() {
        return Ok(None);
    }
    service_pid()
}
pub fn rules() -> Result<BTreeSet<String>> {
    if let Some(pid) = profile_service()? {
        if let Reply::Rules(r) = request(pid, &Command::List)? {
            return Ok(r);
        }
        bail!("invalid service response");
    }
    crate::policy::Store::open(&crate::data_dir()?)?.read()
}
pub fn update(name: &str, block: bool) -> Result<String> {
    if let Some(pid) = profile_service()? {
        if let Reply::Updated(host) = request(
            pid,
            &Command::Update {
                host: name.into(),
                block,
            },
        )? {
            return Ok(host);
        }
        bail!("invalid service response");
    }
    crate::policy::Store::open(&crate::data_dir()?)?.update(name, block)
}
fn status(pid: u32) -> Result<(Option<u16>, u64, Option<u64>)> {
    if let Reply::Status {
        port,
        locked_minutes,
        locked_seconds,
    } = request(pid, &Command::Status)?
    {
        return Ok((port, locked_minutes, locked_seconds));
    }
    bail!("invalid service status")
}
fn endpoint(port: u16) -> SocketAddrV4 {
    SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port)
}
/// Use the running service's port, which may differ from this process's VETO_PORT.
pub fn active_proxy() -> Result<Option<SocketAddrV4>> {
    Ok(match profile_service()? {
        Some(pid) => status(pid)?.0.map(endpoint),
        None => None,
    })
}
pub fn guard_active() -> Result<bool> {
    Ok(active_proxy()?.is_some())
}
pub fn state() -> Result<State> {
    Ok(state_with_lock_seconds()?.0)
}
/// Older services only report whole minutes for a timed session.
pub fn state_with_lock_seconds() -> Result<(State, Option<u64>)> {
    let dir = crate::data_dir()?;
    if let Some(pid) = profile_service()?
        && let (Some(port), mins, seconds) = status(pid)?
    {
        if !crate::routing::routed(&endpoint(port).to_string())? {
            return Ok((State::Incomplete, None));
        }
        return Ok(if mins > 0 {
            (State::Locked(mins), seconds)
        } else {
            (State::Running, None)
        });
    }
    Ok(if crate::routing::has_backup(&dir)? {
        (State::Incomplete, None)
    } else {
        (State::Stopped, None)
    })
}
fn lock_client() -> Result<fs::File> {
    let dir = crate::data_dir()?;
    fs::create_dir_all(&dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("lifecycle.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    Ok(lock)
}
pub fn start(minutes: u32) -> Result<()> {
    let _lock = lock_client()?;
    let dir = crate::data_dir()?;
    ensure!(
        !dir.join("background.session").exists(),
        "Stop the previous version before starting the service edition."
    );
    let addr = crate::endpoint()?;
    let pid = profile_service()?
        .context("Install the Veto proxy service with install.ps1 and use the default profile.")?;
    let (active, ..) = status(pid)?;
    ensure!(
        active.is_none_or(|port| port == addr.port()),
        "stop the active port before changing ports"
    );
    if active.is_none() || minutes > 0 {
        notification::forget_action(&dir)?;
    }
    // Bind and verify ownership of the port before routing browser traffic to it.
    let activate = |minutes| {
        request(
            pid,
            &Command::Start {
                port: addr.port(),
                minutes,
            },
        )
    };
    activate(0)?;
    if let Err(error) = crate::routing::set(&dir, &addr.to_string(), true) {
        if active.is_none() {
            request(pid, &Command::Stop)?;
            crate::routing::set(&dir, &addr.to_string(), false)?;
        }
        return Err(error);
    }
    if minutes > 0 {
        activate(minutes).context("Protection is active; could not confirm the time lock")?;
        // Starting again can extend a lock, but cannot shorten the service's deadline.
        let (_, remaining_minutes, remaining_seconds) =
            status(pid).context("Time lock is active; could not read its notification deadline")?;
        if remaining_minutes > 0 {
            notification::schedule(&dir, remaining_seconds.unwrap_or(remaining_minutes * 60))
                .context("Time lock is active; Windows could not schedule its notification")?;
        }
    }
    Ok(())
}
pub fn stop() -> Result<()> {
    let _lock = lock_client()?;
    stop_locked()
}

pub fn stop_from_notification(uri: &str) -> Result<()> {
    let _lock = lock_client()?;
    if notification::matches_action(&crate::data_dir()?, uri)? && state()? == State::Running {
        stop_locked()?;
    }
    Ok(())
}

fn stop_locked() -> Result<()> {
    let dir = crate::data_dir()?;
    let mut addr = crate::endpoint()?;
    if let Some(pid) = profile_service()? {
        if let (Some(port), ..) = status(pid)? {
            addr = endpoint(port);
        }
        request(pid, &Command::Stop)?;
    }
    crate::routing::set(&dir, &addr.to_string(), false)?;
    notification::forget_action(&dir)
}
