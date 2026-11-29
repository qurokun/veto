//! Dynamic WFP objects belong to this process. Closing the engine also rolls back
//! any uncommitted transaction. No existing firewall rules are modified.
use anyhow::{Context, Result};
use std::{
    io,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{FWP_E_SUBLAYER_NOT_FOUND, HANDLE},
        NetworkManagement::WindowsFilteringPlatform::*,
        System::Rpc::RPC_C_AUTHN_WINNT,
    },
    core::GUID,
};
mod surfshark;

const KEY: GUID = GUID::from_u128(0x9c90da44_7d34_4fa4_ad95_563e45bbaf03);
fn check(rc: u32) -> Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(rc as i32).into())
    }
}
pub struct Guard(HANDLE);
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            FwpmEngineClose0(self.0);
        }
    }
}
struct AppId(*mut FWP_BYTE_BLOB);
impl AppId {
    fn from_path(path: &Path) -> Result<Self> {
        let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut id = null_mut();
        check(unsafe { FwpmGetAppIdFromFileName0(path.as_ptr(), &mut id) })?;
        Ok(Self(id))
    }
    fn condition(&self) -> FWPM_FILTER_CONDITION0 {
        condition(
            FWPM_CONDITION_ALE_APP_ID,
            FWP_MATCH_EQUAL,
            FWP_BYTE_BLOB_TYPE,
            FWP_CONDITION_VALUE0_0 { byteBlob: self.0 },
        )
    }
}
impl Drop for AppId {
    fn drop(&mut self) {
        unsafe {
            FwpmFreeMemory0((&mut self.0 as *mut *mut FWP_BYTE_BLOB).cast());
        }
    }
}

