use crate::config::{
    game_install_dir, load_config, load_installed_state, save_config,
};
use crate::discord::DiscordPresence;
use crate::github::{fetch_branches, fetch_catalog, fetch_release_for_branch};
use crate::models::{
    GameCatalog, GameEntry, GameRemoteState, GitHubRelease, InstalledGameState, LauncherConfig,
    ProgressUpdate, VerifyReport,
};
use crate::updater::{
    install_or_update_game, is_newer_version, self_update_launcher, uninstall_game,
    verify_game_files,
};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use std::collections::HashMap;
use std::process::{Child, Command};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

enum WorkerEvent {
    CatalogLoaded {
        catalog: GameCatalog,
        warning: Option<String>,
    },
    LauncherUpdateChecked {
        release: Option<GitHubRelease>,
    },
    GameMetadataLoaded {
        game_id: String,
        branches: Vec<String>,
        selected_branch: String,
        release: Option<GitHubRelease>,
        error: Option<String>,
    },
    Progress {
        target: String,
        progress: ProgressUpdate,
    },
    GameInstallFinished {
        game_id: String,
        result: Result<InstalledGameState, String>,
    },
    LauncherUpdateFailed(String),
    VerifyFinished {
        game_id: String,
        result: Result<VerifyReport, String>,
    },
}

enum ActiveView {
    Library,
    Settings,
}

struct RunningGame {
    game_id: String,
    game_name: String,
    child: Child,
}

pub struct SubStudioApp {
    config: LauncherConfig,
    catalog: Option<GameCatalog>,
    selected_game_id: Option<String>,
    remote_states: HashMap<String, GameRemoteState>,
    installed_states: HashMap<String, InstalledGameState>,
    launcher_update: Option<GitHubRelease>,
    active_progress: Option<(String, ProgressUpdate)>,
    status_banner: Option<(String, bool)>,
    verify_reports: HashMap<String, VerifyReport>,
    active_view: ActiveView,
    running_game: Option<RunningGame>,
    discord: DiscordPresence,
    tx: Sender<WorkerEvent>,
    rx: Receiver<WorkerEvent>,
}

