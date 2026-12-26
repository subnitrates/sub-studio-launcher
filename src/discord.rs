use discord_rich_presence::{activity, DiscordIpc, DiscordIpcClient};
use serde::Deserialize;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct LiveGamePresence {
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub large_image: String,
    #[serde(default)]
    pub large_text: String,
    #[serde(default)]
    pub small_image: String,
    #[serde(default)]
    pub small_text: String,
    #[serde(default)]
    pub room_code: String,
}

pub struct DiscordPresence {
    client_id: String,
    client: Option<DiscordIpcClient>,
    session_start: i64,
}

impl DiscordPresence {
    pub fn new(client_id: &str) -> Self {
        let mut instance = Self {
            client_id: client_id.trim().to_string(),
            client: None,
            session_start: now_unix(),
        };
        instance.try_connect();
        instance
    }

    pub fn reconfigure(&mut self, client_id: &str) {
        let trimmed = client_id.trim();
        if trimmed == self.client_id && (trimmed.is_empty() || self.client.is_some()) {
            return;
        }
        self.disconnect();
        self.client_id = trimmed.to_string();
        self.session_start = now_unix();
        self.try_connect();
    }

    pub fn disconnect(&mut self) {
        if let Some(mut old) = self.client.take() {
            let _ = old.clear_activity();
            let _ = old.close();
        }
    }

    fn try_connect(&mut self) {
        if self.client_id.is_empty() {
            return;
        }
        if let Ok(mut client) = DiscordIpcClient::new(&self.client_id) {
            if client.connect().is_ok() {
                self.client = Some(client);
            }
        }
    }

    pub fn set_browsing(&mut self) {
        if self.client_id.is_empty() {
            self.disconnect();
            return;
        }
        if self.client.is_none() {
            self.try_connect();
        }
        let Some(client) = self.client.as_mut() else {
            return;
        };
        let payload = activity::Activity::new()
            .details("Sub Studio Launcher")
            .state("Browsing Library");
        if client.set_activity(payload).is_err() {
            self.client = None;
        }
    }

    pub fn set_playing(&mut self, game_name: &str, branch: &str) {
        self.session_start = now_unix();
        if self.client.is_none() {
            self.try_connect();
        }
        let Some(client) = self.client.as_mut() else {
            return;
        };
        let state_text = if branch == "main" {
            "In Game".to_string()
        } else {
            format!("Beta: {branch}")
        };
        let details_text = format!("Playing {game_name}");
        let payload = activity::Activity::new()
            .details(&details_text)
            .state(&state_text)
            .timestamps(activity::Timestamps::new().start(self.session_start));
        if client.set_activity(payload).is_err() {
            self.client = None;
        }
    }

    pub fn set_live_state(&mut self, live: &LiveGamePresence) {
        if self.client.is_none() {
            self.try_connect();
        }
        let Some(client) = self.client.as_mut() else {
            return;
        };
        let mut payload = activity::Activity::new()
            .timestamps(activity::Timestamps::new().start(self.session_start));
        if !live.details.is_empty() {
            payload = payload.details(&live.details);
        }
        if !live.state.is_empty() {
            payload = payload.state(&live.state);
        }
        let mut assets = activity::Assets::new();
        let mut has_assets = false;
        if !live.large_image.is_empty() {
            assets = assets.large_image(&live.large_image);
            has_assets = true;
        }
        if !live.large_text.is_empty() {
            assets = assets.large_text(&live.large_text);
            has_assets = true;
        }
        if !live.small_image.is_empty() {
            assets = assets.small_image(&live.small_image);
            has_assets = true;
        }
        if !live.small_text.is_empty() {
            assets = assets.small_text(&live.small_text);
            has_assets = true;
        }
        if has_assets {
            payload = payload.assets(assets);
        }
        if client.set_activity(payload).is_err() {
            self.client = None;
        }
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Drop for DiscordPresence {
    fn drop(&mut self) {
        self.disconnect();
    }
}
