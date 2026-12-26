# Sub Studio Launcher

Lightweight, fast native Rust game launcher for all Sub Studio games. Built with `eframe` / `egui` (zero webview, small single executable).

## Features
- **One-click Launcher Auto-Update:** Checks `subnitrates/sub-studio-launcher` GitHub Releases on launch, verifies SHA256, swaps the binary, and relaunches automatically.
- **Mandatory Game Updates:** Checks each game's public GitHub repo on launch and before play; Play is locked until the installed build matches the latest release for the selected branch.
- **Branch-Based Beta Channels:** Select `main (Stable)` or any existing branch on a game's GitHub repo to test beta builds (`branch-<name>` prereleases).
- **File Integrity & Management:** Custom install folder, SHA256 verify/repair, open install folder, and clean uninstall.
- **Discord Integration:**
  - Optional Discord Rich Presence (shows browsing status and active game with elapsed timer).
  - Optional Discord Community invite button in the sidebar.
  - Optional GitHub Actions Discord Webhook notifications (set `DISCORD_WEBHOOK_URL` in repo secrets).

## Adding a New Game
Add an entry to `games.json` in this repository:
```json
{
  "id": "my-game",
  "name": "My Game",
  "tagline": "Short description shown in the launcher hero banner.",
  "repo": "subnitrates/my-game",
  "default_branch": "main",
  "executable": "my-game.exe",
  "asset_pattern": "my-game-win64.zip",
  "accent_hex": "#38BDF8",
  "tags": ["Action", "Indie"]
}
```

## Building Locally
```powershell
cargo run
# or optimized release binary:
cargo build --release
```

## Releasing
Push a version tag (`v0.1.0`, `v0.2.0`, etc.) to trigger the free GitHub Actions release workflow:
```powershell
git tag v0.1.0
git push origin v0.1.0
```
