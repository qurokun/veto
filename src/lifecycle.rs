//! Background process control for the current user's veto session.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    net::SocketAddrV4,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    ptr::null,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::Threading::{
        CREATE_NO_WINDOW, CreateEventW, EVENT_MODIFY_STATE, OpenEventW,
        SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForSingleObject,
    },
    UI::{
        Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_HIDE,
    },
};

const RECORD: &str = "background.session";
const WAIT: Duration = Duration::from_secs(15);
mod authorized_guard;
pub use authorized_guard::{AuthorizedGuard, run_guard_host};

fn new_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(format!("{:032x}", u128::from_le_bytes(bytes)))
}
fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}
fn event_name(id: &str, kind: &str) -> Result<Vec<u16>> {
    ensure!(
        id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid background session"
    );
    Ok(wide(OsStr::new(&format!("Local\\veto-{id}-{kind}"))))
}
struct Event(OwnedHandle);
impl Event {
    fn create(id: &str, kind: &str) -> Result<Self> {
        let name = event_name(id, kind)?;
        let h = unsafe { CreateEventW(null(), 1, 0, name.as_ptr()) };
        if h.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let owned = Self(unsafe { OwnedHandle::from_raw_handle(h) });
        ensure!(!existed, "session event already exists");
        Ok(owned)
    }
    fn open(id: &str, kind: &str, modify: bool) -> Result<Option<Self>> {
        let name = event_name(id, kind)?;
        let access = SYNCHRONIZATION_SYNCHRONIZE | if modify { EVENT_MODIFY_STATE } else { 0 };
        let h = unsafe { OpenEventW(access, 0, name.as_ptr()) };
        if h.is_null() {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
                return Ok(None);
            }
            return Err(err.into());
        }
        Ok(Some(Self(unsafe { OwnedHandle::from_raw_handle(h) })))
    }
    fn required(id: &str, kind: &str, modify: bool) -> Result<Self> {
        Self::open(id, kind, modify)?.context("background session ended")
    }
    fn set(&self) -> Result<()> {
        if unsafe { SetEvent(self.0.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(())
    }
    fn set_now(&self) -> Result<bool> {
        signaled(&self.0)
    }
}
fn signaled(h: &impl AsRawHandle) -> Result<bool> {
    match unsafe { WaitForSingleObject(h.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error().into()),
    }
}
fn until(mut predicate: impl FnMut() -> Result<bool>, action: &str) -> Result<()> {
    let deadline = Instant::now() + WAIT;
    while !predicate()? {
        ensure!(Instant::now() < deadline, "timed out {action}");
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

struct Session {
    id: String,
    addr: SocketAddrV4,
}
impl Session {
    fn read(dir: &Path) -> Result<Option<Self>> {
        let data = match fs::read_to_string(dir.join(RECORD)) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let (id, addr) = data
            .trim()
            .split_once(' ')
            .context("invalid background session file")?;
        event_name(id, "stop")?;
        Ok(Some(Self {
            id: id.into(),
            addr: addr.parse()?,
        }))
    }
    fn save(&self, dir: &Path) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(tmp, "{} {}", self.id, self.addr)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(dir.join(RECORD))?;
        Ok(())
    }
    fn ready(&self, kind: &str) -> Result<bool> {
        match Event::open(&self.id, kind, false)? {
            Some(e) => e.set_now(),
            None => Ok(false),
        }
    }
}
fn lock(dir: &Path) -> Result<File> {
    fs::create_dir_all(dir)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("lifecycle.lock"))?;
    until(
        || match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => Ok(true),
            Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(false),
            Err(e) => Err(e.into()),
        },
        "waiting for another start or stop operation",
    )?;
    Ok(file)
}
// The elevated process only installs its own executable's WFP policy. All
// per-user files and WinINet settings are managed by the original caller.
fn launch_elevated(id: &str) -> Result<OwnedHandle> {
    let cli = wide(std::env::current_exe()?.as_os_str());
    let args = wide(OsStr::new(&format!("__guard {id}")));
    let verb = wide(OsStr::new("runas"));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: verb.as_ptr(),
        lpFile: cli.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(io::Error::last_os_error())
            .context("starting guard (Windows administrator approval required)");
    }
    ensure!(
        !info.hProcess.is_null(),
        "Windows did not return a guard process handle"
    );
    Ok(unsafe { OwnedHandle::from_raw_handle(info.hProcess) })
}
fn wait_ready(event: &Event, process: &impl AsRawHandle, label: &str) -> Result<()> {
    until(
        || {
            ensure!(
                !signaled(process)?,
                "{label} exited before startup completed"
            );
            event.set_now()
        },
        label,
    )
}
fn end(session: &Session, dir: &Path, route: &impl Fn(&str, bool) -> Result<()>) -> Result<()> {
    if let Some(stop) = Event::open(&session.id, "stop", true)? {
        stop.set()?;
    }
    // Both workers keep the stop event alive until their resources are released.
    until(
        || Ok(Event::open(&session.id, "stop", false)?.is_none()),
        "waiting for workers to stop",
    )?;
    route(&session.addr.to_string(), false)
        .context("restoring Windows proxy settings (retry veto stop)")?;
    fs::remove_file(dir.join(RECORD))?;
    Ok(())
}
pub fn stop() -> Result<()> {
    let dir = crate::data_dir()?;
    let _lock = lock(&dir)?;
    if let Some(s) = Session::read(&dir)? {
        end(&s, &dir, &|a, on| crate::routing::set(&dir, a, on))?;
    } else if crate::routing::has_backup(&dir)? {
        crate::routing::set(&dir, &crate::endpoint()?.to_string(), false)?;
    }
    Ok(())
}
pub fn start() -> Result<()> {
    start_with_progress(|id| AuthorizedGuard::authorize()?.activate(id), |_| {})
}
fn start_with_progress(
    activate: impl FnOnce(&str) -> Result<OwnedHandle>,
    progress: impl Fn(&'static str),
) -> Result<()> {
    let dir = crate::data_dir()?;
    let addr = crate::endpoint()?;
    let spawn_proxy = |id: &str| -> Result<OwnedHandle> {
        progress("Starting proxy…");
        let child = Command::new(std::env::current_exe()?)
            .args(["__proxy", id])
            .env("VETO_HOME", &dir)
            .env("VETO_PORT", addr.port().to_string())
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("launching veto proxy")?;
        Ok(child.into())
    };
    start_with(
        &dir,
        addr,
        spawn_proxy,
        |id| {
            progress("Starting guard…");
            activate(id)
        },
        |a, on| {
            progress(if on {
                "Applying settings…"
            } else {
                "Restoring settings…"
            });
            crate::routing::set(&dir, a, on)
        },
        crate::routing::routed,
    )
}
fn start_with(
    dir: &Path,
    addr: SocketAddrV4,
    proxy: impl FnOnce(&str) -> Result<OwnedHandle>,
    guard: impl FnOnce(&str) -> Result<OwnedHandle>,
    route: impl Fn(&str, bool) -> Result<()>,
    routed: impl Fn(&str) -> Result<bool>,
) -> Result<()> {
    let _lock = lock(dir)?;
    if let Some(old) = Session::read(dir)? {
        if old.ready("proxy")? && old.ready("guard")? {
            ensure!(
                old.addr == addr,
                "already running at {}; use veto stop before changing port",
                old.addr
            );
            ensure!(
                routed(&addr.to_string())?,
                "Windows proxy settings changed; use veto stop to recover"
            );
            return Ok(());
        }
        end(&old, dir, &route)?;
    }
    ensure!(
        !crate::routing::has_backup(dir)?,
        "Select Stop to restore the saved proxy settings before starting again."
    );
    let s = Session {
        id: new_id()?,
        addr,
    };
    let stop = Event::create(&s.id, "stop")?;
    let proxy_ready = Event::create(&s.id, "proxy")?;
    let guard_ready = Event::create(&s.id, "guard")?;
    s.save(dir)?;
    let result = (|| -> Result<()> {
        let child = proxy(&s.id)?;
        wait_ready(&proxy_ready, &child, "proxy (check the port and rules)")?;
        let elevated = guard(&s.id)?;
        wait_ready(&guard_ready, &elevated, "guard startup")?;
        ensure!(!signaled(&child)?, "proxy exited during guard startup");
        route(&addr.to_string(), true)?;
        ensure!(
            routed(&addr.to_string())? && !signaled(&elevated)? && !signaled(&child)?,
            "startup could not be verified"
        );
        Ok(())
    })();
    if result.is_err() {
        stop.set()?;
    }
    drop((stop, proxy_ready, guard_ready));
    if let Err(e) = result {
        end(&s, dir, &route).with_context(|| format!("startup failed ({e:#}); rollback failed"))?;
        return Err(e);
    }
    Ok(())
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Stopped,
    Running,
    Incomplete,
}
pub fn guard_active() -> Result<bool> {
    if let Some(s) = Session::read(&crate::data_dir()?)?
        && s.ready("guard")?
    {
        return Ok(true);
    }
    crate::guard::Guard::active()
}
pub fn state() -> Result<State> {
    let dir = crate::data_dir()?;
    let Some(s) = Session::read(&dir)? else {
        return Ok(if crate::routing::has_backup(&dir)? {
            State::Incomplete
        } else {
            State::Stopped
        });
    };
    Ok(
        if s.ready("proxy")? && s.ready("guard")? && crate::routing::routed(&s.addr.to_string())? {
            State::Running
        } else {
            State::Incomplete
        },
    )
}
pub async fn proxy_worker(id: &str) -> Result<()> {
    proxy_worker_at(id, crate::endpoint()?, &crate::data_dir()?).await
}
async fn proxy_worker_at(id: &str, addr: SocketAddrV4, dir: &Path) -> Result<()> {
    let stop = Event::required(id, "stop", false)?;
    let ready = Event::required(id, "proxy", true)?;
    ensure!(!stop.set_now()?, "startup cancelled");
    let store = crate::policy::Store::open(dir)?;
    store.read()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    ready.set()?;
    let shutdown = async {
        loop {
            if stop.set_now()? {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    };
    tokio::select! {r=crate::proxy::serve_bound(listener,addr,store)=>r,r=shutdown=>r}
}
fn guard_worker(id: &str) -> Result<()> {
    let stop = Event::required(id, "stop", false)?;
    let ready = Event::required(id, "guard", true)?;
    ensure!(
        !stop.set_now()? && Event::required(id, "proxy", false)?.set_now()?,
        "managed proxy unavailable"
    );
    let _guard = crate::guard::Guard::start(&std::env::current_exe()?)?;
    ready.set()?;
    while !stop.set_now()? && Event::open(id, "proxy", false)?.is_some() {
        thread::sleep(Duration::from_millis(150));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    fn worker(id: &str, name: &'static str) -> Result<OwnedHandle> {
        let stop = Event::required(id, "stop", false)?;
        let ready = Event::required(id, name, true)?;
        Ok(thread::spawn(move || {
            ready.set().unwrap();
            while !stop.set_now().unwrap() {
                thread::sleep(Duration::from_millis(5))
            }
        })
        .into())
    }
    #[test]
    fn managed_session_start_repeat_and_stop() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let routed = Cell::new(false);
        let route = |_: &str, on| {
            routed.set(on);
            Ok(())
        };
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let addr = SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port);
        let rt = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        };
        start_with(
            dir.path(),
            addr,
            |id| {
                let id = id.to_owned();
                let dir = dir.path().to_owned();
                Ok(
                    thread::spawn(move || rt().block_on(proxy_worker_at(&id, addr, &dir)).unwrap())
                        .into(),
                )
            },
            |id| worker(id, "guard"),
            route,
            |_| Ok(routed.get()),
        )?;
        start_with(
            dir.path(),
            addr,
            |_| panic!("duplicate proxy"),
            |_| panic!("duplicate guard"),
            route,
            |_| Ok(routed.get()),
        )?;
        let session = Session::read(dir.path())?.unwrap();
        assert!(session.ready("guard")? && session.ready("proxy")? && routed.get());
        rt().block_on(crate::probe::ready(addr))?;
        crate::policy::Store::open(dir.path())?.update("example.test", true)?;
        assert_eq!(
            rt().block_on(crate::probe::via_proxy(addr, Some(("example.test", 443))))?,
            (403, "blocked".into())
        );
        end(&session, dir.path(), &route)?;
        assert!(rt().block_on(crate::probe::ready(addr)).is_err());
        assert!(!session.ready("proxy")? && !session.ready("guard")? && !routed.get());
        assert!(Session::read(dir.path())?.is_none());
        Ok(())
    }
    #[test]
    fn cancelled_elevation_rolls_back_owned_proxy() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let id = std::cell::RefCell::new(String::new());
        let err = start_with(
            dir.path(),
            "127.0.0.1:18765".parse()?,
            |token| {
                id.replace(token.to_owned());
                worker(token, "proxy")
            },
            |_| anyhow::bail!("UAC cancelled"),
            |_, on| {
                assert!(!on);
                Ok(())
            },
            |_| Ok(false),
        )
        .unwrap_err();
        assert!(err.to_string().contains("UAC cancelled"));
        assert!(
            Event::open(&id.borrow(), "stop", false)?.is_none()
                && Session::read(dir.path())?.is_none()
        );
        Ok(())
    }
}
