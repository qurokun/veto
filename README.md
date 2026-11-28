# veto

Block websites on Windows by domain, including their subdomains. Manage the blocklist in a desktop app or from PowerShell.

## Quick start

With the Rust toolchain installed, run these commands from the repository root:

```powershell
cargo build --release --locked
.\target\release\veto.exe
```

Approve the Windows administrator prompt to open the app. Add a domain or paste a URL, then select **Start**. Adding `https://example.com/news` blocks all of `example.com`. Select **Show** to see the list and **Unblock** to remove an entry.

Closing the window leaves blocking active. Select **Stop** to restore your previous Windows proxy settings.

## Command line

From `target\release`, run:

```powershell
.\veto start
.\veto block example.com
.\veto list
.\veto check www.example.com
.\veto unblock example.com
.\veto status
.\veto stop
```

`check` sends a real request through the proxy. A blocked site returns HTTP 403.

## Network behavior

veto uses a local proxy and Windows Filtering Platform. While blocking is active, apps that ignore the Windows proxy may lose connectivity. Surfshark's standard Windows installation has dedicated VPN exceptions. veto matches hostnames and does not decrypt HTTPS or keep a browsing history.
