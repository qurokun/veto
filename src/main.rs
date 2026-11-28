use anyhow::{Context, Result, bail, ensure};
#[cfg(windows)]
mod ui;
use veto::{
    policy::{Store, domain, matched},
    probe,
};
const HELP: &str = "veto start | stop             Start or stop the managed proxy and guard
veto | veto ui                Open the GPUI management window
veto block DOMAIN_OR_URL | unblock DOMAIN_OR_URL | list
veto check DOMAIN [PORT]      Compare the saved rule to a real proxy CONNECT
veto status [IP:PORT]         Check proxy, Windows routing, WFP and direct TCP
";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    #[cfg(windows)]
    if matches!(args.as_slice(), [] | ["ui"]) {
        unsafe { windows_sys::Win32::System::Console::FreeConsole() };
        let guard = match veto::lifecycle::AuthorizedGuard::authorize() {
            Ok(guard) => guard,
            Err(error) => {
                use windows_sys::Win32::{
                    Foundation::ERROR_CANCELLED,
                    UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW},
                };
                if error
                    .downcast_ref::<std::io::Error>()
                    .and_then(|e| e.raw_os_error())
                    != Some(ERROR_CANCELLED as i32)
                {
                    let message: Vec<u16> = format!("Could not open veto.\n{error:#}\0")
                        .encode_utf16()
                        .collect();
                    unsafe {
                        MessageBoxW(
                            std::ptr::null_mut(),
                            message.as_ptr(),
                            windows_sys::core::w!("veto"),
                            MB_ICONERROR,
                        )
                    };
                }
                return Err(error);
            }
        };
        ui::run(guard);
        return Ok(());
    }
    run_command(&args)
}

#[tokio::main]
async fn run_command(args: &[&str]) -> Result<()> {
    let store = || Store::open(&veto::data_dir()?);
    match args {
        ["--version" | "-V"] => println!("veto {}", env!("CARGO_PKG_VERSION")),
        [] | ["--help" | "-h" | "help"] => println!("{HELP}"),
        #[cfg(windows)]
        ["start"] => {
            veto::lifecycle::start()?;
            println!("veto is running in the background");
        }
        #[cfg(windows)]
        ["stop"] => {
            veto::lifecycle::stop()?;
            println!("managed session stopped");
        }
        #[cfg(windows)]
        ["__guard", id] => veto::lifecycle::run_guard_host(id)?,
        #[cfg(windows)]
        ["__proxy", id] => veto::lifecycle::proxy_worker(id).await?,
        [cmd @ ("block" | "unblock"), name] => {
            let host = store()?.update(name, *cmd == "block")?;
            println!(
                "{} {host}",
                if *cmd == "block" {
                    "blocked"
                } else {
                    "unblocked"
                }
            );
        }
        ["list"] => {
            for rule in store()?.read()? {
                println!("{rule}")
            }
        }
        ["check", name] | ["check", name, _] => {
            let host = domain(name)?;
            let port = args.get(2).unwrap_or(&"443").parse::<u16>()?;
            ensure!(port > 0, "invalid port");
            let rules = store()?.read()?;
            let rule = matched(&rules, &host);
            let (code, tag) = probe::via_proxy(veto::endpoint()?, Some((&host, port))).await?;
            match (rule, code, tag.as_str()) {
                (Some(r), 403, "blocked") => {
                    println!("BLOCKED {host}:{port} (matched {r}; proxy returned 403)")
                }
                (None, 200, "connected") => {
                    println!("ALLOWED {host}:{port} (upstream TCP connected via proxy)")
                }
                _ => bail!(
                    "verification failed for {host}:{port}: saved rule {rule:?}, proxy returned {code} {tag}"
                ),
            }
        }
        #[cfg(windows)]
        ["status"] | ["status", _] => {
            use std::net::SocketAddr;
            let addr = veto::endpoint()?;
            let targets = if let Some(target) = args.get(1) {
                vec![target.parse::<SocketAddr>()?]
            } else {
                vec!["192.0.2.1:443".parse()?, veto::probe::ipv6_target(443)?]
            };
            let mut all = true;
            let mut report = |label: &str, result: Result<()>| match result {
                Ok(()) => println!("{label}: OK"),
                Err(e) => {
                    println!("{label}: {e:#}");
                    all = false;
                }
            };
            report("proxy", probe::ready(addr).await);
            report(
                "Windows proxy",
                veto::routing::routed(&addr.to_string()).and_then(|on| {
                    ensure!(on, "not routed to {addr}");
                    Ok(())
                }),
            );
            let active = veto::lifecycle::guard_active();
            let run_probe = matches!(&active, Ok(true));
            report(
                "WFP guard",
                active
                    .context("query failed (try an administrator terminal)")
                    .and_then(|on| {
                        ensure!(on, "inactive");
                        Ok(())
                    }),
            );
            if run_probe {
                for target in targets {
                    if let SocketAddr::V6(v6) = target
                        && v6.ip().to_ipv4_mapped().is_some()
                    {
                        println!(
                            "IPv6 socket uses an IPv4-mapped target; native IPv6 path is unverified."
                        );
                    }
                    report(
                        &format!("direct TCP denied {target}"),
                        probe::direct(target).await,
                    );
                }
            } else {
                println!("direct TCP: unverified");
            }
            ensure!(all, "full enforcement was not verified");
        }
        _ => bail!("{HELP}"),
    }
    Ok(())
}
