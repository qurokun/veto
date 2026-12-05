# veto

Block domains and their subdomains on Windows.

![Veto above the Windows taskbar, stopped in light mode and blocking with 00:02:24 remaining in dark mode](assets/veto-preview.png)

## Quick start

```powershell
cargo build --release --locked
.\install.ps1
& "$env:ProgramFiles\Veto\veto.exe"
```

Add a domain or URL and select **Start**. Leave the timer at zero to stop anytime, or choose a time lock of 5 minutes to 24 hours.

[Set up the optional taskbar widget](taskbar/README.md) to see the remaining time and open Veto from the shield.

When the time lock ends, you can stop blocking directly from the Windows notification or dismiss it to keep blocking.

Apps that ignore the Windows proxy may lose connectivity while blocking is active.

## Codex Remote shows this PC as offline

While Veto is blocking, Codex Remote can appear offline in the ChatGPT mobile app if its WebSocket tries to connect directly. On the affected PC, enable the Windows system proxy in Codex:

```powershell
codex features enable respect_system_proxy
```

Fully quit and reopen the Codex desktop app, then check the PC's status on your phone. To test WebSocket connectivity separately, run `codex doctor --network-only --summary` while Veto is active.
