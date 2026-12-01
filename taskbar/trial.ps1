$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$trial = Join-Path $root 'target\taskbar-trial'
$app = Join-Path $trial 'TrafficMonitor'
if (Get-Process TrafficMonitor -ErrorAction SilentlyContinue) {
    throw 'Exit the running TrafficMonitor before starting the trial.'
}
$null = New-Item $trial -ItemType Directory -Force
function Get-TrialFile($name, $url, $sha256) {
    $file = Join-Path $trial $name
    if (!(Test-Path -LiteralPath $file)) { Invoke-WebRequest $url -OutFile $file }
    if ((Get-FileHash -LiteralPath $file).Hash -ne $sha256) { throw "Unexpected checksum for $name." }
    return $file
}
$project = 'https://github.com/zhongyang219/TrafficMonitor'
$null = Get-TrialFile 'PluginInterface.h' 'https://raw.githubusercontent.com/zhongyang219/TrafficMonitor/V1.86/include/PluginInterface.h' '1760D2CDF15DA70A567BFF367E79E470A8EE6AB33084C19A0E61A50153958F9B'
$archive = Get-TrialFile 'TrafficMonitor_V1.86_x64_Lite.zip' "$project/releases/download/V1.86/TrafficMonitor_V1.86_x64_Lite.zip" 'D9774A64268F952B5CB88A1EEAD399F863F7D4AB64E945F19C096FED89CC1145'
Expand-Archive -LiteralPath $archive -DestinationPath $trial -Force
Push-Location $root
try {
    cargo build --locked --release -p veto -p veto-taskbar
    if ($LASTEXITCODE) { throw 'Veto build failed.' }
} finally { Pop-Location }
$plugins = Join-Path $app 'plugins'
$null = New-Item $plugins -ItemType Directory -Force
Copy-Item -LiteralPath (Join-Path $root 'target\release\veto_taskbar.dll') -Destination $plugins -Force
Copy-Item -LiteralPath (Join-Path $root 'target\release\veto.exe') -Destination $app -Force
Set-Content -LiteralPath (Join-Path $app 'global_cfg.ini') -Encoding ascii -Value @'
[config]
portable_mode=1
'@
Set-Content -LiteralPath (Join-Path $app 'config.ini') -Encoding ascii -Value @'
[general]
check_update_when_start=0
[other]
no_multistart_warning=1
[config]
show_notify_icon=0
hide_main_window=1
show_task_bar_wnd=1
[task_bar]
tbar_display_item=0
plugin_display_item=veto.status
task_bar_wnd_on_left=0
horizontal_arrange=1
item_space=0
auto_adapt_light_theme=1
auto_set_background_color=1
disable_d2d=1
show_tool_tip=0
avoid_overlap_with_widgets=0
'@
# Keep the portable host's daily traffic counters out of the trial.
foreach ($name in 'history_traffic.dat', 'history_traffic.dat.bak') {
    $history = [IO.FileInfo]::new((Join-Path $app $name))
    if ($history.Exists -and $history.Length -eq 0 -and $history.IsReadOnly) { continue }
    [IO.File]::WriteAllBytes($history.FullName, [byte[]]@())
    $history.IsReadOnly = $true
}
Start-Process -FilePath (Join-Path $app 'TrafficMonitor.exe') -WorkingDirectory $app -WindowStyle Hidden
