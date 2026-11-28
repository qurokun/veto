#[cfg(windows)]
pub mod guard;
#[cfg(windows)]
pub mod lifecycle;
pub mod policy;
pub mod probe;
pub mod proxy;
#[cfg(windows)]
pub mod routing;

use anyhow::{Context, Result, ensure};
use std::{
    env,
    net::{Ipv4Addr, SocketAddrV4},
    path::PathBuf,
};

pub fn endpoint() -> Result<SocketAddrV4> {
    let port = env::var("VETO_PORT")
        .unwrap_or_else(|_| "18765".into())
        .parse()
        .context("invalid VETO_PORT")?;
    ensure!(port != 0, "VETO_PORT must be nonzero");
    Ok(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
}

pub fn data_dir() -> Result<PathBuf> {
    Ok(match env::var_os("VETO_HOME") {
        Some(path) => PathBuf::from(path),
        None => {
            PathBuf::from(env::var_os("LOCALAPPDATA").context("set VETO_HOME or LOCALAPPDATA")?)
                .join("veto")
        }
    })
}
