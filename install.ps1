# One-line Windows installer for Sub Studio Launcher
# Usage: irm https://raw.githubusercontent.com/subnitrates/sub-studio-launcher/main/install.ps1 | iex

$ErrorActionPreference = "Stop"
$Repo = "subnitrates/sub-studio-launcher"
$InstallDir = Join-Path $env:LOCALAPPDATA "SubStudioLauncher"
$ExePath = Join-Path $InstallDir "SubStudioLauncher.exe"

Write-Host "Fetching latest Sub Studio Launcher release..." -ForegroundColor Cyan
$Release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers @{ "User-Agent" = "SubStudioInstaller" }
$Asset = $Release.assets | Where-Object { $_.name -eq "sub-studio-launcher-win64.exe" } | Select-Object -First 1

if (-not $Asset) {
    throw "Could not find sub-studio-launcher-win64.exe in release $($Release.tag_name)."
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Write-Host "Downloading $($Release.tag_name) to $ExePath..." -ForegroundColor Cyan
Invoke-WebRequest -Uri $Asset.browser_download_url -OutFile $ExePath

# Create Desktop and Start Menu shortcuts
$WshShell = New-Object -ComObject WScript.Shell
$DesktopLnk = Join-Path ([Environment]::GetFolderPath("Desktop")) "Sub Studio Launcher.lnk"
$StartMenuLnk = Join-Path ([Environment]::GetFolderPath("Programs")) "Sub Studio Launcher.lnk"

foreach ($lnkPath in @($DesktopLnk, $StartMenuLnk)) {
    $Shortcut = $WshShell.CreateShortcut($lnkPath)
    $Shortcut.TargetPath = $ExePath
    $Shortcut.WorkingDirectory = $InstallDir
    $Shortcut.Save()
}

Write-Host "Installed Sub Studio Launcher $($Release.tag_name)!" -ForegroundColor Green
Start-Process $ExePath
