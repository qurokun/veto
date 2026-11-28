use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

fn command(home: &Path, port: u16) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_veto"));
    cmd.env("VETO_HOME", home)
        .env("VETO_PORT", port.to_string());
    cmd
}
fn cli(home: &Path, port: u16, args: &[&str]) -> Output {
    command(home, port).args(args).output().unwrap()
}
fn success(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct TestProxy {
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for TestProxy {
    fn drop(&mut self) {
        self.shutdown.take();
        self.thread.take().unwrap().join().unwrap();
    }
}
fn start(home: &Path) -> (TestProxy, u16) {
    // Keep ownership of the ephemeral port from allocation through serving.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let std::net::SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
        unreachable!()
    };
    listener.set_nonblocking(true).unwrap();
    let store = veto::policy::Store::open(home).unwrap();
    let (shutdown, stopped) = tokio::sync::oneshot::channel();
    let thread = thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                tokio::select! {
                    result = veto::proxy::serve_bound(listener, addr, store) => result.unwrap(),
                    _ = stopped => {}
                }
            });
    });
    (
        TestProxy {
            shutdown: Some(shutdown),
            thread: Some(thread),
        },
        addr.port(),
    )
}
fn send(port: u16, req: &str) -> (BufReader<TcpStream>, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut peer = BufReader::new(s);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        assert!(peer.read_line(&mut line).unwrap() > 0);
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    (peer, head)
}
#[test]
fn rules_are_atomic_and_persist_across_processes() {
    let dir = TempDir::new().unwrap();
    let home = dir.path();
    thread::scope(|s| {
        for i in 0..8 {
            s.spawn(move || {
                success(cli(home, 12345, &["block", &format!("s{i}.test")]));
            });
        }
    });
    assert_eq!(success(cli(home, 12345, &["list"])).lines().count(), 8);
    success(cli(home, 12345, &["block", "EXAMPLE.COM."]));
    success(cli(home, 12345, &["block", "example.com"]));
    assert_eq!(
        success(cli(home, 12345, &["block", "https://x.com"])).trim(),
        "blocked x.com"
    );
    assert!(
        success(cli(home, 12345, &["list"]))
            .lines()
            .any(|line| line == "x.com")
    );
    success(cli(
        home,
        12345,
        &["unblock", "HTTPS://X.COM:443/café?q=1#top"],
    ));
    assert!(
        !cli(home, 12345, &["unblock", "www.example.com"])
            .status
            .success()
    );
    for bad in [
        "127.0.0.1",
        "[::1]",
        "0x7f000001",
        "ftp://example.com/path",
        "https:///missing-host",
        "https://127.0.0.1/path",
        "a..test",
        "x@example.com",
        "-bad.test",
    ] {
        assert!(!cli(home, 12345, &["block", bad]).status.success(), "{bad}");
    }
    success(cli(home, 12345, &["unblock", "Example.com"]));
    assert_eq!(success(cli(home, 12345, &["list"])).lines().count(), 8);
}

#[test]
fn http_forwarding_and_blocking() {
    let dir = TempDir::new().unwrap();
    let (_proxy, port) = start(dir.path());
    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    let p = origin.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let mut r = BufReader::new(origin.accept().unwrap().0);
        let mut head = String::new();
        loop {
            let mut line = String::new();
            assert!(r.read_line(&mut line).unwrap() > 0);
            head.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        assert!(head.starts_with("POST /demo?q=1 HTTP/1.1"));
        assert!(
            head.to_lowercase()
                .contains(&format!("host: localhost:{p}"))
        );
        assert!(!head.to_lowercase().contains("proxy-authorization"));
        let mut body = [0; 4];
        r.read_exact(&mut body).unwrap();
        assert_eq!(&body, b"data");
        r.get_mut()
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nx-veto-result: blocked\r\n\r\nhello",
            )
            .unwrap();
    });
    let req = format!(
        "POST http://localhost:{p}/demo?q=1 HTTP/1.1\r\nHost: other.test\r\nProxy-Authorization: secret\r\nContent-Length: 4\r\n\r\ndata"
    );
    let (mut peer, head) = send(port, &req);
    assert!(head.contains("200 OK"));
    assert!(!head.contains("x-veto-result"));
    let mut body = [0; 5];
    peer.read_exact(&mut body).unwrap();
    assert_eq!(&body, b"hello");
    server.join().unwrap();
    success(cli(dir.path(), port, &["block", "localhost"]));
    assert!(send(port, &req).1.contains("403 Forbidden"));
    assert!(
        send(
            port,
            "CONNECT 127.0.0.1:443 HTTP/1.1\r\nHost: localhost\r\n\r\n"
        )
        .1
        .contains("400")
    );
}
#[test]
fn connect_tunnel_and_live_revocation() {
    let dir = TempDir::new().unwrap();
    let (_proxy, port) = start(dir.path());
    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    let p = origin.local_addr().unwrap().port();
    let (mut tunnel, head) = send(
        port,
        &format!("CONNECT localhost:{p} HTTP/1.1\r\nHost: localhost:{p}\r\n\r\n"),
    );
    assert!(head.contains("200 OK"), "{head}");
    let mut server = origin.accept().unwrap().0;
    server
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    tunnel.get_mut().write_all(b"ping").unwrap();
    let mut buf = [0; 4];
    server.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"ping");
    server.write_all(b"pong").unwrap();
    tunnel.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"pong");
    success(cli(dir.path(), port, &["block", "localhost"]));
    assert_eq!(tunnel.read(&mut buf).unwrap(), 0);
    assert!(
        success(cli(dir.path(), port, &["check", "a.localhost"])).contains("matched localhost")
    );
    success(cli(dir.path(), port, &["unblock", "localhost"]));
    assert!(
        success(cli(
            dir.path(),
            port,
            &["check", "localhost", &p.to_string()]
        ))
        .contains("ALLOWED")
    );
}
#[test]
fn no_false_success_on_proxy_or_upstream_failure() {
    let dir = TempDir::new().unwrap();
    let (proxy, port) = start(dir.path());
    let p = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    assert!(
        !cli(dir.path(), port, &["check", "localhost", &p.to_string()])
            .status
            .success()
    );
    fs::write(dir.path().join("domains.txt"), "corrupt rule\n").unwrap();
    assert!(
        send(
            port,
            "CONNECT example.test:443 HTTP/1.1\r\nHost: example.test\r\n\r\n"
        )
        .1
        .contains("503")
    );
    fs::write(dir.path().join("domains.txt"), "example.test\n").unwrap();
    drop(proxy);
    assert!(
        !cli(dir.path(), port, &["check", "example.test"])
            .status
            .success()
    );
}