impl SubStudioApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_dark_theme(&cc.egui_ctx);
        let config = load_config();
        let (tx, rx) = mpsc::channel();
        let discord = DiscordPresence::new(&config.discord_client_id_override);

        let mut app = Self {
            config,
            catalog: None,
            selected_game_id: None,
            remote_states: HashMap::new(),
            installed_states: HashMap::new(),
            launcher_update: None,
            active_progress: None,
            status_banner: None,
            verify_reports: HashMap::new(),
            active_view: ActiveView::Library,
            running_game: None,
            discord,
            tx,
            rx,
        };

        app.refresh_all(cc.egui_ctx.clone());
        app
    }

    fn effective_discord_client_id(&self) -> String {
        if !self.config.discord_client_id_override.trim().is_empty() {
            return self.config.discord_client_id_override.trim().to_string();
        }
        self.catalog
            .as_ref()
            .map(|c| c.discord_client_id.trim().to_string())
            .unwrap_or_default()
    }

    fn effective_discord_invite(&self) -> String {
        if !self.config.discord_invite_override.trim().is_empty() {
            return self.config.discord_invite_override.trim().to_string();
        }
        self.catalog
            .as_ref()
            .map(|c| c.discord_invite_url.trim().to_string())
            .unwrap_or_default()
    }

    fn refresh_all(&mut self, ctx: egui::Context) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let (catalog, warning) = fetch_catalog();
            let launcher_repo = catalog.launcher_repo.clone();
            let _ = tx.send(WorkerEvent::CatalogLoaded { catalog, warning });
            ctx.request_repaint();

            if let Ok(Some(rel)) = fetch_release_for_branch(&launcher_repo, "main", "main") {
                if is_newer_version(env!("CARGO_PKG_VERSION"), &rel.tag_name) {
                    let _ = tx.send(WorkerEvent::LauncherUpdateChecked { release: Some(rel) });
                    ctx.request_repaint();
                }
            }
        });
    }

    fn refresh_game_metadata(&mut self, game: &GameEntry, branch_override: Option<String>, ctx: egui::Context) {
        let selected_branch = branch_override
            .or_else(|| self.config.selected_branches.get(&game.id).cloned())
            .unwrap_or_else(|| game.default_branch.clone());

        self.config
            .selected_branches
            .insert(game.id.clone(), selected_branch.clone());
        let _ = save_config(&self.config);

        let entry = self.remote_states.entry(game.id.clone()).or_default();
        entry.is_loading = true;
        entry.selected_branch = selected_branch.clone();
        entry.error = None;

        let tx = self.tx.clone();
        let game_id = game.id.clone();
        let repo = game.repo.clone();
        let default_branch = game.default_branch.clone();

        thread::spawn(move || {
            let branches = match fetch_branches(&repo, &default_branch) {
                Ok(b) => b,
                Err(_) => vec![default_branch.clone()],
            };

            let (release, error) = match fetch_release_for_branch(&repo, &selected_branch, &default_branch) {
                Ok(r) => (r, None),
                Err(e) => (None, Some(e)),
            };

            let _ = tx.send(WorkerEvent::GameMetadataLoaded {
                game_id,
                branches,
                selected_branch,
                release,
                error,
            });
            ctx.request_repaint();
        });
    }

    fn start_game_install_or_update(
        &mut self,
        game: GameEntry,
        branch: String,
        release: GitHubRelease,
        ctx: egui::Context,
    ) {
        let cfg = self.config.clone();
        let tx = self.tx.clone();
        let game_id = game.id.clone();
        self.status_banner = None;
        self.active_progress = Some((
            game_id.clone(),
            ProgressUpdate {
                label: format!("Starting download for {}...", game.name),
                downloaded: 0,
                total: 1,
            },
        ));

        thread::spawn(move || {
            let progress_tx = tx.clone();
            let progress_ctx = ctx.clone();
            let target_id = game_id.clone();
            let result = install_or_update_game(&cfg, &game, &branch, &release, move |p| {
                let _ = progress_tx.send(WorkerEvent::Progress {
                    target: target_id.clone(),
                    progress: p,
                });
                progress_ctx.request_repaint();
            });
            let _ = tx.send(WorkerEvent::GameInstallFinished { game_id, result });
            ctx.request_repaint();
        });
    }

    fn start_launcher_self_update(&mut self, release: GitHubRelease, ctx: egui::Context) {
        let pattern = self
            .catalog
            .as_ref()
            .map(|c| c.launcher_asset_pattern.clone())
            .unwrap_or_else(|| "sub-studio-launcher-win64.exe".to_string());
        let tx = self.tx.clone();
        self.active_progress = Some((
            "__launcher__".to_string(),
            ProgressUpdate {
                label: format!("Downloading Launcher {}...", release.tag_name),
                downloaded: 0,
                total: 1,
            },
        ));

        thread::spawn(move || {
            let p_tx = tx.clone();
            let p_ctx = ctx.clone();
            if let Err(e) = self_update_launcher(&release, &pattern, move |p| {
                let _ = p_tx.send(WorkerEvent::Progress {
                    target: "__launcher__".to_string(),
                    progress: p,
                });
                p_ctx.request_repaint();
            }) {
                let _ = tx.send(WorkerEvent::LauncherUpdateFailed(e));
                ctx.request_repaint();
            }
        });
    }

    fn start_verify(&mut self, game_id: String, ctx: egui::Context) {
        let cfg = self.config.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = verify_game_files(&cfg, &game_id);
            let _ = tx.send(WorkerEvent::VerifyFinished { game_id, result });
            ctx.request_repaint();
        });
    }

    fn launch_game(&mut self, game: &GameEntry, branch: &str) {
        let dir = game_install_dir(&self.config, &game.id);
        let exe_path = dir.join(&game.executable);
        if !exe_path.exists() {
            self.status_banner = Some((
                format!(
                    "Executable not found at {}. Try Verify or Update.",
                    exe_path.display()
                ),
                true,
            ));
            return;
        }

        match Command::new(&exe_path).current_dir(&dir).spawn() {
            Ok(child) => {
                self.discord.set_playing(&game.name, branch);
                self.running_game = Some(RunningGame {
                    game_id: game.id.clone(),
                    game_name: game.name.clone(),
                    child,
                });
                self.status_banner = Some((format!("Launched {}!", game.name), false));
            }
            Err(e) => {
                self.status_banner = Some((format!("Failed to launch {}: {e}", game.name), true));
            }
        }
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                WorkerEvent::CatalogLoaded { catalog, warning } => {
                    if let Some(w) = warning {
                        self.status_banner = Some((w, false));
                    }
                    let games = catalog.games.clone();
                    if self.selected_game_id.is_none() {
                        self.selected_game_id = games.first().map(|g| g.id.clone());
                    }
                    self.catalog = Some(catalog);
                    let discord_id = self.effective_discord_client_id();
                    self.discord.reconfigure(&discord_id);
                    self.discord.set_browsing();

                    for game in &games {
                        if let Some(inst) = load_installed_state(&self.config, &game.id) {
                            self.installed_states.insert(game.id.clone(), inst);
                        }
                        self.refresh_game_metadata(game, None, ctx.clone());
                    }
                }
                WorkerEvent::LauncherUpdateChecked { release } => {
                    self.launcher_update = release;
                }
                WorkerEvent::GameMetadataLoaded {
                    game_id,
                    branches,
                    selected_branch,
                    release,
                    error,
                } => {
                    let state = self.remote_states.entry(game_id).or_default();
                    state.branches = branches;
                    state.selected_branch = selected_branch;
                    state.latest_release = release;
                    state.error = error;
                    state.is_loading = false;
                }
                WorkerEvent::Progress { target, progress } => {
                    self.active_progress = Some((target, progress));
                }
                WorkerEvent::GameInstallFinished { game_id, result } => {
                    self.active_progress = None;
                    match result {
                        Ok(inst) => {
                            self.status_banner = Some((
                                format!("Updated {} to {}.", inst.game_id, inst.version_tag),
                                false,
                            ));
                            self.installed_states.insert(game_id.clone(), inst);
                            self.verify_reports.remove(&game_id);
                        }
                        Err(e) => {
                            self.status_banner = Some((e, true));
                        }
                    }
                }
                WorkerEvent::LauncherUpdateFailed(e) => {
                    self.active_progress = None;
                    self.status_banner = Some((format!("Launcher update failed: {e}"), true));
                }
                WorkerEvent::VerifyFinished { game_id, result } => match result {
                    Ok(report) => {
                        if report.is_healthy() {
                            self.status_banner = Some((
                                format!("Verified {} files: all healthy.", report.ok_count),
                                false,
                            ));
                        } else {
                            self.status_banner = Some((
                                format!(
                                    "Verify found {} missing and {} corrupted files. Click Update/Repair.",
                                    report.missing.len(),
                                    report.corrupted.len()
                                ),
                                true,
                            ));
                        }
                        self.verify_reports.insert(game_id, report);
                    }
                    Err(e) => {
                        self.status_banner = Some((e, true));
                    }
                },
            }
        }

        // Check if running game process exited.
        if let Some(mut running) = self.running_game.take() {
            match running.child.try_wait() {
                Ok(Some(_status)) => {
                    self.discord.set_browsing();
                    self.status_banner = Some((format!("{} closed.", running.game_name), false));
                }
                Ok(None) => {
                    self.running_game = Some(running);
                }
                Err(_) => {
                    self.discord.set_browsing();
                }
            }
        }
    }
}

