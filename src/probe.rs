use anyhow::{Context, Result, bail, ensure};
use http_body_util::Empty;
use hyper::{Method, Request, body::Bytes};
use hyper_util::rt::TokioIo;
use std::{
    net::{SocketAddr, SocketAddrV4},
    time::Duration,
};
use tokio::{net::TcpStream, time::timeout};

pub async fn via_proxy(addr: SocketAddrV4, target: Option<(&str, u16)>) -> Result<(u16, String)> {
    timeout(Duration::from_secs(12), async {
        let stream = TcpStream::connect(addr)
            .await
            .context("connecting to the local proxy")?;
        let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        let request = match target {
            Some((host, port)) => {
                let authority = format!("{host}:{port}");
                Request::builder()
                    .method(Method::CONNECT)
                    .uri(hyper::http::uri::Authority::from_maybe_shared(
                        authority.clone(),
                    )?)
                    .header("host", authority)
            }
            None => Request::builder()
                .method(Method::OPTIONS)
                .uri("*")
                .header("host", "localhost"),
        }
        .body(Empty::<Bytes>::new())?;
        let res = tx.send_request(request).await?;
        let tag = res
            .headers()
            .get("x-veto-result")
            .context("unexpected proxy response")?
            .to_str()?
            .to_owned();
        Ok((res.status().as_u16(), tag))
    })
    .await
    .context("proxy probe timed out")?
}
pub async fn ready(addr: SocketAddrV4) -> Result<()> {
    let (code, tag) = via_proxy(addr, None).await?;
    ensure!(
        code == 204 && tag == "ready",
        "unexpected proxy health response"
    );
    Ok(())
}
pub async fn direct(target: SocketAddr) -> Result<()> {
    ensure!(
        !target.ip().is_loopback() && !target.ip().is_unspecified(),
        "use a non-loopback probe address"
    );
    #[cfg(windows)]
    return tokio::task::spawn_blocking(move || windows_direct_probe(target)).await?;
    #[cfg(not(windows))]
    match tokio::task::spawn_blocking(move || direct_connect(target, Duration::from_secs(2)))
        .await?
    {
        Err(e) if e.raw_os_error() == Some(10013) => Ok(()),
        Ok(()) => bail!("direct connection to {target} succeeded"),
        Err(e) => bail!("inconclusive direct probe {target}: {e}"),
    }
}

// WFP grants the proxy executable outbound access. Test from a different
// executable so that the CLI probes the same policy as an ordinary application.
#[cfg(windows)]
fn windows_direct_probe(target: SocketAddr) -> Result<()> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
        time::Instant,
    };
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut directory = [0u16; 1024];
    let len =
        unsafe { GetSystemDirectoryW(directory.as_mut_ptr(), directory.len() as u32) } as usize;
    ensure!(
        len > 0 && len < directory.len(),
        "cannot locate Windows PowerShell"
    );
    let exe = std::path::PathBuf::from(String::from_utf16(&directory[..len])?)
        .join(r"WindowsPowerShell\v1.0\powershell.exe");
    let mut probe = Command::new(exe)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("direct_probe.ps1"),
        ])
        .env("VETO_PROBE_IP", target.ip().to_string())
        .env("VETO_PROBE_PORT", target.port().to_string())
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("starting independent Windows TCP probe")?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = probe.try_wait()? {
            return match status.code() {
                Some(10013) => Ok(()),
                Some(0) => bail!("direct connection to {target} succeeded"),
                other => bail!("inconclusive direct probe {target} (code {other:?})"),
            };
        }
        if Instant::now() >= deadline {
            probe.kill()?;
            probe.wait()?;
            bail!("direct probe timed out for {target}");
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[cfg(any(test, not(windows)))]
pub(crate) fn direct_connect(target: SocketAddr, limit: Duration) -> std::io::Result<()> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(
        Domain::for_address(target),
        Type::STREAM,
        Some(Protocol::TCP),
    )?;
    if let SocketAddr::V6(v6) = target
        && v6.ip().to_ipv4_mapped().is_some()
    {
        socket.set_only_v6(false)?;
    }
    socket.connect_timeout(&target.into(), limit)
}

#[cfg(windows)]
pub fn ipv6_target(port: u16) -> Result<SocketAddr> {
    use std::net::{Ipv4Addr, SocketAddrV6};
    use windows_sys::Win32::{NetworkManagement::IpHelper::*, Networking::WinSock::AF_INET6};
    let mut table = std::ptr::null_mut();
    let rc = unsafe { GetIpForwardTable2(AF_INET6, &mut table) };
    if rc != 0 {
        return Err(std::io::Error::from_raw_os_error(rc as i32).into());
    }
    let mut target = SocketAddrV6::new("2001:db8::1".parse().unwrap(), port, 0, 0);
    // On IPv4-only Internet links Windows can report "network unreachable"
    // before WFP sees the connect. Exercise an AF_INET6 dual-stack socket
    // without assuming that an arbitrary on-link neighbor actually exists.
    unsafe {
        let rows = std::slice::from_raw_parts(
            std::ptr::addr_of!((*table).Table).cast::<MIB_IPFORWARD_ROW2>(),
            (*table).NumEntries as usize,
        );
        if !rows.iter().any(|r| r.DestinationPrefix.PrefixLength == 0) {
            target = SocketAddrV6::new(Ipv4Addr::new(192, 0, 2, 1).to_ipv6_mapped(), port, 0, 0);
        }
        FreeMibTable(table.cast());
    }
    Ok(target.into())
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;

    #[test]
    fn independent_probe_reports_a_successful_connection_as_unblocked() -> Result<()> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let err = windows_direct_probe(listener.local_addr()?).unwrap_err();
        assert!(err.to_string().contains("succeeded"), "{err}");
        Ok(())
    }
}
