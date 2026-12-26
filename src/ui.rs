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
use eframe::egui::{self, Color32, CornerRadius, Margin, Pos2, Rect, RichText, Stroke, Vec2};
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

    fn refresh_game_metadata(
        &mut self,
        game: &GameEntry,
        branch_override: Option<String>,
        ctx: egui::Context,
    ) {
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

            let (release, error) =
                match fetch_release_for_branch(&repo, &selected_branch, &default_branch) {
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

        let mut cmd = Command::new(&exe_path);
        cmd.current_dir(&dir);
        if let Some(raw_args) = self.config.launch_args.get(&game.id) {
            for arg in raw_args.split_whitespace() {
                cmd.arg(arg);
            }
        }

        match cmd.spawn() {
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
                                    "Verify found {} missing and {} corrupted files. Click Repair.",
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

        // Top launcher self-update banner.
        if let Some(rel) = self.launcher_update.clone() {
            egui::TopBottomPanel::top("launcher_update_banner")
                .frame(
                    egui::Frame::new()
                        .fill(Color32::from_rgb(23, 37, 84))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(56, 189, 248)))
                        .inner_margin(Margin::symmetric(18, 10)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        render_pill(
                            ui,
                            "UPDATE",
                            Color32::from_rgb(56, 189, 248),
                            Color32::from_rgb(15, 23, 42),
                        );
                        ui.label(
                            RichText::new(format!(
                                "Sub Studio Launcher {} is available (installed: v{}).",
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
                                    .corner_radius(CornerRadius::same(6))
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
            .exact_width(256.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(16, 21, 30))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(30, 41, 59)))
                    .inner_margin(Margin::same(18)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // Mini geometric brand badge
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(28.0, 28.0), egui::Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(rect, CornerRadius::same(6), Color32::from_rgb(30, 41, 59));
                    p.rect_stroke(
                        rect,
                        CornerRadius::same(6),
                        Stroke::new(1.5_f32, Color32::from_rgb(56, 189, 248)),
                        egui::StrokeKind::Inside,
                    );
                    p.line_segment(
                        [
                            Pos2::new(rect.left() + 7.0, rect.top() + 7.0),
                            Pos2::new(rect.right() - 7.0, rect.bottom() - 7.0),
                        ],
                        Stroke::new(2.5_f32, Color32::WHITE),
                    );
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("SUB STUDIO")
                                .size(19.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.label(
                            RichText::new("GAME LAUNCHER")
                                .size(10.0)
                                .color(Color32::from_rgb(56, 189, 248)),
                        );
                    });
                });

                ui.add_space(16.0);
                ui.separator();
                ui.add_space(12.0);

                ui.label(
                    RichText::new("GAMES")
                        .size(11.0)
                        .strong()
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(8.0);

                if let Some(catalog) = self.catalog.clone() {
                    for game in &catalog.games {
                        let is_selected = matches!(self.active_view, ActiveView::Library)
                            && self.selected_game_id.as_deref() == Some(&game.id);
                        let (dot_color, status_text) = self.game_status_indicator(game);
                        let accent = parse_hex_color(&game.accent_hex);

                        let fill = if is_selected {
                            Color32::from_rgb(28, 38, 56)
                        } else {
                            Color32::from_rgb(20, 26, 38)
                        };
                        let border = if is_selected {
                            Stroke::new(1.0_f32, accent)
                        } else {
                            Stroke::new(1.0_f32, Color32::from_rgb(30, 41, 59))
                        };

                        let resp = egui::Frame::new()
                            .fill(fill)
                            .stroke(border)
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(12, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let (dot_rect, _) = ui.allocate_exact_size(
                                        Vec2::new(10.0, 10.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().circle_filled(dot_rect.center(), 4.5, dot_color);
                                    ui.add_space(4.0);
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(&game.name)
                                                .size(14.0)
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
                        ui.add_space(6.0);
                    }
                } else {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Loading catalog...");
                    });
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                                .size(11.0)
                                .color(Color32::from_rgb(100, 116, 139)),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(egui::Button::new(RichText::new("GitHub").size(11.0)).frame(false))
                                .clicked()
                            {
                                let _ = open::that("https://github.com/subnitrates/sub-studio-launcher");
                            }
                        });
                    });
                    ui.add_space(8.0);

                    let discord_url = self.effective_discord_invite();
                    if !discord_url.is_empty() {
                        if ui
                            .add_sized(
                                [ui.available_width(), 34.0],
                                egui::Button::new(
                                    RichText::new("Join Discord Community")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .corner_radius(CornerRadius::same(8))
                                .fill(Color32::from_rgb(88, 101, 242)),
                            )
                            .clicked()
                        {
                            let _ = open::that(&discord_url);
                        }
                        ui.add_space(6.0);
                    }

                    let settings_active = matches!(self.active_view, ActiveView::Settings);
                    if ui
                        .add_sized(
                            [ui.available_width(), 34.0],
                            egui::Button::new("Settings")
                                .corner_radius(CornerRadius::same(8))
                                .fill(if settings_active {
                                    Color32::from_rgb(38, 52, 74)
                                } else {
                                    Color32::from_rgb(24, 32, 46)
                                }),
                        )
                        .clicked()
                    {
                        self.active_view = ActiveView::Settings;
                    }
                    ui.add_space(6.0);

                    if ui
                        .add_sized(
                            [ui.available_width(), 34.0],
                            egui::Button::new("Check for Updates")
                                .corner_radius(CornerRadius::same(8))
                                .fill(Color32::from_rgb(24, 32, 46)),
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
                    .fill(Color32::from_rgb(11, 15, 22))
                    .inner_margin(Margin::same(24)),
            )
            .show(ctx, |ui| {
                if let Some((msg, is_err)) = self.status_banner.clone() {
                    let (bg, border) = if is_err {
                        (Color32::from_rgb(69, 18, 24), Color32::from_rgb(220, 38, 38))
                    } else {
                        (Color32::from_rgb(14, 52, 34), Color32::from_rgb(34, 197, 94))
                    };
                    egui::Frame::new()
                        .fill(bg)
                        .stroke(Stroke::new(1.0_f32, border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(14, 9))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&msg).color(Color32::WHITE));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("Dismiss").clicked() {
                                            self.status_banner = None;
                                        }
                                    },
                                );
                            });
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
        let accent = parse_hex_color(&game.accent_hex);

        // Hero card with accent top border & custom visual header.
        let hero_frame = egui::Frame::new()
            .fill(Color32::from_rgb(20, 27, 39))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 50, 68)))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(22));

        let hero_resp = hero_frame.show(ui, |ui| {
            ui.set_width(ui.available_width());

            // Top row: Title + Status Pill
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(&game.name)
                        .size(32.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.add_space(10.0);
                let (pill_col, pill_txt) = self.game_status_indicator(&game);
                render_pill(ui, &pill_txt.to_uppercase(), pill_col, Color32::from_rgb(15, 23, 42));
            });

            ui.add_space(6.0);
            ui.label(
                RichText::new(&game.tagline)
                    .size(14.0)
                    .color(Color32::from_rgb(203, 213, 225)),
            );
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                for tag in &game.tags {
                    egui::Frame::new()
                        .fill(Color32::from_rgb(28, 39, 58))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(45, 62, 88)))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(9, 3))
                        .show(ui, |ui| {
                            ui.label(RichText::new(tag).size(11.0).strong().color(accent));
                        });
                }
            });

            ui.add_space(16.0);
            ui.separator();
            ui.add_space(14.0);

            // Channel / Branch row + version info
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
                ui.label(RichText::new(rem_text).strong().color(accent));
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
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(190.0, 46.0)),
                    );
                } else if remote.is_loading {
                    ui.spinner();
                    ui.label("Checking GitHub releases...");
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
                                .corner_radius(CornerRadius::same(8))
                                .fill(accent)
                                .min_size(Vec2::new(190.0, 46.0)),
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
                                .corner_radius(CornerRadius::same(8))
                                .fill(Color32::from_rgb(245, 158, 11))
                                .min_size(Vec2::new(210.0, 46.0)),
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
                            RichText::new("Update required before launching this branch.")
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
                            .corner_radius(CornerRadius::same(8))
                            .fill(Color32::from_rgb(34, 197, 94))
                            .min_size(Vec2::new(190.0, 46.0)),
                        )
                        .clicked()
                    {
                        self.launch_game(&game, &remote.selected_branch);
                    }
                } else {
                    ui.add_enabled(
                        false,
                        egui::Button::new(RichText::new("NO BUILD PUBLISHED").size(14.0).strong())
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(200.0, 46.0)),
                    );
                    if let Some(err) = &remote.error {
                        ui.label(RichText::new(err).color(Color32::from_rgb(248, 113, 113)));
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "No GitHub release published for '{}' yet.",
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
                    if ui.button("Releases").clicked() {
                        let _ = open::that(format!("https://github.com/{}/releases", game.repo));
                    }
                    if ui.button("GitHub").clicked() {
                        let _ = open::that(format!("https://github.com/{}", game.repo));
                    }
                });
            });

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

        // Draw crisp colored accent bar across top edge of the hero card.
        let r = hero_resp.response.rect;
        ui.painter().rect_filled(
            Rect::from_min_max(Pos2::new(r.left() + 14.0, r.top()), Pos2::new(r.right() - 14.0, r.top() + 3.0)),
            CornerRadius::same(2),
            accent,
        );

        ui.add_space(16.0);

        // Launch arguments quick row
        let mut launch_args_buf = self
            .config
            .launch_args
            .get(&game.id)
            .cloned()
            .unwrap_or_default();
        let mut save_args = false;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Launch Arguments:")
                    .size(12.0)
                    .color(Color32::from_rgb(148, 163, 184)),
            );
            let resp = ui.add_sized(
                [320.0, 24.0],
                egui::TextEdit::singleline(&mut launch_args_buf)
                    .hint_text("Optional flags, e.g. --fullscreen"),
            );
            if resp.lost_focus() {
                save_args = true;
            }
        });
        if save_args {
            self.config
                .launch_args
                .insert(game.id.clone(), launch_args_buf);
            let _ = save_config(&self.config);
        }

        ui.add_space(12.0);

        // Formatted Release Notes panel.
        egui::Frame::new()
            .fill(Color32::from_rgb(16, 21, 30))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(34, 44, 62)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("RELEASE NOTES")
                        .size(11.0)
                        .strong()
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(8.0);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if let Some(rel) = &remote.latest_release {
                        let title = rel.name.as_deref().unwrap_or(&rel.tag_name);
                        ui.label(RichText::new(title).size(18.0).strong().color(Color32::WHITE));
                        if let Some(date) = &rel.published_at {
                            ui.label(
                                RichText::new(format!("Published: {date}"))
                                    .size(11.0)
                                    .color(Color32::from_rgb(148, 163, 184)),
                            );
                        }
                        ui.add_space(10.0);
                        let body = rel
                            .body
                            .as_deref()
                            .filter(|b| !b.trim().is_empty())
                            .unwrap_or("No release notes provided for this build.");
                        render_markdown_notes(ui, body, accent);
                    } else {
                        ui.label(
                            RichText::new(
                                "Publish a GitHub Release (e.g. git tag v0.1.0 && git push origin v0.1.0) or push a beta branch to view release notes here.",
                            )
                            .color(Color32::from_rgb(148, 163, 184)),
                        );
                    }
                });
            });
    }

    fn render_settings_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.label(
            RichText::new("Launcher Settings")
                .size(26.0)
                .strong()
                .color(Color32::WHITE),
        );
        ui.add_space(16.0);

        egui::Frame::new()
            .fill(Color32::from_rgb(20, 27, 39))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 50, 68)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(22))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());

                ui.label(RichText::new("Default Games Install Directory").strong());
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [ui.available_width() - 120.0, 28.0],
                        egui::TextEdit::singleline(&mut self.config.install_root),
                    );
                    if ui.button("Open Folder").clicked() {
                        let _ = std::fs::create_dir_all(&self.config.install_root);
                        let _ = open::that(&self.config.install_root);
                    }
                });
                ui.add_space(16.0);

                ui.label(RichText::new("Discord Rich Presence Client ID (Optional)").strong());
                ui.label(
                    RichText::new(
                        "Create an app at discord.com/developers/applications and paste its Application ID here.",
                    )
                    .size(11.0)
                    .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(4.0);
                ui.add_sized(
                    [ui.available_width(), 28.0],
                    egui::TextEdit::singleline(&mut self.config.discord_client_id_override),
                );
                ui.add_space(16.0);

                ui.label(RichText::new("Discord Community Invite URL (Optional)").strong());
                ui.add_space(4.0);
                ui.add_sized(
                    [ui.available_width(), 28.0],
                    egui::TextEdit::singleline(&mut self.config.discord_invite_override),
                );
                ui.add_space(20.0);

                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Save Settings")
                                    .strong()
                                    .color(Color32::from_rgb(15, 23, 42)),
                            )
                            .corner_radius(CornerRadius::same(8))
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

