# veto

Block domains and their subdomains on Windows.

## Quick start

```powershell
cargo build --release --locked
.\install.ps1
& "$env:ProgramFiles\Veto\veto.exe"
```

Add a domain or URL and select **Start**. Blocking continues after you close the window. **Lock 1h** disables **Stop** and **Unblock** for one hour.

Apps that ignore the Windows proxy may lose connectivity while blocking is active.
