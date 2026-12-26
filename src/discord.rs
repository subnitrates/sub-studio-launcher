use discord_rich_presence::{activity, DiscordIpc, DiscordIpcClient};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct DiscordPresence {
    client_id: String,
    client: Option<DiscordIpcClient>,
}

impl DiscordPresence {
    pub fn new(client_id: &str) -> Self {
        let mut instance = Self {
            client_id: client_id.trim().to_string(),
            client: None,
        };
        instance.try_connect();
        instance
    }

    pub fn reconfigure(&mut self, client_id: &str) {
        let trimmed = client_id.trim();
        if trimmed == self.client_id && self.client.is_some() {
            return;
        }
        if let Some(mut old) = self.client.take() {
            let _ = old.close();
        }
        self.client_id = trimmed.to_string();
        self.try_connect();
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
        if self.client.is_none() {
            self.try_connect();
        }
        let Some(client) = self.client.as_mut() else {
            return;
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let state_text = if branch == "main" {
            "In Game".to_string()
        } else {
            format!("Beta: {branch}")
        };
        let details_text = format!("Playing {game_name}");
        let payload = activity::Activity::new()
            .details(&details_text)
            .state(&state_text)
            .timestamps(activity::Timestamps::new().start(now));
        if client.set_activity(payload).is_err() {
            self.client = None;
        }
    }
}

impl Drop for DiscordPresence {
    fn drop(&mut self) {
        if let Some(mut client) = self.client.take() {
            let _ = client.close();
        }
    }
}
