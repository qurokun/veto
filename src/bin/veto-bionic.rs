#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(windows, test))]
fn bionic(dir: &std::path::Path, proxy: Option<std::net::SocketAddrV4>) -> std::process::Command {
    let mut cmd = std::process::Command::new(dir.join("Bionic.exe"));
    cmd.current_dir(dir);
    if let Some(addr) = proxy {
        // Bionic uses Node fetch for the catalog and updater. Keep local APIs direct.
        let url = format!("http://{addr}");
        cmd.env("NODE_USE_ENV_PROXY", "1")
            .env("HTTP_PROXY", &url)
            .env("HTTPS_PROXY", &url)
            .env("NO_PROXY", "localhost,127.0.0.1,::1,[::1]");
    }
    cmd
}

#[cfg(windows)]
fn main() {
    use std::{env, path::PathBuf};
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
    use windows_sys::core::w;

    // If Veto is unavailable, preserve normal startup. WFP still enforces any active block.
    let proxy = veto::lifecycle::active_proxy().unwrap_or_default();
    let dir = PathBuf::from(env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA is required"))
        .join(r"Programs\Bionic");
    if let Err(err) = bionic(&dir, proxy).args(env::args_os().skip(1)).spawn() {
        let msg: Vec<u16> = format!("Cannot start Bionic in {}.\n{err}\0", dir.display())
            .encode_utf16()
            .collect();
        unsafe {
            MessageBoxW(std::ptr::null_mut(), msg.as_ptr(), w!("Veto"), MB_ICONERROR);
        }
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The Bionic launcher requires Windows.");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::bionic;
    use std::path::Path;

    #[test]
    fn inactive_leaves_inherited_environment_alone() {
        let dir = Path::new("Programs/Bionic");
        let cmd = bionic(dir, None);
        assert_eq!(cmd.get_program(), dir.join("Bionic.exe"));
        assert_eq!(cmd.get_current_dir(), Some(dir));
        assert_eq!(cmd.get_envs().count(), 0);
    }

    #[test]
    fn active_uses_service_port_and_keeps_local_apis_direct() {
        let cmd = bionic(Path::new("."), Some("127.0.0.1:23456".parse().unwrap()));
        let value = |key: &str| {
            cmd.get_envs()
                .find(|(k, _)| *k == key)
                .and_then(|(_, v)| v?.to_str())
        };
        assert_eq!(value("NODE_USE_ENV_PROXY"), Some("1"));
        assert_eq!(value("HTTP_PROXY"), Some("http://127.0.0.1:23456"));
        assert_eq!(value("HTTPS_PROXY"), value("HTTP_PROXY"));
        assert_eq!(value("NO_PROXY"), Some("localhost,127.0.0.1,::1,[::1]"));
    }
}
