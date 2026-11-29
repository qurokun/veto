# veto

Block websites on Windows by domain, including their subdomains. Manage the blocklist in a desktop app or from PowerShell.

## Quick start

If an older version is blocking sites, stop it first. With Rust installed, run these commands in PowerShell from the repository root. Approve the administrator prompt to install the Windows service.

```powershell
cargo build --release --locked
.\install.ps1
& "$env:ProgramFiles\Veto\veto.exe"
```

Add a domain or paste a URL, then select **Start**. For example, `https://example.com/news` blocks the entire domain and its subdomains. Closing the window keeps blocking active. **Stop** restores your previous Windows proxy settings.

Choose **Lock 1h** to start a timed session. You can still add sites. Once the hour ends, you can unblock sites or stop Veto. Blocking continues until you stop it. A Windows administrator can stop the service directly.

## Command line

For a quick check, run this in PowerShell:

```powershell
Set-Location "$env:ProgramFiles\Veto"
.\veto block example.com
.\veto start
.\veto check www.example.com
.\veto stop
.\veto unblock example.com
```

`check` sends a request through the proxy and reports `BLOCKED` with HTTP 403 for a blocked site. Use `.\veto list` to see saved domains, `.\veto status` to verify protection, or `.\veto start --lock 30` to lock for 30 minutes.

The service starts with Windows and reloads the saved session. To update, rebuild and rerun `install.ps1`.

## Network behavior

veto uses a local proxy and Windows Filtering Platform. While blocking is active, apps that ignore the Windows proxy may lose connectivity. Surfshark's standard Windows installation has dedicated VPN exceptions. veto matches hostnames and does not decrypt HTTPS or keep a browsing history.
