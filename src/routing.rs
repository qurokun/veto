//! Manage the current user's default Windows (WinINet) proxy connection.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    mem::size_of,
    path::Path,
    ptr::null,
};
use windows_sys::Win32::{Foundation::GlobalFree, Networking::WinInet::*};

#[derive(Debug, PartialEq)]
struct Settings {
    flags: u32,
    server: String,
    bypass: String,
}
impl Settings {
    fn veto(addr: &str) -> Self {
        Self {
            flags: PROXY_TYPE_DIRECT | PROXY_TYPE_PROXY,
            server: addr.into(),
            bypass: String::new(),
        }
    }
    fn encode(&self) -> Result<String> {
        ensure!(!self.server.contains('\n'), "invalid Windows proxy string");
        Ok(format!("{}\n{}\n{}", self.flags, self.server, self.bypass))
    }
    fn decode(s: &str) -> Result<Self> {
        let mut fields = s.splitn(3, '\n');
        Ok(Self {
            flags: fields.next().unwrap_or_default().parse()?,
            server: fields.next().context("incomplete proxy backup")?.into(),
            bypass: fields.next().context("incomplete proxy backup")?.into(),
        })
    }
}
fn options() -> [INTERNET_PER_CONN_OPTIONW; 3] {
    [
        INTERNET_PER_CONN_FLAGS,
        INTERNET_PER_CONN_PROXY_SERVER,
        INTERNET_PER_CONN_PROXY_BYPASS,
    ]
    .map(|dw_option| INTERNET_PER_CONN_OPTIONW {
        dwOption: dw_option,
        ..Default::default()
    })
}
fn list(opts: &mut [INTERNET_PER_CONN_OPTIONW]) -> INTERNET_PER_CONN_OPTION_LISTW {
    INTERNET_PER_CONN_OPTION_LISTW {
        dwSize: size_of::<INTERNET_PER_CONN_OPTION_LISTW>() as u32,
        dwOptionCount: opts.len() as u32,
        pOptions: opts.as_mut_ptr(),
        ..Default::default()
    }
}
fn ok(v: i32) -> Result<()> {
    if v == 0 {
        Err(std::io::Error::last_os_error().into())
    } else {
        Ok(())
    }
}
fn read_settings() -> Result<Settings> {
    let mut opts = options();
    // FLAGS_UI preserves the user's auto-detect preference even when WinINet
    // temporarily suppresses auto-detection on the current network.
    opts[0].dwOption = INTERNET_PER_CONN_FLAGS_UI;
    let mut list = list(&mut opts);
    let mut size = list.dwSize;
    ok(unsafe {
        InternetQueryOptionW(
            null(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&mut list as *mut INTERNET_PER_CONN_OPTION_LISTW).cast(),
            &mut size,
        )
    })?;
    unsafe fn take(ptr: *mut u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0;
        unsafe {
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let string = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            GlobalFree(ptr.cast());
            string
        }
    }
    Ok(unsafe {
        Settings {
            flags: opts[0].Value.dwValue,
            server: take(opts[1].Value.pszValue),
            bypass: take(opts[2].Value.pszValue),
        }
    })
}
fn apply(s: &Settings) -> Result<()> {
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let mut server = wide(&s.server);
    let mut bypass = wide(&s.bypass);
    let mut opts = options();
    opts[0].Value.dwValue = s.flags;
    opts[1].Value.pszValue = server.as_mut_ptr();
    opts[2].Value.pszValue = bypass.as_mut_ptr();
    let list = list(&mut opts);
    ok(unsafe {
        InternetSetOptionW(
            null(),
            INTERNET_OPTION_PER_CONNECTION_OPTION,
            (&list as *const INTERNET_PER_CONN_OPTION_LISTW).cast(),
            list.dwSize,
        )
    })?;
    for flag in [INTERNET_OPTION_SETTINGS_CHANGED, INTERNET_OPTION_REFRESH] {
        ok(unsafe { InternetSetOptionW(null(), flag, null(), 0) })?;
    }
    Ok(())
}
pub fn routed(addr: &str) -> Result<bool> {
    Ok(read_settings()? == Settings::veto(addr))
}
pub fn has_backup(dir: &Path) -> Result<bool> {
    Ok(dir.join("proxy-backup.txt").try_exists()?)
}
pub fn set(dir: &Path, addr: &str, enable: bool) -> Result<()> {
    change_route(dir, addr, enable, read_settings, apply)
}
fn change_route(
    dir: &Path,
    addr: &str,
    enable: bool,
    read: impl FnOnce() -> Result<Settings>,
    write: impl FnOnce(&Settings) -> Result<()>,
) -> Result<()> {
    fs::create_dir_all(dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("route.lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let backup = dir.join("proxy-backup.txt");
    let current = read()?;
    let expected = Settings::veto(addr);
    if enable {
        if backup.try_exists()? {
            ensure!(
                current == expected,
                "restore the saved Windows proxy settings first (veto stop)"
            );
            return Ok(());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(tmp, "veto-route {addr}")?;
        tmp.write_all(current.encode()?.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(backup)?;
        write(&expected).context("setting proxy; use veto stop to restore")?;
    } else if backup.try_exists()? {
        let record = fs::read_to_string(&backup)?;
        let (expected, saved) = match record.strip_prefix("veto-route ") {
            Some(record) => {
                let (original_addr, settings) =
                    record.split_once('\n').context("incomplete proxy backup")?;
                (Settings::veto(original_addr), Settings::decode(settings)?)
            }
            None => (expected, Settings::decode(&record)?),
        };
        // Do not overwrite another program's subsequent proxy change.
        if current != saved {
            ensure!(
                current == expected,
                "Windows proxy settings changed independently; backup retained at {}",
                backup.display()
            );
            write(&saved)?;
        }
        fs::remove_file(backup)?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backup_round_trip() {
        let s = Settings {
            flags: 13,
            server: "http=a:80;https=b:443".into(),
            bypass: "<local>;*.example".into(),
        };
        assert_eq!(Settings::decode(&s.encode().unwrap()).unwrap(), s);
    }
    #[test]
    fn saves_prior_settings_and_restores_after_interruption() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let before = "9\n\n*.internal";
        let addr = "127.0.0.1:18765";
        let installed = Settings::veto(addr);
        // Notification can fail after Windows has already applied the settings.
        let failed = change_route(
            dir.path(),
            addr,
            true,
            || Settings::decode(before),
            |s| {
                assert_eq!(s, &installed);
                anyhow::bail!("notification failed")
            },
        );
        assert!(failed.is_err());
        change_route(
            dir.path(),
            addr,
            true,
            || Ok(Settings::veto(addr)),
            |_| panic!("duplicate write"),
        )?;
        let conflict = change_route(
            dir.path(),
            addr,
            false,
            || Ok(Settings::veto("other:80")),
            |_| panic!("overwrote an independent change"),
        );
        assert!(conflict.is_err());
        change_route(
            dir.path(),
            "127.0.0.1:9999",
            false,
            || Ok(installed),
            |restored| {
                assert_eq!(restored.encode()?, before);
                Ok(())
            },
        )?;
        assert!(!dir.path().join("proxy-backup.txt").exists());
        Ok(())
    }
}
