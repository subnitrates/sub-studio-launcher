use crate::models::{InstalledGameState, LauncherConfig};
use directories::ProjectDirs;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub fn project_dirs() -> Option<ProjectDirs> {
    ProjectDirs::from("dev", "SubStudio", "SubStudioLauncher")
}

pub fn config_path() -> PathBuf {
    if let Some(dirs) = project_dirs() {
        dirs.config_dir().join("config.json")
    } else {
        PathBuf::from("sub_studio_config.json")
    }
}

pub fn default_install_root() -> PathBuf {
    if let Some(dirs) = project_dirs() {
        dirs.data_local_dir().join("Games")
    } else {
        PathBuf::from("Games")
    }
}

pub fn load_config() -> LauncherConfig {
    let path = config_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(cfg) = serde_json::from_str::<LauncherConfig>(&raw) {
            return cfg;
        }
    }
    LauncherConfig {
        install_root: default_install_root().to_string_lossy().to_string(),
        selected_branches: HashMap::new(),
        launch_args: HashMap::new(),
        discord_client_id_override: String::new(),
        discord_invite_override: String::new(),
    }
}

pub fn save_config(cfg: &LauncherConfig) -> Result<(), String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;
    }
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    fs::write(&path, json).map_err(|e| format!("Failed to write config: {e}"))
}

pub fn game_install_dir(cfg: &LauncherConfig, game_id: &str) -> PathBuf {
    PathBuf::from(&cfg.install_root).join(game_id)
}

pub fn version_manifest_path(game_dir: &Path) -> PathBuf {
    game_dir.join(".substudio-version.json")
}

pub fn load_installed_state(cfg: &LauncherConfig, game_id: &str) -> Option<InstalledGameState> {
    let path = version_manifest_path(&game_install_dir(cfg, game_id));
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_installed_state(
    cfg: &LauncherConfig,
    state: &InstalledGameState,
) -> Result<(), String> {
    let dir = game_install_dir(cfg, &state.game_id);
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create game dir: {e}"))?;
    let path = version_manifest_path(&dir);
    let json = serde_json::to_string_pretty(state)
        .map_err(|e| format!("Failed to serialize state: {e}"))?;
    fs::write(path, json).map_err(|e| format!("Failed to write version manifest: {e}"))
}
