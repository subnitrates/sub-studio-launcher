use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameCatalog {
    pub launcher_repo: String,
    pub launcher_asset_pattern: String,
    #[serde(default)]
    pub discord_invite_url: String,
    #[serde(default)]
    pub discord_client_id: String,
    pub games: Vec<GameEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameEntry {
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub repo: String,
    #[serde(default = "default_main_branch")]
    pub default_branch: String,
    pub executable: String,
    pub asset_pattern: String,
    #[serde(default = "default_accent")]
    pub accent_hex: String,
    #[serde(default)]
    pub discord_client_id: String,
    #[serde(default)]
    pub discord_state_relpath: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

fn default_main_branch() -> String {
    "main".to_string()
}

fn default_accent() -> String {
    "#38BDF8".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherConfig {
    pub install_root: String,
    #[serde(default)]
    pub selected_branches: HashMap<String, String>,
    #[serde(default)]
    pub launch_args: HashMap<String, String>,
    #[serde(default)]
    pub discord_client_id_override: String,
    #[serde(default)]
    pub discord_invite_override: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledGameState {
    pub game_id: String,
    pub version_tag: String,
    pub branch: String,
    pub asset_name: String,
    pub file_hashes: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubAsset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubBranch {
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct GameRemoteState {
    pub branches: Vec<String>,
    pub selected_branch: String,
    pub latest_release: Option<GitHubRelease>,
    pub error: Option<String>,
    pub is_loading: bool,
}

impl Default for GameRemoteState {
    fn default() -> Self {
        Self {
            branches: vec!["main".to_string()],
            selected_branch: "main".to_string(),
            latest_release: None,
            error: None,
            is_loading: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProgressUpdate {
    pub label: String,
    pub downloaded: u64,
    pub total: u64,
}

impl ProgressUpdate {
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.downloaded as f64 / self.total as f64).clamp(0.0, 1.0) as f32
        }
    }
}

#[derive(Debug, Clone)]
pub struct VerifyReport {
    pub ok_count: usize,
    pub missing: Vec<String>,
    pub corrupted: Vec<String>,
}

impl VerifyReport {
    pub fn is_healthy(&self) -> bool {
        self.missing.is_empty() && self.corrupted.is_empty()
    }
}
