[CmdletBinding()]
param([string]$OwnerSid)

$ErrorActionPreference = 'Stop'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $OwnerSid) { $OwnerSid = $identity.User.Value }
$null = [Security.Principal.SecurityIdentifier]::new($OwnerSid)
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    if (Test-Path -LiteralPath (Join-Path $env:LOCALAPPDATA 'veto\background.session')) {
        throw 'Stop the previous version of veto before installing.'
    }
    $arguments = '-NoProfile -ExecutionPolicy Bypass -File "{0}" -OwnerSid {1}' -f $PSCommandPath, $OwnerSid
    $installer = Start-Process powershell.exe -ArgumentList $arguments -Verb RunAs -WindowStyle Hidden -Wait -PassThru
    if ($installer.ExitCode -ne 0) { throw "Veto installation failed (exit $($installer.ExitCode)). Run install.ps1 in an administrator terminal for details." }
    return
}

$source = Join-Path $PSScriptRoot 'target\release\veto.exe'
if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw 'Build veto with cargo build --release --locked first.' }
$root = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Veto'
$exe = Join-Path $root 'veto.exe'
$image = '"{0}" __service {1}' -f $exe, $OwnerSid
$registered = Get-CimInstance Win32_Service -Filter "Name='Veto'"
if ($registered -and $registered.PathName -ne $image) { throw 'An existing Veto service has a different path or owner.' }
if ((Test-Path -LiteralPath $root) -and -not $registered) { throw "The destination already exists: $root" }
if (-not (Test-Path -LiteralPath $root)) { $null = New-Item -ItemType Directory -Path $root }
if ($registered -and (Get-FileHash -LiteralPath $source).Hash -eq (Get-FileHash -LiteralPath $exe).Hash) {
    Start-Service Veto
    return
}
if ($registered) { Stop-Service Veto }
$stage = Join-Path $root 'veto.new'
try {
    Copy-Item -LiteralPath $source -Destination $stage
    if ($registered) { [IO.File]::Replace($stage, $exe, (Join-Path $root 'veto.previous')) }
    else { [IO.File]::Move($stage, $exe) }
    $data = Join-Path $root 'data'
    if (-not (Test-Path -LiteralPath $data)) {
        $null = New-Item -ItemType Directory -Path $data
    }
    & icacls.exe $data /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
    if ($LASTEXITCODE) { throw 'Could not protect service data.' }
    if (-not $registered) {
        $null = New-Service -Name Veto -DisplayName 'Veto' -BinaryPathName $image -StartupType Automatic -DependsOn BFE
    }
    & sc.exe failure Veto reset= 86400 actions= restart/5000/restart/15000/restart/60000 | Out-Null
    if ($LASTEXITCODE) { throw 'Could not configure service recovery.' }
    & sc.exe failureflag Veto 1 | Out-Null
    if ($LASTEXITCODE) { throw 'Could not configure failure recovery.' }
    Start-Service Veto
} catch {
    $previous = Join-Path $root 'veto.previous'
    if ($registered -and (Test-Path -LiteralPath $previous)) {
        Copy-Item -LiteralPath $previous -Destination $exe -Force
        Remove-Item -LiteralPath $previous
        Start-Service Veto
    }
    throw
}
$previous = Join-Path $root 'veto.previous'
if (Test-Path -LiteralPath $previous) { Remove-Item -LiteralPath $previous }
Write-Output "Installed Veto for $OwnerSid in $root."