fn condition(
    field: GUID,
    op: FWP_MATCH_TYPE,
    ty: FWP_DATA_TYPE,
    value: FWP_CONDITION_VALUE0_0,
) -> FWPM_FILTER_CONDITION0 {
    FWPM_FILTER_CONDITION0 {
        fieldKey: field,
        matchType: op,
        conditionValue: FWP_CONDITION_VALUE0 {
            r#type: ty,
            Anonymous: value,
        },
    }
}
fn port(p: u16) -> FWPM_FILTER_CONDITION0 {
    condition(
        FWPM_CONDITION_IP_REMOTE_PORT,
        FWP_MATCH_EQUAL,
        FWP_UINT16,
        FWP_CONDITION_VALUE0_0 { uint16: p },
    )
}
fn protocol(number: u8) -> FWPM_FILTER_CONDITION0 {
    condition(
        FWPM_CONDITION_IP_PROTOCOL,
        FWP_MATCH_EQUAL,
        FWP_UINT8,
        FWP_CONDITION_VALUE0_0 { uint8: number },
    )
}
fn outside_loopback() -> FWPM_FILTER_CONDITION0 {
    condition(
        FWPM_CONDITION_FLAGS,
        FWP_MATCH_FLAGS_NONE_SET,
        FWP_UINT32,
        FWP_CONDITION_VALUE0_0 {
            uint32: FWP_CONDITION_FLAG_IS_LOOPBACK,
        },
    )
}
impl Guard {
    fn open() -> Result<Self> {
        let session = FWPM_SESSION0 {
            flags: FWPM_SESSION_FLAG_DYNAMIC,
            txnWaitTimeoutInMSec: 3000,
            ..Default::default()
        };
        let mut handle = null_mut();
        check(unsafe { FwpmEngineOpen0(null(), RPC_C_AUTHN_WINNT, null(), &session, &mut handle) })
            .context("opening Windows Filtering Platform")?;
        Ok(Self(handle))
    }
    fn begin(&self, key: GUID) -> Result<()> {
        check(unsafe { FwpmTransactionBegin0(self.0, 0) })?;
        let mut label: Vec<_> = "Veto outbound guard\0".encode_utf16().collect();
        let sub = FWPM_SUBLAYER0 {
            subLayerKey: key,
            displayData: FWPM_DISPLAY_DATA0 {
                name: label.as_mut_ptr(),
                description: null_mut(),
            },
            weight: 0x8000,
            ..Default::default()
        };
        check(unsafe { FwpmSubLayerAdd0(self.0, &sub, null_mut()) })
            .context("creating veto sublayer (administrator required; only one guard may run)")
    }
    fn filter(
        &self,
        sub: GUID,
        layer: GUID,
        permit: bool,
        conditions: &mut [FWPM_FILTER_CONDITION0],
    ) -> Result<()> {
        let mut label: Vec<_> = "Veto outbound rule\0".encode_utf16().collect();
        // The explicit weights order exceptions ahead of the catch-all in our
        // own sublayer. Soft permits still respect other providers' blocks.
        let filter = FWPM_FILTER0 {
            subLayerKey: sub,
            layerKey: layer,
            displayData: FWPM_DISPLAY_DATA0 {
                name: label.as_mut_ptr(),
                description: null_mut(),
            },
            weight: FWP_VALUE0 {
                r#type: FWP_UINT8,
                Anonymous: FWP_VALUE0_0 {
                    uint8: if permit { 12 } else { 1 },
                },
            },
            action: FWPM_ACTION0 {
                r#type: if permit {
                    FWP_ACTION_PERMIT
                } else {
                    FWP_ACTION_BLOCK
                },
                ..Default::default()
            },
            numFilterConditions: conditions.len() as u32,
            filterCondition: conditions.as_mut_ptr(),
            ..Default::default()
        };
        check(unsafe { FwpmFilterAdd0(self.0, &filter, null_mut(), null_mut()) })
            .context("adding veto WFP filter")
    }
    fn rules(&self, sub: GUID, proxy: &Path) -> Result<()> {
        let proxy = AppId::from_path(proxy)?;
        let mut system_dir = [0u16; 1024];
        let len = unsafe {
            windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(
                system_dir.as_mut_ptr(),
                system_dir.len() as u32,
            )
        } as usize;
        anyhow::ensure!(
            len > 0 && len < system_dir.len(),
            "cannot locate Windows system directory"
        );
        let services = AppId::from_path(
            &std::path::PathBuf::from(String::from_utf16(&system_dir[..len])?).join("svchost.exe"),
        )?;
        for (layer, dhcp) in [
            (FWPM_LAYER_ALE_AUTH_CONNECT_V4, 67),
            (FWPM_LAYER_ALE_AUTH_CONNECT_V6, 547),
        ] {
            self.filter(sub, layer, true, &mut [proxy.condition()])?;
            for (transport, remote) in [(6, 53), (17, 53), (17, dhcp)] {
                self.filter(
                    sub,
                    layer,
                    true,
                    &mut [services.condition(), protocol(transport), port(remote)],
                )?;
            }
            self.filter(sub, layer, false, &mut [outside_loopback()])?;
        }
        surfshark::add_filters(self, sub)
    }
    pub fn start(proxy: &Path) -> Result<Self> {
        let guard = Self::open()?;
        guard.begin(KEY)?;
        guard.rules(KEY, proxy)?;
        check(unsafe { FwpmTransactionCommit0(guard.0) })?;
        Ok(guard)
    }
    pub fn active() -> Result<bool> {
        let guard = Self::open()?;
        let mut sub = null_mut();
        let rc = unsafe { FwpmSubLayerGetByKey0(guard.0, &KEY, &mut sub) };
        if rc == FWP_E_SUBLAYER_NOT_FOUND as u32 {
            return Ok(false);
        }
        check(rc)?;
        unsafe { FwpmFreeMemory0((&mut sub as *mut *mut FWPM_SUBLAYER0).cast()) };
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::{SocketAddr, TcpListener, TcpStream},
        time::{Duration, Instant},
    };
    #[test]
    #[ignore = "requires a Windows administrator token for scoped WFP filters"]
    fn scoped_wfp_lifecycle() -> Result<()> {
        const TEST_KEY: GUID = GUID::from_u128(0x43fa7a89_5470_4e3f_9220_2d241bb5a11e);
        let exe = std::env::current_exe()?;
        // Validate all production filters in a transaction which never commits.
        {
            let trial = Guard::open()?;
            trial.begin(TEST_KEY)?;
            trial.rules(TEST_KEY, &exe)?;
        }
        let listeners = [
            TcpListener::bind("127.0.0.1:0")?,
            TcpListener::bind("[::1]:0")?,
        ];
        let guard = Guard::open()?;
        guard.begin(TEST_KEY)?;
        let app = AppId::from_path(&exe)?;
        for (listener, layer) in listeners.iter().zip([
            FWPM_LAYER_ALE_AUTH_CONNECT_V4,
            FWPM_LAYER_ALE_AUTH_CONNECT_V6,
        ]) {
            let addr = listener.local_addr()?;
            TcpStream::connect(addr)?;
            guard.filter(
                TEST_KEY,
                layer,
                false,
                &mut [app.condition(), port(addr.port()), outside_loopback()],
            )?;
        }
        // Use non-loopback destinations, as the production
        // policy deliberately exempts loopback. No remote server is required.
        let v4_port = listeners[0].local_addr()?.port();
        let mut v6_target = crate::probe::ipv6_target(listeners[1].local_addr()?.port())?;
        if matches!(v6_target, SocketAddr::V6(v6) if v6.ip().to_ipv4_mapped().is_some()) {
            // Windows classifies this dual-stack connection at the IPv4 layer.
            v6_target.set_port(v4_port);
        }
        let targets = [SocketAddr::from(([192, 0, 2, 1], v4_port)), v6_target];
        let observe = |target| {
            crate::probe::direct_connect(target, Duration::from_millis(250))
                .err()
                .and_then(|e| e.raw_os_error())
        };
        for target in targets {
            assert_ne!(observe(target), Some(10013), "initially denied: {target}");
        }
        check(unsafe { FwpmTransactionCommit0(guard.0) })?;
        let expect_denial = |target, denied| -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let code = observe(target);
                if (code == Some(10013)) == denied {
                    return Ok(());
                }
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "WFP probe {target}: expected denied={denied}, got {code:?}"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        for target in targets {
            expect_denial(target, true)?;
        }
        for listener in &listeners {
            TcpStream::connect(listener.local_addr()?)?;
        }
        drop(guard);
        for target in targets {
            expect_denial(target, false)?;
        }
        for listener in &listeners {
            TcpStream::connect(listener.local_addr()?)?;
        }
        Ok(())
    }
}
