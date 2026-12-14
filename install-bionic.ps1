[CmdletBinding()]
param([switch]$Restore)

$ErrorActionPreference = 'Stop'
$app = Join-Path $env:LOCALAPPDATA 'Programs\Bionic\Bionic.exe'
$dir = Join-Path $env:LOCALAPPDATA 'Veto\Bionic'
$launcher = Join-Path $dir 'veto-bionic.exe'
$source = Join-Path $PSScriptRoot 'target\release\veto-bionic.exe'
if (-not (Test-Path -LiteralPath $app -PathType Leaf)) {
    throw "Bionic not found at $app"
}
if (-not $Restore) {
    if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
        throw 'Run cargo build --release --locked --bin veto-bionic first.'
    }
    $null = New-Item -ItemType Directory -Path $dir -Force
    Copy-Item -LiteralPath $source -Destination $launcher -Force
}

$shell = New-Object -ComObject WScript.Shell
$matched = 0
foreach ($folder in 'DesktopDirectory', 'Programs') {
    $path = Join-Path ([Environment]::GetFolderPath($folder)) 'Bionic.lnk'
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { continue }
    $link = $shell.CreateShortcut($path)
    # Leave custom shortcuts and command lines untouched.
    if ($link.Arguments -or $link.TargetPath -notin @($app, $launcher)) { continue }
    $matched++
    $backup = Join-Path $dir "$folder.original.lnk"
    if ($Restore) {
        if ($link.TargetPath -eq $launcher) {
            Copy-Item -LiteralPath $backup -Destination $path -Force
        }
        $expected = $app
    } else {
        if ($link.TargetPath -eq $app) {
            Copy-Item -LiteralPath $path -Destination $backup -Force
            $link.TargetPath = $launcher
            $link.IconLocation = "$app,0"
            $link.Save()
        }
        $expected = $launcher
    }
    if ($shell.CreateShortcut($path).TargetPath -ne $expected) {
        throw "Could not verify $path"
    }
    Write-Output "$path -> $expected"
}
if (-not $matched) { throw 'No standard Bionic shortcuts found.' }