impl eframe::App for SubStudioApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events(ctx);

        // Top launcher self-update banner if a newer launcher release is available.
        if let Some(rel) = self.launcher_update.clone() {
            egui::TopBottomPanel::top("launcher_update_banner")
                .frame(
                    egui::Frame::new()
                        .fill(Color32::from_rgb(30, 58, 138))
                        .inner_margin(Margin::symmetric(16, 10)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Sub Studio Launcher {} is available (you are on v{}).",
                                rel.tag_name,
                                env!("CARGO_PKG_VERSION")
                            ))
                            .strong()
                            .color(Color32::WHITE),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let busy = self.active_progress.is_some();
                            if ui
                                .add_enabled(
                                    !busy,
                                    egui::Button::new(
                                        RichText::new("One-Click Auto-Update")
                                            .strong()
                                            .color(Color32::from_rgb(15, 23, 42)),
                                    )
                                    .fill(Color32::from_rgb(56, 189, 248)),
                                )
                                .clicked()
                            {
                                self.start_launcher_self_update(rel, ctx.clone());
                            }
                        });
                    });
                });
        }

        // Left sidebar.
        egui::SidePanel::left("sidebar")
            .exact_width(240.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(20, 25, 35))
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("SUB STUDIO")
                        .size(22.0)
                        .strong()
                        .color(Color32::from_rgb(56, 189, 248)),
                );
                ui.label(
                    RichText::new("GAME LAUNCHER")
                        .size(11.0)
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(16.0);
                ui.separator();
                ui.add_space(10.0);

                ui.label(
                    RichText::new("LIBRARY")
                        .size(11.0)
                        .strong()
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(6.0);

                if let Some(catalog) = self.catalog.clone() {
                    for game in &catalog.games {
                        let is_selected = matches!(self.active_view, ActiveView::Library)
                            && self.selected_game_id.as_deref() == Some(&game.id);
                        let (dot_color, status_text) = self.game_status_indicator(game);

                        let fill = if is_selected {
                            Color32::from_rgb(30, 41, 59)
                        } else {
                            Color32::TRANSPARENT
                        };

                        let resp = egui::Frame::new()
                            .fill(fill)
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("*").size(16.0).color(dot_color));
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(&game.name)
                                                .strong()
                                                .color(Color32::WHITE),
                                        );
                                        ui.label(
                                            RichText::new(status_text)
                                                .size(11.0)
                                                .color(Color32::from_rgb(148, 163, 184)),
                                        );
                                    });
                                });
                            })
                            .response
                            .interact(egui::Sense::click());

                        if resp.clicked() {
                            self.selected_game_id = Some(game.id.clone());
                            self.active_view = ActiveView::Library;
                        }
                        ui.add_space(4.0);
                    }
                } else {
                    ui.spinner();
                    ui.label("Loading catalog...");
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.label(
                        RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                            .size(11.0)
                            .color(Color32::from_rgb(100, 116, 139)),
                    );
                    ui.add_space(6.0);

                    let discord_url = self.effective_discord_invite();
                    if !discord_url.is_empty() {
                        if ui
                            .add_sized(
                                [ui.available_width(), 32.0],
                                egui::Button::new("Join Discord")
                                    .fill(Color32::from_rgb(88, 101, 242)),
                            )
                            .clicked()
                        {
                            let _ = open::that(&discord_url);
                        }
                        ui.add_space(6.0);
                    }

                    if ui
                        .add_sized([ui.available_width(), 32.0], egui::Button::new("Settings"))
                        .clicked()
                    {
                        self.active_view = ActiveView::Settings;
                    }
                    ui.add_space(4.0);

                    if ui
                        .add_sized(
                            [ui.available_width(), 32.0],
                            egui::Button::new("Check for Updates"),
                        )
                        .clicked()
                    {
                        self.refresh_all(ctx.clone());
                    }
                });
            });

        // Main panel.
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(14, 17, 23))
                    .inner_margin(Margin::same(24)),
            )
            .show(ctx, |ui| {
                if let Some((msg, is_err)) = &self.status_banner {
                    let bg = if *is_err {
                        Color32::from_rgb(127, 29, 29)
                    } else {
                        Color32::from_rgb(20, 83, 45)
                    };
                    egui::Frame::new()
                        .fill(bg)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(msg).color(Color32::WHITE));
                        });
                    ui.add_space(12.0);
                }

                match self.active_view {
                    ActiveView::Library => self.render_library_view(ui, ctx),
                    ActiveView::Settings => self.render_settings_view(ui, ctx),
                }
            });
    }
}