#[tokio::test]
async fn status_detects_proxy_shutdown() {
    let dir = TempDir::new().unwrap();
    let (proxy, port) = start(dir.path());
    let addr = std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port);
    veto::probe::ready(addr).await.unwrap();
    drop(proxy);
    assert!(veto::probe::ready(addr).await.is_err());
    #[cfg(windows)]
    {
        let result = cli(dir.path(), port, &["status"]);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stdout).contains("connecting to the local proxy"));
    }
}

#[cfg(windows)]
#[test]
fn start_on_occupied_port_leaves_owner_running_and_stop_is_repeatable() {
    let dir = TempDir::new().unwrap();
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port();
    let result = cli(dir.path(), port, &["start"]);
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("proxy"),
        "{result:?}"
    );
    assert!(!dir.path().join("background.session").exists());
    for _ in 0..2 {
        success(cli(dir.path(), port, &["stop"]));
    }
    TcpStream::connect(occupied.local_addr().unwrap()).unwrap();
}

#[cfg(windows)]
#[test]
#[ignore = "requires an installed Chromium browser via VETO_TEST_BROWSER"]
fn browser_block_and_unblock() {
    let exe = std::env::var_os("VETO_TEST_BROWSER")
        .expect("set VETO_TEST_BROWSER to chrome.exe or msedge.exe");
    let home = TempDir::new().unwrap();
    let (_proxy, port) = start(home.path());
    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://localhost:{}/page",
        origin.local_addr().unwrap().port()
    );
    let visit = |page: &str, response_header: &str| {
        let profile = TempDir::new().unwrap();
        let output = tempfile::NamedTempFile::new().unwrap();
        let net_log = profile.path().join("veto-netlog.json");
        let mut browser = Running(
            Command::new(&exe)
                .args([
                    "--headless=new",
                    "--disable-gpu",
                    "--disable-background-networking",
                    "--disable-component-update",
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--noerrdialogs",
                    "--proxy-bypass-list=<-loopback>",
                    "--dump-dom",
                ])
                .arg(format!("--user-data-dir={}", profile.path().display()))
                .arg(format!("--log-net-log={}", net_log.display()))
                .arg(format!("--proxy-server=127.0.0.1:{port}"))
                .arg(&url)
                .stdout(output.reopen().unwrap())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let until = Instant::now() + Duration::from_secs(35);
        loop {
            if let Some(status) = browser.0.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                if fs::read_to_string(output.path()).unwrap().contains(page) {
                    return;
                }
                // On Windows the Edge launcher can exit before its browser
                // process, which may have no inherited stdout. In that case
                // wait for the completed network trace and the exact response.
                if let Ok(trace) = fs::read_to_string(&net_log)
                    && trace.trim_end().ends_with('}')
                    && trace.contains(&url)
                    && trace.to_ascii_lowercase().contains(response_header)
                {
                    return;
                }
            }
            assert!(
                Instant::now() < until,
                "browser did not receive {response_header}"
            );
            thread::sleep(Duration::from_millis(100));
        }
    };
    success(cli(home.path(), port, &["block", "localhost"]));
    visit("Blocked by veto", "x-veto-result: blocked");
    origin.set_nonblocking(true).unwrap();
    assert_eq!(
        origin.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    success(cli(home.path(), port, &["unblock", "localhost"]));
    let server = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(35);
        loop {
            match origin.accept() {
                Ok((mut client, _)) => {
                    client.set_nonblocking(false).unwrap();
                    client
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut head = BufReader::new(&mut client);
                    loop {
                        let mut line = String::new();
                        if head.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    client.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nX-Test-Origin: veto-fixture\r\nContent-Length: 18\r\nConnection: close\r\n\r\n<p>origin page</p>").unwrap();
                    return;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < until => {
                    thread::sleep(Duration::from_millis(10))
                }
                Err(e) => panic!("browser did not reach origin: {e}"),
            }
        }
    });
    visit("<p>origin page</p>", "x-test-origin: veto-fixture");
    server.join().unwrap();
}
