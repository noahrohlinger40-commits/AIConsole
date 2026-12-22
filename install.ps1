# Installs AIConsole for the current user, with no admin rights:
#   1. copies aiconsole.exe to %LOCALAPPDATA%\Programs\AIConsole
#   2. adds a Start menu shortcut
#   3. registers aiconsole:// links (`aiconsole install`)
# `.\install.ps1 -Uninstall` takes all three away. Your settings in %APPDATA%\AIConsole stay.
#
#   .\install.ps1                      uses aiconsole.exe next to this script
#   .\install.ps1 -Exe C:\x\aiconsole.exe
param(
    [string]$Exe = (Join-Path $PSScriptRoot 'aiconsole.exe'),
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'
$folder   = Join-Path $env:LOCALAPPDATA 'Programs\AIConsole'
$target   = Join-Path $folder 'aiconsole.exe'
$shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\AIConsole.lnk'

if ($Uninstall) {
    # The links first, while the exe is still there to remove them.
    if (Test-Path $target) { & $target uninstall }
    Remove-Item $shortcut -ErrorAction SilentlyContinue
    try {
        Remove-Item $folder -Recurse -Force -ErrorAction Stop
    } catch {
        Write-Warning "Could not remove $folder (is AIConsole still open?). Close it and run again."
        exit 1
    }
    Write-Host 'AIConsole removed. Your settings in %APPDATA%\AIConsole were left alone.'
    exit 0
}

if (-not (Test-Path $Exe)) {
    Write-Error "No aiconsole.exe at $Exe. Build it first, or pass -Exe <path>."
}

New-Item -ItemType Directory -Force $folder | Out-Null
try {
    Copy-Item $Exe $target -Force -ErrorAction Stop
} catch {
    Write-Error "Could not copy over $target (is AIConsole still open?). Close it and run again."
}

$link = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut)
$link.TargetPath = $target
$link.WorkingDirectory = $folder
$link.Description = 'AIConsole'
$link.Save()

& $target install
if ($LASTEXITCODE -ne 0) { Write-Warning 'The aiconsole:// links were not registered.' }
Write-Host "AIConsole installed to $folder. Find it in the Start menu."