impl SubStudioApp {
    fn game_status_indicator(&self, game: &GameEntry) -> (Color32, String) {
        if let Some(running) = &self.running_game {
            if running.game_id == game.id {
                return (Color32::from_rgb(56, 189, 248), "Running".to_string());
            }
        }
        let remote = self.remote_states.get(&game.id);
        let installed = self.installed_states.get(&game.id);
        match (installed, remote.and_then(|r| r.latest_release.as_ref())) {
            (Some(inst), Some(rel)) => {
                let selected_branch = remote
                    .map(|r| r.selected_branch.as_str())
                    .unwrap_or(&game.default_branch);
                if inst.version_tag == rel.tag_name && inst.branch == selected_branch {
                    (Color32::from_rgb(34, 197, 94), format!("Ready ({})", inst.version_tag))
                } else {
                    (Color32::from_rgb(245, 158, 11), "Update Required".to_string())
                }
            }
            (Some(inst), None) => (
                Color32::from_rgb(148, 163, 184),
                format!("Installed ({})", inst.version_tag),
            ),
            (None, Some(_)) => (Color32::from_rgb(148, 163, 184), "Not Installed".to_string()),
            (None, None) => (Color32::from_rgb(100, 116, 139), "No Release Yet".to_string()),
        }
    }

    fn render_library_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let Some(catalog) = self.catalog.clone() else {
            ui.centered_and_justified(|ui| {
                ui.spinner();
            });
            return;
        };

