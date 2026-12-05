use super::{AppId, Guard, condition, port, protocol};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::{
    Win32::{
        Foundation::{LocalFree, MAX_PATH},
        NetworkManagement::WindowsFilteringPlatform::*,
        Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        },
        UI::Shell::{CSIDL_PROGRAM_FILES, SHGFP_TYPE_CURRENT, SHGetFolderPathW},
    },
    core::{GUID, w},
};

fn install_dir() -> Result<PathBuf> {
    // Resolve the machine's Program Files location, independent of the caller's environment.
    let mut path = [0u16; MAX_PATH as usize];
    let hr = unsafe {
        SHGetFolderPathW(
            null_mut(),
            CSIDL_PROGRAM_FILES as i32,
            null_mut(),
            SHGFP_TYPE_CURRENT as u32,
            path.as_mut_ptr(),
        )
    };
    ensure!(hr == 0, "locating Program Files: HRESULT {hr:#x}");
    let end = path
        .iter()
        .position(|c| *c == 0)
        .context("invalid Program Files path")?;
    Ok(PathBuf::from(OsString::from_wide(&path[..end])).join("Surfshark"))
}

struct SystemAccount(FWP_BYTE_BLOB);
impl SystemAccount {
    fn new() -> Result<Self> {
        let mut ptr = null_mut();
        let mut size = 0;
        // Grant FWP_ACTRL_MATCH_FILTER only to LocalSystem.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                w!("D:(A;;0x1;;;SY)"),
                SDDL_REVISION_1,
                &mut ptr,
                &mut size,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Self(FWP_BYTE_BLOB {
            size,
            data: ptr.cast(),
        }))
    }
    fn condition(&mut self) -> FWPM_FILTER_CONDITION0 {
        condition(
            FWPM_CONDITION_ALE_USER_ID,
            FWP_MATCH_EQUAL,
            FWP_SECURITY_DESCRIPTOR_TYPE,
            FWP_CONDITION_VALUE0_0 { sd: &mut self.0 },
        )
    }
}
impl Drop for SystemAccount {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0.data.cast());
        }
    }
}

fn installed_id(dir: &Path, relative: &str) -> Result<Option<AppId>> {
    let path = dir.join(relative);
    if !path.try_exists()? {
        return Ok(None);
    }
    Ok(Some(AppId::from_path(&path)?))
}

pub(super) fn add_filters(guard: &Guard, sub: GUID) -> Result<()> {
    let dir = install_dir()?;
    if !dir.join("Surfshark.Service.exe").try_exists()? {
        return Ok(());
    }
    let layers = [
        FWPM_LAYER_ALE_AUTH_CONNECT_V4,
        FWPM_LAYER_ALE_AUTH_CONNECT_V6,
    ];
    if let Some(ui) = installed_id(&dir, "Surfshark.exe")? {
        for layer in layers {
            // Surfshark 7 checks these six ports from its UI to select
            // protocols and locations. Keep its existing TCP 7474 access too.
            for (transport, remote) in [
                (6, 1443),
                (6, 443),
                (6, 80),
                (6, 17000),
                (17, 51820),
                (17, 1194),
                (6, 7474),
            ] {
                guard.filter(
                    sub,
                    layer,
                    true,
                    &mut [ui.condition(), protocol(transport), port(remote)],
                )?;
            }
        }
    }
    let mut system = SystemAccount::new()?;
    for filename in [
        "Surfshark.Service.exe",
        "Surfshark.WireguardService.exe",
        r"Resources\x64\openvpn.exe",
        r"Resources\arm64\openvpn.exe",
    ] {
        if let Some(app) = installed_id(&dir, filename)? {
            for layer in layers {
                for transport in [6, 17] {
                    guard.filter(
                        sub,
                        layer,
                        true,
                        &mut [app.condition(), system.condition(), protocol(transport)],
                    )?;
                }
            }
        }
    }
    Ok(())
}
