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

## Bionic (LM Studio) shows an empty model catalog

Bionic's model catalog and update checks can fail while Veto is blocking.
To enable the proxy for Bionic and its child processes, run these commands as your normal Windows user.

```powershell
cargo build --release --locked --bin veto-bionic
.\install-bionic.ps1
```

The installer backs up the standard Bionic desktop and Start menu shortcuts under
`%LOCALAPPDATA%\Veto\Bionic` and points them to the launcher. It expects Bionic in
`%LOCALAPPDATA%\Programs\Bionic`. Run `.\install-bionic.ps1 -Restore` to restore the shortcuts.

Fully quit Bionic from the system tray and reopen it from either shortcut after
installation and whenever you start or stop blocking. The launcher checks Veto
at startup, sets Node's HTTP and HTTPS proxy only while blocking is active, and
keeps localhost connections direct. Launching Bionic.exe directly skips this setup.

## Codex Remote shows this PC as offline

While Veto is blocking, Codex Remote can appear offline in the ChatGPT mobile app if its WebSocket tries to connect directly. On the affected PC, enable the Windows system proxy in Codex:

```powershell
codex features enable respect_system_proxy
```

Fully quit and reopen the Codex desktop app, then check the PC's status on your phone. To test WebSocket connectivity separately, run `codex doctor --network-only --summary` while Veto is active.