        let Some(game) = self
            .selected_game_id
            .as_ref()
            .and_then(|id| catalog.games.iter().find(|g| &g.id == id))
            .cloned()
        else {
            ui.label("Select a game from the sidebar.");
            return;
        };

        let remote = self
            .remote_states
            .get(&game.id)
            .cloned()
            .unwrap_or_default();
        let installed = self.installed_states.get(&game.id).cloned();

        // Hero card.
        egui::Frame::new()
            .fill(Color32::from_rgb(24, 31, 44))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(45, 55, 72)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(20))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(&game.name)
                                .size(30.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(&game.tagline)
                                .size(14.0)
                                .color(Color32::from_rgb(203, 213, 225)),
                        );
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            for tag in &game.tags {
                                egui::Frame::new()
                                    .fill(Color32::from_rgb(30, 41, 59))
                                    .corner_radius(CornerRadius::same(4))
                                    .inner_margin(Margin::symmetric(8, 3))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(tag)
                                                .size(11.0)
                                                .color(Color32::from_rgb(56, 189, 248)),
                                        );
                                    });
                            }
                        });
                    });
                });

                ui.add_space(16.0);
                ui.separator();
                ui.add_space(14.0);

                // Branch selector + version info row.
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Branch / Channel:")
                            .strong()
                            .color(Color32::from_rgb(203, 213, 225)),
                    );

                    let current_branch = remote.selected_branch.clone();
                    let mut chosen_branch = current_branch.clone();
                    egui::ComboBox::from_id_salt(format!("branch_{}", game.id))
                        .selected_text(if current_branch == game.default_branch {
                            format!("{current_branch} (Stable)")
                        } else {
                            format!("{current_branch} (Beta)")
                        })
                        .show_ui(ui, |ui| {
                            for b in &remote.branches {
                                let label = if *b == game.default_branch {
                                    format!("{b} (Stable)")
                                } else {
                                    format!("{b} (Beta)")
                                };
                                ui.selectable_value(&mut chosen_branch, b.clone(), label);
                            }
                        });

                    if chosen_branch != current_branch {
                        self.refresh_game_metadata(&game, Some(chosen_branch), ctx.clone());
                    }

                    ui.add_space(16.0);
                    let inst_text = installed
                        .as_ref()
                        .map(|i| format!("Installed: {} ({})", i.version_tag, i.branch))
                        .unwrap_or_else(|| "Installed: None".to_string());
                    ui.label(RichText::new(inst_text).color(Color32::from_rgb(148, 163, 184)));

                    ui.add_space(12.0);
                    let rem_text = remote
                        .latest_release
                        .as_ref()
                        .map(|r| format!("Latest: {}", r.tag_name))
                        .unwrap_or_else(|| "Latest: None".to_string());
                    ui.label(RichText::new(rem_text).color(Color32::from_rgb(56, 189, 248)));
                });

                ui.add_space(16.0);

                // Primary action bar (mandatory update enforced before Play).
                let is_busy = self.active_progress.is_some();
                let is_running = self
                    .running_game
                    .as_ref()
                    .map(|r| r.game_id == game.id)
                    .unwrap_or(false);

                let needs_update = match (&installed, &remote.latest_release) {
                    (Some(inst), Some(rel)) => {
                        inst.version_tag != rel.tag_name || inst.branch != remote.selected_branch
                    }
                    _ => false,
                };

                let is_corrupted = self
                    .verify_reports
                    .get(&game.id)
                    .map(|r| !r.is_healthy())
                    .unwrap_or(false);

                ui.horizontal(|ui| {
                    if is_running {
                        ui.add_enabled(
                            false,
                            egui::Button::new(RichText::new("RUNNING...").size(16.0).strong())
                                .min_size(Vec2::new(180.0, 44.0)),
                        );
                    } else if remote.is_loading {
                        ui.spinner();
                        ui.label("Checking repository for updates...");
                    } else if let Some(rel) = remote.latest_release.clone() {
                        if installed.is_none() {
                            if ui
                                .add_enabled(
                                    !is_busy,
                                    egui::Button::new(
                                        RichText::new("INSTALL")
                                            .size(16.0)
                                            .strong()
                                            .color(Color32::from_rgb(15, 23, 42)),
                                    )
                                    .fill(Color32::from_rgb(56, 189, 248))
                                    .min_size(Vec2::new(180.0, 44.0)),
                                )
                                .clicked()
                            {
                                self.start_game_install_or_update(
                                    game.clone(),
                                    remote.selected_branch.clone(),
                                    rel,
                                    ctx.clone(),
                                );
                            }
                        } else if needs_update || is_corrupted {
                            let btn_text = if is_corrupted {
                                "REPAIR REQUIRED"
                            } else {
                                "UPDATE REQUIRED"
                            };
                            if ui
                                .add_enabled(
                                    !is_busy,
                                    egui::Button::new(
                                        RichText::new(btn_text)
                                            .size(16.0)
                                            .strong()
                                            .color(Color32::from_rgb(15, 23, 42)),
                                    )
                                    .fill(Color32::from_rgb(245, 158, 11))
                                    .min_size(Vec2::new(200.0, 44.0)),
                                )
                                .clicked()
                            {
                                self.start_game_install_or_update(
                                    game.clone(),
                                    remote.selected_branch.clone(),
                                    rel,
                                    ctx.clone(),
                                );
                            }
                            ui.label(
                                RichText::new(
                                    "An update is required on this branch before launching.",
                                )
                                .color(Color32::from_rgb(251, 191, 36)),
                            );
                        } else if ui
                            .add_enabled(
                                !is_busy,
                                egui::Button::new(
                                    RichText::new("PLAY")
                                        .size(16.0)
                                        .strong()
                                        .color(Color32::from_rgb(15, 23, 42)),
                                )
                                .fill(Color32::from_rgb(34, 197, 94))
                                .min_size(Vec2::new(180.0, 44.0)),
                            )
                            .clicked()
                        {
                            self.launch_game(&game, &remote.selected_branch);
                        }
                    } else {
                        ui.add_enabled(
                            false,
                            egui::Button::new(
                                RichText::new("NO BUILD PUBLISHED").size(14.0).strong(),
                            )
                            .min_size(Vec2::new(200.0, 44.0)),
                        );
                        if let Some(err) = &remote.error {
                            ui.label(RichText::new(err).color(Color32::from_rgb(248, 113, 113)));
                        } else {
                            ui.label(
                                RichText::new(format!(
                                    "No release found for branch '{}' yet. Push a tag or branch build to GitHub.",
                                    remote.selected_branch
                                ))
                                .color(Color32::from_rgb(148, 163, 184)),
                            );
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if installed.is_some() {
                            if ui.button("Uninstall").clicked() {
                                match uninstall_game(&self.config, &game.id) {
                                    Ok(()) => {
                                        self.installed_states.remove(&game.id);
                                        self.verify_reports.remove(&game.id);
                                        self.status_banner =
                                            Some((format!("Uninstalled {}.", game.name), false));
                                    }
                                    Err(e) => self.status_banner = Some((e, true)),
                                }
                            }
                            if ui.button("Verify Files").clicked() {
                                self.start_verify(game.id.clone(), ctx.clone());
                            }
                            if ui.button("Open Folder").clicked() {
                                let dir = game_install_dir(&self.config, &game.id);
                                let _ = open::that(dir);
                            }
                        }
                        if ui.button("GitHub Repo").clicked() {
                            let _ = open::that(format!("https://github.com/{}", game.repo));
                        }
                    });
                });

                // Progress bar if downloading/extracting.
                if let Some((_target, progress)) = &self.active_progress {
                    ui.add_space(12.0);
                    let mb_done = progress.downloaded as f64 / (1024.0 * 1024.0);
                    let mb_tot = progress.total as f64 / (1024.0 * 1024.0);
                    let text = if progress.total > 1024 {
                        format!("{} ({:.1} / {:.1} MB)", progress.label, mb_done, mb_tot)
                    } else {
                        progress.label.clone()
                    };
                    ui.add(
                        egui::ProgressBar::new(progress.fraction())
                            .text(text)
                            .animate(true),
                    );
                }
            });

        ui.add_space(16.0);

        // Release notes panel.
        egui::Frame::new()
            .fill(Color32::from_rgb(20, 25, 35))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 47, 63)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("RELEASE NOTES")
                        .size(12.0)
                        .strong()
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(8.0);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if let Some(rel) = &remote.latest_release {
                        let title = rel.name.as_deref().unwrap_or(&rel.tag_name);
                        ui.label(RichText::new(title).size(16.0).strong().color(Color32::WHITE));
                        if let Some(date) = &rel.published_at {
                            ui.label(
                                RichText::new(format!("Published: {date}"))
                                    .size(11.0)
                                    .color(Color32::from_rgb(148, 163, 184)),
                            );
                        }
                        ui.add_space(8.0);
                        let body = rel
                            .body
                            .as_deref()
                            .filter(|b| !b.trim().is_empty())
                            .unwrap_or("No release notes provided for this build.");
                        ui.label(RichText::new(body).color(Color32::from_rgb(203, 213, 225)));
                    } else {
                        ui.label(
                            RichText::new("Publish a GitHub Release (or branch prerelease) to view patch notes here.")
                                .color(Color32::from_rgb(148, 163, 184)),
                        );
                    }
                });
            });
    }

    fn render_settings_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.label(
            RichText::new("Launcher Settings")
                .size(24.0)
                .strong()
                .color(Color32::WHITE),
        );
        ui.add_space(16.0);

        egui::Frame::new()
            .fill(Color32::from_rgb(24, 31, 44))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(20))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());

                ui.label(RichText::new("Default Games Install Directory").strong());
                ui.add_space(4.0);
                ui.add_sized(
                    [ui.available_width(), 28.0],
                    egui::TextEdit::singleline(&mut self.config.install_root),
                );
                ui.add_space(14.0);

                ui.label(RichText::new("Discord Rich Presence Client ID (Optional)").strong());
                ui.label(
                    RichText::new("Create an app at discord.com/developers/applications and paste its Application ID here.")
                        .size(11.0)
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(4.0);
                ui.add_sized(
                    [ui.available_width(), 28.0],
                    egui::TextEdit::singleline(&mut self.config.discord_client_id_override),
                );
                ui.add_space(14.0);

                ui.label(RichText::new("Discord Community Invite URL (Optional)").strong());
                ui.add_space(4.0);
                ui.add_sized(
                    [ui.available_width(), 28.0],
                    egui::TextEdit::singleline(&mut self.config.discord_invite_override),
                );
                ui.add_space(18.0);

                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Save Settings")
                                    .strong()
                                    .color(Color32::from_rgb(15, 23, 42)),
                            )
                            .fill(Color32::from_rgb(56, 189, 248)),
                        )
                        .clicked()
                    {
                        match save_config(&self.config) {
                            Ok(()) => {
                                let id = self.effective_discord_client_id();
                                self.discord.reconfigure(&id);
                                self.discord.set_browsing();
                                self.status_banner = Some(("Settings saved.".to_string(), false));
                                self.refresh_all(ctx.clone());
                            }
                            Err(e) => self.status_banner = Some((e, true)),
                        }
                    }

                    if ui.button("Back to Library").clicked() {
                        self.active_view = ActiveView::Library;
                    }
                });
            });
    }
}

fn apply_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(14, 17, 23);
    visuals.panel_fill = Color32::from_rgb(14, 17, 23);
    visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(24, 31, 44);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(30, 41, 59);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(51, 65, 85);
    visuals.widgets.active.bg_fill = Color32::from_rgb(56, 189, 248);
    visuals.selection.bg_fill = Color32::from_rgb(56, 189, 248);
    ctx.set_visuals(visuals);
}
