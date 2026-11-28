use super::{Event, guard_worker, launch_elevated, new_id, signaled, until, wait_ready, wide};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::null,
};
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_OUTBOUND, SECURITY_ANONYMOUS,
    },
    System::{
        Pipes::{CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_REJECT_REMOTE_CLIENTS},
        Threading::GetProcessId,
    },
};

fn pipe_name(id: &str) -> Result<String> {
    ensure!(
        id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid control session"
    );
    Ok(format!(r"\\.\pipe\veto-control-{id}"))
}

// The UI keeps its original Windows account. Only the process that owns the
// WFP filters is elevated, and it accepts fixed-size session IDs only.
pub struct AuthorizedGuard {
    pipe: File,
    process: OwnedHandle,
}

impl AuthorizedGuard {
    pub fn authorize() -> Result<Self> {
        let (send, recv) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(Self::connect(launch_elevated));
        });
        recv.recv_timeout(std::time::Duration::from_secs(90))
            .context("Windows administrator approval timed out.")?
    }

    pub fn start(&self, progress: impl Fn(&'static str)) -> Result<()> {
        super::start_with_progress(|id| self.activate(id), progress)
    }

    fn connect(launch: impl FnOnce(&str) -> Result<OwnedHandle>) -> Result<Self> {
        let id = new_id()?;
        let name = wide(OsStr::new(&pipe_name(&id)?));
        let raw = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                256,
                0,
                0,
                null(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        let pipe = unsafe { File::from_raw_handle(raw) };
        let ready = Event::create(&id, "control-ready")?;
        let process = launch(&id)?;
        wait_ready(&ready, &process, "waiting for administrator approval")?;
        let mut pid = 0;
        ensure!(
            unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) } != 0
                && pid != 0
                && pid == unsafe { GetProcessId(process.as_raw_handle()) },
            "unexpected guard process"
        );
        Ok(Self { pipe, process })
    }

    pub(super) fn activate(&self, id: &str) -> Result<OwnedHandle> {
        ensure!(
            !signaled(&self.process)?,
            "The guard has exited. Reopen veto and try again."
        );
        let failed = Event::create(id, "guard-failed")?;
        let ready = Event::required(id, "guard", false)?;
        (&self.pipe).write_all(id.as_bytes())?;
        until(
            || {
                ensure!(
                    !signaled(&self.process)? && !failed.set_now()?,
                    "The guard could not start."
                );
                ready.set_now()
            },
            "waiting for the guard to start",
        )?;
        Ok(self.process.try_clone()?)
    }
}

pub fn run_guard_host(id: &str) -> Result<()> {
    serve(id, guard_worker)
}

fn serve(id: &str, run_guard: impl Fn(&str) -> Result<()>) -> Result<()> {
    // Anonymous SQOS prevents the pipe server from impersonating this process.
    let mut pipe = OpenOptions::new()
        .read(true)
        .security_qos_flags(SECURITY_ANONYMOUS)
        .open(pipe_name(id)?)?;
    Event::required(id, "control-ready", true)?.set()?;
    loop {
        let mut token = [0u8; 32];
        if let Err(error) = pipe.read_exact(&mut token) {
            if matches!(
                error.kind(),
                io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
            ) {
                return Ok(());
            }
            return Err(error.into());
        }
        let session = std::str::from_utf8(&token)?;
        // Hold the failure event until we have finished starting/stopping. A
        // request whose controller already timed out is safe to discard.
        let Some(failed) = Event::open(session, "guard-failed", true)? else {
            continue;
        };
        if run_guard(session).is_err() {
            failed.set().context("reporting guard failure")?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        process::{Command, Stdio},
        thread,
        time::Duration,
    };

    fn serve_fixture(id: &str) -> Result<()> {
        serve(id, |session| {
            let stop = Event::required(session, "stop", false)?;
            let ready = Event::required(session, "guard", true)?;
            ready.set()?;
            while !stop.set_now()? {
                thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        })
    }

    #[test]
    fn authorize_once_then_start_twice_and_close_while_active() -> Result<()> {
        if let Ok(id) = std::env::var("VETO_TEST_UI_PIPE") {
            return serve_fixture(&id);
        }
        let ui = AuthorizedGuard::connect(|id| {
            Ok(Command::new(std::env::current_exe()?)
                .args(["--exact", "lifecycle::authorized_guard::tests::authorize_once_then_start_twice_and_close_while_active"])
                .env("VETO_TEST_UI_PIPE", id)
                .stdout(Stdio::null())
                .spawn()?
                .into())
        })?;
        let invalid = new_id()?;
        let _not_ready = Event::create(&invalid, "guard")?;
        assert!(ui.activate(&invalid).is_err());
        let first = new_id()?;
        let first_stop = Event::create(&first, "stop")?;
        let _first_ready = Event::create(&first, "guard")?;
        ui.activate(&first)?;
        first_stop.set()?;
        let next = new_id()?;
        let next_stop = Event::create(&next, "stop")?;
        let _next_ready = Event::create(&next, "guard")?;
        let worker = ui.activate(&next)?;
        drop(ui);
        assert!(!signaled(&worker)?);
        next_stop.set()?;
        until(|| signaled(&worker), "waiting for standby worker to exit")
    }
}