fn render_pill(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.5).strong().color(fg));
        });
}

fn render_markdown_notes(ui: &mut egui::Ui, body: &str, accent: Color32) {
    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            ui.add_space(4.0);
        } else if let Some(h) = line.strip_prefix("### ") {
            ui.label(RichText::new(h).size(14.0).strong().color(accent));
        } else if let Some(h) = line.strip_prefix("## ") {
            ui.add_space(4.0);
            ui.label(RichText::new(h).size(15.5).strong().color(Color32::WHITE));
        } else if let Some(h) = line.strip_prefix("# ") {
            ui.add_space(4.0);
            ui.label(RichText::new(h).size(17.0).strong().color(Color32::WHITE));
        } else if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(8.0);
                ui.label(RichText::new("*").color(accent));
                ui.label(
                    RichText::new(item.replace("**", ""))
                        .color(Color32::from_rgb(203, 213, 225)),
                );
            });
        } else {
            ui.label(
                RichText::new(line.replace("**", ""))
                    .color(Color32::from_rgb(203, 213, 225)),
            );
        }
    }
}

fn parse_hex_color(hex_str: &str) -> Color32 {
    let clean = hex_str.trim().trim_start_matches('#');
    if clean.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&clean[0..2], 16),
            u8::from_str_radix(&clean[2..4], 16),
            u8::from_str_radix(&clean[4..6], 16),
        ) {
            return Color32::from_rgb(r, g, b);
        }
    }
    Color32::from_rgb(56, 189, 248)
}

fn apply_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(11, 15, 22);
    visuals.panel_fill = Color32::from_rgb(11, 15, 22);
    visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(20, 27, 39);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(28, 38, 56);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(45, 60, 84);
    visuals.widgets.active.bg_fill = Color32::from_rgb(56, 189, 248);
    visuals.selection.bg_fill = Color32::from_rgb(56, 189, 248);
    ctx.set_visuals(visuals);
}
