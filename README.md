# Sub Studio Launcher

Fast, lightweight native Rust game launcher for Sub Studio games.

## Install (Windows)

**Option 1 - Standard Installer (Easiest):**
Download and run `SubStudioLauncher-Setup.exe` from the [latest release](https://github.com/subnitrates/sub-studio-launcher/releases/latest). No admin rights required.

**Option 2 - One-Line PowerShell Install:**
```powershell
irm https://raw.githubusercontent.com/subnitrates/sub-studio-launcher/main/install.ps1 | iex
```

## Features
- **One-click Launcher Auto-Update:** Checks GitHub Releases on startup and updates itself in place.
- **Mandatory Game Updates:** Ensures games are up to date before launching.
- **Branch Beta Switcher:** Switch between `main (Stable)` and any branch on a game's GitHub repo.
- **Optional Discord Integration:** Rich Presence while browsing/playing, optional Discord invite link, and CI release webhooks.

## Building Locally
```powershell
cargo run
```
