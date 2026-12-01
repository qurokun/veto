# veto

Block domains and their subdomains on Windows.

## Quick start

```powershell
cargo build --release --locked
.\install.ps1
& "$env:ProgramFiles\Veto\veto.exe"
```

Add a domain or URL and select **Start**. Leave the timer at zero to stop anytime, or choose a time lock of 5 minutes to 24 hours.

Apps that ignore the Windows proxy may lose connectivity while blocking is active.
