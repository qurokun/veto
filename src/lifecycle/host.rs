use super::{Command, LIMIT, PIPE, Reply};
use crate::{
    guard::Guard,
    policy::{Store, domain},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    ffi::c_void,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpListener,
        windows::named_pipe::{NamedPipeServer, ServerOptions},
    },
};
use windows_sys::{
    Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            SECURITY_ATTRIBUTES,
        },
        System::Services::*,
    },
    core::w,
};

static STOP: AtomicBool = AtomicBool::new(false);

pub fn dispatch() -> Result<()> {
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: w!("Veto").cast_mut(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
unsafe extern "system" fn control(code: u32, _: u32, _: *mut c_void, _: *mut c_void) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => STOP.store(true, Ordering::Release),
        SERVICE_CONTROL_INTERROGATE => (),
        _ => return 120,
    }
    0
}
unsafe extern "system" fn service_main(_: u32, _: *mut *mut u16) {
    let handle = unsafe { RegisterServiceCtrlHandlerExW(w!("Veto"), Some(control), null()) };
    if handle.is_null() {
        return;
    }
    let report = |state, code| {
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: if state == SERVICE_RUNNING {
                SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
            } else {
                0
            },
            dwWin32ExitCode: code,
            dwWaitHint: if state == SERVICE_START_PENDING {
                15000
            } else {
                0
            },
            ..Default::default()
        };
        unsafe { SetServiceStatus(handle, &status) };
    };
    report(SERVICE_START_PENDING, 0);
    let result = (|| -> Result<()> {
        let sid = std::env::args().nth(2).context("missing service owner")?;
        let dir = std::env::current_exe()?
            .parent()
            .context("missing install directory")?
            .join("data");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            let mut pipe = control_pipe(PIPE, &sid)?;
            let mut host = Host::load(dir).await?;
            report(SERVICE_RUNNING, 0);
            while !STOP.load(Ordering::Acquire) {
                if let Some(active) = &host.active {
                    ensure!(active.task.as_ref().is_some_and(|task| !task.is_finished()), "proxy stopped unexpectedly");
                }
                tokio::select! {
                    result = pipe.connect() => {
                        result?;
                        // Bound a stalled client. A disconnection is local to this request.
                        let _ = tokio::time::timeout(Duration::from_secs(10), serve_request(&mut host, &mut pipe)).await;
                        pipe.disconnect()?;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
            Ok(())
        })
    })();
    report(SERVICE_STOPPED, if result.is_ok() { 0 } else { 1064 });
}
fn control_pipe(path: &str, sid: &str) -> Result<NamedPipeServer> {
    ensure!(
        sid.starts_with("S-1-") && sid[4..].bytes().all(|b| b.is_ascii_digit() || b == b'-'),
        "invalid service owner"
    );
    // The owner can exchange messages but cannot create another pipe instance.
    let acl: Vec<_> = format!("D:P(A;;GA;;;SY)(A;;0x12019b;;;{sid})S:(ML;;NW;;;ME)\0")
        .encode_utf16()
        .collect();
    let mut descriptor = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let mut attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let result = unsafe {
        ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                path,
                (&mut attrs as *mut SECURITY_ATTRIBUTES).cast(),
            )
    };
    unsafe { LocalFree(descriptor) };
    Ok(result?)
}
async fn serve_request(host: &mut Host, pipe: &mut NamedPipeServer) -> Result<()> {
    let length = pipe.read_u32_le().await? as usize;
    ensure!(length <= LIMIT, "request too large");
    let mut buf = vec![0; length];
    pipe.read_exact(&mut buf).await?;
    let reply = match serde_json::from_slice(&buf) {
        Ok(command) => host
            .handle(command)
            .await
            .unwrap_or_else(|e| Reply::Error(format!("{e:#}"))),
        Err(e) => Reply::Error(e.to_string()),
    };
    let mut data = serde_json::to_vec(&reply)?;
    if data.len() > LIMIT {
        data = serde_json::to_vec(&Reply::Error("response too large".into()))?;
    }
    pipe.write_u32_le(data.len() as u32).await?;
    pipe.write_all(&data).await?;
    // DisconnectNamedPipe discards unread output. Let the client close first.
    let _ = pipe.read_u8().await;
    Ok(())
}
#[derive(Clone, Copy, Serialize, Deserialize, Default)]
struct Session {
    port: Option<u16>,
    until: u64,
}
impl Session {
    fn minutes(self, now: u64) -> u64 {
        self.until.saturating_sub(now).div_ceil(60)
    }
    fn start(self, port: u16, minutes: u32, now: u64) -> Result<Self> {
        ensure!(
            port > 0 && self.port.is_none_or(|p| p == port),
            "invalid or conflicting proxy port"
        );
        Ok(Self {
            port: Some(port),
            until: self.until.max(if minutes == 0 {
                0
            } else {
                now + 60 * u64::from(minutes)
            }),
        })
    }
    fn allow_release(self, now: u64) -> Result<()> {
        ensure!(
            self.minutes(now) == 0,
            "Locked for {} more minute(s).",
            self.minutes(now)
        );
        Ok(())
    }
}
struct Active {
    task: Option<std::thread::JoinHandle<Result<()>>>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    _guard: Guard,
}
impl Drop for Active {
    fn drop(&mut self) {
        self.shutdown.take();
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}
struct Host {
    dir: PathBuf,
    store: Store,
    session: Session,
    active: Option<Active>,
    initialized: bool,
}
fn persist(path: &Path, data: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("missing directory")?)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
impl Host {
    async fn load(dir: PathBuf) -> Result<Self> {
        let store = Store::open(&dir)?;
        let session: Session = match fs::read(dir.join("session.json")) {
            Ok(buf) => serde_json::from_slice(&buf)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Session::default(),
            Err(e) => return Err(e.into()),
        };
        let initialized = dir.join("initialized").try_exists()?;
        let mut host = Self {
            dir,
            store,
            active: None,
            session,
            initialized,
        };
        if let Some(port) = session.port {
            host.active = Some(host.activate(port).await?);
        }
        Ok(host)
    }
    async fn activate(&self, port: u16) -> Result<Active> {
        let addr = super::endpoint(port);
        self.store.read()?;
        let listener = TcpListener::bind(addr)
            .await
            .context("binding local proxy")?;
        let guard = Guard::start(&std::env::current_exe()?)?;
        let socket = listener.into_std()?;
        let store = self.store.clone();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (shutdown, stopped) = tokio::sync::oneshot::channel();
        // Dropping this runtime also closes all accepted connections and rule watchers.
        let task = std::thread::Builder::new()
            .name("veto-proxy".into())
            .spawn(move || {
                rt.block_on(async move {
let listener=TcpListener::from_std(socket)?;
tokio::select! {result=crate::proxy::serve_bound(listener,addr,store)=>result,_=stopped=>Ok(())}
})
            })?;
        Ok(Active {
            task: Some(task),
            shutdown: Some(shutdown),
            _guard: guard,
        })
    }
    fn save(&mut self, session: Session) -> Result<()> {
        persist(
            &self.dir.join("session.json"),
            &serde_json::to_vec(&session)?,
        )?;
        self.session = session;
        Ok(())
    }
    async fn handle(&mut self, cmd: Command) -> Result<Reply> {
        if let Command::Import(rules) = cmd {
            if !self.initialized {
                let mut data = String::new();
                for r in rules {
                    data.push_str(&domain(&r)?);
                    data.push('\n');
                }
                persist(&self.dir.join("domains.txt"), data.as_bytes())?;
                persist(&self.dir.join("initialized"), b"1")?;
                self.initialized = true;
            }
            return Ok(Reply::Ok);
        }
        if !self.initialized {
            return Ok(Reply::ImportRequired);
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        Ok(match cmd {
            Command::Import(_) => unreachable!(),
            Command::Status => Reply::Status {
                port: self.session.port,
                locked_minutes: self.session.minutes(now),
                locked_seconds: Some(self.session.until.saturating_sub(now)),
            },
            Command::List => Reply::Rules(self.store.read()?),
            Command::Update { host, block } => {
                if !block {
                    self.session.allow_release(now)?;
                }
                Reply::Updated(self.store.update(&host, block)?)
            }
            Command::Start { port, minutes } => {
                let next = self.session.start(port, minutes, now)?;
                let new = if self.active.is_none() {
                    Some(self.activate(port).await?)
                } else {
                    None
                };
                self.save(next)?;
                if new.is_some() {
                    self.active = new;
                }
                Reply::Ok
            }
            Command::Stop => {
                self.session.allow_release(now)?;
                self.save(Session::default())?;
                self.active.take();
                Reply::Ok
            }
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn occupied_proxy_port_leaves_service_idle() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = Host::load(dir.path().into()).await?;
        host.handle(Command::Import(Default::default())).await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let error = host
            .handle(Command::Start { port, minutes: 1 })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("binding local proxy"));
        assert!(host.active.is_none());
        assert!(Host::load(dir.path().into()).await?.session.port.is_none());
        Ok(())
    }
    #[tokio::test]
    async fn control_pipe_import_and_locked_operations() -> Result<()> {
        use std::collections::BTreeSet;
        let dir = tempfile::tempdir()?;
        let pid = std::process::id();
        let path = format!(r"\\.\pipe\veto.test.{pid}");
        let mut pipe = control_pipe(&path, "S-1-5-11")?;
        let mut host = Host::load(dir.path().into()).await?;
        let client = tokio::task::spawn_blocking(move || -> Result<()> {
            let call = |cmd| super::super::exchange_at(&path, pid, &cmd);
            assert!(matches!(call(Command::List)?, Reply::ImportRequired));
            call(Command::Import(BTreeSet::from(["example.test".into()])))?;
            call(Command::Import(BTreeSet::new()))?;
            assert!(matches!(
                call(Command::Status)?,
                Reply::Status { locked_minutes, locked_seconds: Some(s), .. }
                    if s > 0 && s.div_ceil(60) == locked_minutes
            ));
            call(Command::Update {
                host: "another.test".into(),
                block: true,
            })?;
            assert!(
                call(Command::Stop)
                    .unwrap_err()
                    .to_string()
                    .contains("Locked")
            );
            assert!(
                call(Command::Update {
                    host: "example.test".into(),
                    block: false
                })
                .is_err()
            );
            assert!(matches!(call(Command::List)?, Reply::Rules(rules) if rules.len() == 2));
            Ok(())
        });
        host.session.until = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 600;
        for _ in 0..8 {
            tokio::time::timeout(Duration::from_secs(12), pipe.connect()).await??;
            serve_request(&mut host, &mut pipe).await?;
            pipe.disconnect()?;
        }
        client.await??;
        let reopened = Host::load(dir.path().into()).await?;
        assert!(reopened.initialized);
        assert_eq!(reopened.store.read()?.len(), 2);
        Ok(())
    }
    #[test]
    fn zero_duration_session_can_stop_immediately() -> Result<()> {
        let session = Session::default().start(18765, 0, 100)?;
        assert_eq!(session.port, Some(18765));
        assert_eq!(session.minutes(100), 0);
        session.allow_release(100)
    }
    #[test]
    fn restart_preserves_deadline_and_start_cannot_shorten_it() -> Result<()> {
        let s = Session::default().start(18765, 1, 100)?;
        let s: Session = serde_json::from_slice(&serde_json::to_vec(&s)?)?;
        let s = s.start(18765, 0, 120)?;
        assert!(s.allow_release(159).is_err());
        s.allow_release(160)?;
        assert!(s.start(18766, 0, 120).is_err());
        Ok(())
    }
}
