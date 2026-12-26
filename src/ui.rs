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

const PROJECT_1V1_HERO_PNG: &[u8] = include_bytes!("../assets/project-1v1-hero.png");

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
    hero_texture: Option<egui::TextureHandle>,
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
        let hero_texture = load_hero_texture(&cc.egui_ctx);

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
            hero_texture,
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
                label: format!("Downloading {}...", game.name),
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
                label: format!("Updating Launcher to {}...", release.tag_name),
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
                    "Executable missing at {}. Click Verify or Update.",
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
                    child,
                });
                self.status_banner = None;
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
                                format!("{} is up to date ({}).", inst.game_id, inst.version_tag),
                                false,
                            ));
                            self.installed_states.insert(game_id.clone(), inst);
                            self.verify_reports.remove(&game_id);
                        }
                        Err(e) => self.status_banner = Some((e, true)),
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
                                format!("Verified {} files: OK.", report.ok_count),
                                false,
                            ));
                        } else {
                            self.status_banner = Some((
                                format!(
                                    "{} missing, {} corrupted files. Click Repair.",
                                    report.missing.len(),
                                    report.corrupted.len()
                                ),
                                true,
                            ));
                        }
                        self.verify_reports.insert(game_id, report);
                    }
                    Err(e) => self.status_banner = Some((e, true)),
                },
            }
        }

        if let Some(mut running) = self.running_game.take() {
            match running.child.try_wait() {
                Ok(Some(_)) => {
                    self.discord.set_browsing();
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

        // Launcher self-update bar
        if let Some(rel) = self.launcher_update.clone() {
            egui::TopBottomPanel::top("launcher_update_bar")
                .frame(
                    egui::Frame::new()
                        .fill(Color32::from_rgb(23, 37, 84))
                        .inner_margin(Margin::symmetric(16, 10)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Launcher update {} is ready (current: v{}).",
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
                                        RichText::new("Update Launcher")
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

        // Clean sidebar with Submarine logo
        egui::SidePanel::left("sidebar")
            .exact_width(232.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(15, 19, 27))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(28, 36, 48)))
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    draw_submarine_badge(ui, 30.0);
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Sub Studio")
                            .size(20.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                });
                ui.add_space(12.0);
                ui.separator();
                ui.add_space(10.0);

                if let Some(catalog) = self.catalog.clone() {
                    for game in &catalog.games {
                        let is_selected = matches!(self.active_view, ActiveView::Library)
                            && self.selected_game_id.as_deref() == Some(&game.id);
                        let (dot_color, status_text) = self.game_status(game);

                        let resp = egui::Frame::new()
                            .fill(if is_selected {
                                Color32::from_rgb(26, 34, 48)
                            } else {
                                Color32::TRANSPARENT
                            })
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let (dot_rect, _) = ui.allocate_exact_size(
                                        Vec2::new(8.0, 8.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().circle_filled(dot_rect.center(), 4.0, dot_color);
                                    ui.vertical(|ui| {
                                        ui.label(RichText::new(&game.name).strong().color(Color32::WHITE));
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
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.label(
                        RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                            .size(11.0)
                            .color(Color32::from_rgb(100, 116, 139)),
                    );
                    ui.add_space(8.0);

                    let discord_url = self.effective_discord_invite();
                    if !discord_url.is_empty() {
                        if ui
                            .add_sized(
                                [ui.available_width(), 34.0],
                                egui::Button::new("Discord")
                                    .fill(Color32::from_rgb(88, 101, 242)),
                            )
                            .clicked()
                        {
                            let _ = open::that(&discord_url);
                        }
                        ui.add_space(6.0);
                    }

                    if ui
                        .add_sized([ui.available_width(), 34.0], egui::Button::new("Settings"))
                        .clicked()
                    {
                        self.active_view = ActiveView::Settings;
                    }
                    ui.add_space(6.0);

                    if ui
                        .add_sized([ui.available_width(), 34.0], egui::Button::new("Refresh"))
                        .clicked()
                    {
                        self.refresh_all(ctx.clone());
                    }
                });
            });

        // Main panel
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(11, 14, 20))
                    .inner_margin(Margin::same(24)),
            )
            .show(ctx, |ui| {
                if let Some((msg, is_err)) = self.status_banner.clone() {
                    let bg = if is_err {
                        Color32::from_rgb(90, 24, 28)
                    } else {
                        Color32::from_rgb(20, 62, 40)
                    };
                    egui::Frame::new()
                        .fill(bg)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&msg).color(Color32::WHITE));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("x").clicked() {
                                            self.status_banner = None;
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(12.0);
                }

                match self.active_view {
                    ActiveView::Library => self.render_library(ui, ctx),
                    ActiveView::Settings => self.render_settings(ui, ctx),
                }
            });
    }
}

impl SubStudioApp {
    fn game_status(&self, game: &GameEntry) -> (Color32, String) {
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
                    (Color32::from_rgb(34, 197, 94), inst.version_tag.clone())
                } else {
                    (Color32::from_rgb(245, 158, 11), "Update available".to_string())
                }
            }
            (Some(inst), None) => (Color32::from_rgb(148, 163, 184), inst.version_tag.clone()),
            (None, Some(_)) => (Color32::from_rgb(148, 163, 184), "Not installed".to_string()),
            (None, None) => (Color32::from_rgb(100, 116, 139), "No release".to_string()),
        }
    }

    fn render_library(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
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
            return;
        };

        let remote = self
            .remote_states
            .get(&game.id)
            .cloned()
            .unwrap_or_default();
        let installed = self.installed_states.get(&game.id).cloned();

        // Hero Banner Art Card (fills the top of the game page cleanly)
        let banner_width = ui.available_width();
        let banner_height = 205.0;
        let (banner_rect, _) =
            ui.allocate_exact_size(Vec2::new(banner_width, banner_height), egui::Sense::hover());

        if let Some(tex) = &self.hero_texture {
            ui.painter().image(
                tex.id(),
                banner_rect,
                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            ui.painter().rect_filled(
                banner_rect,
                CornerRadius::same(12),
                Color32::from_rgb(22, 30, 44),
            );
        }

        // Dark readable scrim along bottom of hero art
        let scrim_rect = Rect::from_min_max(
            Pos2::new(banner_rect.left(), banner_rect.bottom() - 108.0),
            banner_rect.max,
        );
        ui.painter().rect_filled(
            scrim_rect,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(10, 14, 22, 205),
        );
        ui.painter().rect_stroke(
            banner_rect,
            CornerRadius::same(12),
            Stroke::new(1.0_f32, Color32::from_rgb(40, 52, 70)),
            egui::StrokeKind::Inside,
        );

        // Overlay Game Title + Tagline + Version on the hero banner
        let text_rect = banner_rect.shrink2(Vec2::new(22.0, 16.0));
        let mut child_ui = ui.new_child(egui::UiBuilder::new().max_rect(text_rect));
        child_ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.label(
                RichText::new(&game.tagline)
                    .size(13.5)
                    .color(Color32::from_rgb(210, 220, 232)),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(&game.name)
                        .size(32.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.add_space(10.0);
                if let Some(rel) = &remote.latest_release {
                    let ver_label = if remote.selected_branch != game.default_branch {
                        format!("{} ({})", rel.tag_name, remote.selected_branch)
                    } else {
                        rel.tag_name.clone()
                    };
                    egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(15, 23, 42, 210))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(56, 189, 248)))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(8, 3))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(ver_label)
                                    .size(11.5)
                                    .strong()
                                    .color(Color32::from_rgb(56, 189, 248)),
                            );
                        });
                }
            });
        });

        ui.add_space(16.0);

        // Clean Primary Action Bar: Big Play/Install/Update button + compact "..." dropdown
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
                    egui::Button::new(RichText::new("Running...").size(16.0).strong())
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(185.0, 46.0)),
                );
            } else if remote.is_loading {
                ui.spinner();
                ui.label("Checking updates...");
            } else if let Some(rel) = remote.latest_release.clone() {
                if installed.is_none() {
                    if ui
                        .add_enabled(
                            !is_busy,
                            egui::Button::new(
                                RichText::new("Install")
                                    .size(16.0)
                                    .strong()
                                    .color(Color32::from_rgb(15, 23, 42)),
                            )
                            .corner_radius(CornerRadius::same(8))
                            .fill(Color32::from_rgb(56, 189, 248))
                            .min_size(Vec2::new(185.0, 46.0)),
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
                    let label = if is_corrupted { "Repair" } else { "Update" };
                    if ui
                        .add_enabled(
                            !is_busy,
                            egui::Button::new(
                                RichText::new(label)
                                    .size(16.0)
                                    .strong()
                                    .color(Color32::from_rgb(15, 23, 42)),
                            )
                            .corner_radius(CornerRadius::same(8))
                            .fill(Color32::from_rgb(245, 158, 11))
                            .min_size(Vec2::new(185.0, 46.0)),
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
                } else if ui
                    .add_enabled(
                        !is_busy,
                        egui::Button::new(
                            RichText::new("Play")
                                .size(16.0)
                                .strong()
                                .color(Color32::from_rgb(15, 23, 42)),
                        )
                        .corner_radius(CornerRadius::same(8))
                        .fill(Color32::from_rgb(34, 197, 94))
                        .min_size(Vec2::new(185.0, 46.0)),
                    )
                    .clicked()
                {
                    self.launch_game(&game, &remote.selected_branch);
                }
            } else {
                ui.add_enabled(
                    false,
                    egui::Button::new("No Build Available")
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(185.0, 46.0)),
                );
            }

            ui.add_space(6.0);

            // Compact "..." options menu (tucks Branch selector, Open Folder, Verify, Uninstall out of sight!)
            ui.menu_button(RichText::new(" ... ").size(16.0).strong(), |ui| {
                ui.set_min_width(200.0);

                ui.menu_button("Beta / Branch", |ui| {
                    for b in &remote.branches {
                        let is_cur = *b == remote.selected_branch;
                        let label = if *b == game.default_branch {
                            format!("{b} (Stable)")
                        } else {
                            format!("{b} (Beta)")
                        };
                        if ui.selectable_label(is_cur, label).clicked() {
                            self.refresh_game_metadata(&game, Some(b.clone()), ctx.clone());
                            ui.close_menu();
                        }
                    }
                });

                if installed.is_some() {
                    if ui.button("Open Install Folder").clicked() {
                        let _ = open::that(game_install_dir(&self.config, &game.id));
                        ui.close_menu();
                    }
                    if ui.button("Verify Files").clicked() {
                        self.start_verify(game.id.clone(), ctx.clone());
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui
                        .button(
                            RichText::new("Uninstall").color(Color32::from_rgb(248, 113, 113)),
                        )
                        .clicked()
                    {
                        match uninstall_game(&self.config, &game.id) {
                            Ok(()) => {
                                self.installed_states.remove(&game.id);
                                self.verify_reports.remove(&game.id);
                                self.status_banner =
                                    Some((format!("Uninstalled {}.", game.name), false));
                            }
                            Err(e) => self.status_banner = Some((e, true)),
                        }
                        ui.close_menu();
                    }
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

        ui.add_space(18.0);

        // Patch Notes with parsed Markdown & clickable URLs (fills remaining vertical space cleanly)
        egui::Frame::new()
            .fill(Color32::from_rgb(16, 20, 28))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(30, 38, 50)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(ui.available_height());
                ui.label(
                    RichText::new("PATCH NOTES")
                        .size(12.0)
                        .strong()
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(8.0);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if let Some(rel) = &remote.latest_release {
                        let body = rel
                            .body
                            .as_deref()
                            .filter(|b| !b.trim().is_empty())
                            .unwrap_or("No patch notes for this release.");
                        render_markdown_with_links(ui, body);
                    } else {
                        ui.label(
                            RichText::new("No release published for this branch yet.")
                                .color(Color32::from_rgb(148, 163, 184)),
                        );
                    }
                });
            });
    }

    fn render_settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.label(
            RichText::new("Settings")
                .size(26.0)
                .strong()
                .color(Color32::WHITE),
        );
        ui.add_space(16.0);

        egui::Frame::new()
            .fill(Color32::from_rgb(18, 23, 32))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(32, 42, 56)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(22))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());

                ui.label(RichText::new("Games Install Folder").size(15.0).strong());
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [ui.available_width() - 210.0, 34.0],
                        egui::TextEdit::singleline(&mut self.config.install_root),
                    );
                    if ui
                        .add(
                            egui::Button::new("Browse...")
                                .corner_radius(CornerRadius::same(6))
                                .min_size(Vec2::new(96.0, 34.0)),
                        )
                        .clicked()
                    {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            self.config.install_root = folder.to_string_lossy().to_string();
                        }
                    }
                    if ui
                        .add(
                            egui::Button::new("Open")
                                .corner_radius(CornerRadius::same(6))
                                .min_size(Vec2::new(84.0, 34.0)),
                        )
                        .clicked()
                    {
                        let _ = std::fs::create_dir_all(&self.config.install_root);
                        let _ = open::that(&self.config.install_root);
                    }
                });

                ui.add_space(24.0);

                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Save Changes")
                                    .size(14.5)
                                    .strong()
                                    .color(Color32::from_rgb(15, 23, 42)),
                            )
                            .corner_radius(CornerRadius::same(8))
                            .fill(Color32::from_rgb(56, 189, 248))
                            .min_size(Vec2::new(148.0, 40.0)),
                        )
                        .clicked()
                    {
                        match save_config(&self.config) {
                            Ok(()) => {
                                self.status_banner = Some(("Settings saved.".to_string(), false));
                                self.refresh_all(ctx.clone());
                            }
                            Err(e) => self.status_banner = Some((e, true)),
                        }
                    }
                    ui.add_space(8.0);
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Back").size(14.5))
                                .corner_radius(CornerRadius::same(8))
                                .min_size(Vec2::new(110.0, 40.0)),
                        )
                        .clicked()
                    {
                        self.active_view = ActiveView::Library;
                    }
                });
            });
    }
}

fn load_hero_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let img = image::load_from_memory(PROJECT_1V1_HERO_PNG).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let color_img = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    Some(ctx.load_texture("project_1v1_hero", color_img, egui::TextureOptions::LINEAR))
}

fn draw_submarine_badge(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(size, size), egui::Sense::hover());
    let p = ui.painter();
    let cyan = Color32::from_rgb(56, 189, 248);
    p.rect_filled(rect, CornerRadius::same(7), Color32::from_rgb(15, 23, 42));
    p.rect_stroke(
        rect,
        CornerRadius::same(7),
        Stroke::new(1.5_f32, cyan),
        egui::StrokeKind::Inside,
    );
    let cx = rect.center().x;
    let cy = rect.center().y + 2.5;
    // Periscope
    p.line_segment([Pos2::new(cx, cy - 8.5), Pos2::new(cx, cy - 4.0)], Stroke::new(2.0_f32, cyan));
    p.line_segment([Pos2::new(cx, cy - 8.5), Pos2::new(cx + 3.5, cy - 8.5)], Stroke::new(2.0_f32, cyan));
    // Conning tower
    p.rect_filled(
        Rect::from_center_size(Pos2::new(cx, cy - 3.5), Vec2::new(7.0, 3.5)),
        CornerRadius::same(1),
        cyan,
    );
    // Hull
    p.rect_filled(
        Rect::from_center_size(Pos2::new(cx, cy + 1.0), Vec2::new(17.0, 6.5)),
        CornerRadius::same(3),
        Color32::WHITE,
    );
    // Porthole dots
    p.circle_filled(Pos2::new(cx - 3.5, cy + 1.0), 1.1, Color32::from_rgb(15, 23, 42));
    p.circle_filled(Pos2::new(cx, cy + 1.0), 1.1, Color32::from_rgb(15, 23, 42));
    p.circle_filled(Pos2::new(cx + 3.5, cy + 1.0), 1.1, Color32::from_rgb(15, 23, 42));
}

fn render_markdown_with_links(ui: &mut egui::Ui, body: &str) {
    let cyan = Color32::from_rgb(56, 189, 248);
    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            ui.add_space(5.0);
        } else if let Some(h) = line.strip_prefix("### ") {
            ui.label(RichText::new(h).size(14.5).strong().color(cyan));
        } else if let Some(h) = line.strip_prefix("## ") {
            ui.add_space(4.0);
            ui.label(RichText::new(h).size(16.0).strong().color(Color32::WHITE));
        } else if let Some(h) = line.strip_prefix("# ") {
            ui.add_space(4.0);
            ui.label(RichText::new(h).size(18.0).strong().color(Color32::WHITE));
        } else if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(8.0);
                ui.label(RichText::new("*").color(cyan));
                render_inline_markdown(ui, item);
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                render_inline_markdown(ui, line);
            });
        }
    }
}

fn render_inline_markdown(ui: &mut egui::Ui, text: &str) {
    // Split on **bold** spans first, then detect https:// URLs and [label](url) inside each chunk.
    let mut bold = false;
    for part in text.split("**") {
        if !part.is_empty() {
            render_text_with_urls(ui, part, bold);
        }
        bold = !bold;
    }
}

fn render_text_with_urls(ui: &mut egui::Ui, text: &str, bold: bool) {
    let normal_col = Color32::from_rgb(203, 213, 225);
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(pos) = rest.find("https://") {
            let before = &rest[..pos];
            if !before.is_empty() {
                let mut rt = RichText::new(before).color(if bold { Color32::WHITE } else { normal_col });
                if bold {
                    rt = rt.strong();
                }
                ui.label(rt);
            }
            let after = &rest[pos..];
            let end = after
                .find(|c: char| c.is_whitespace() || c == ')' || c == ']')
                .unwrap_or(after.len());
            let url = &after[..end];
            ui.hyperlink_to(
                RichText::new(url).color(Color32::from_rgb(56, 189, 248)),
                url,
            );
            rest = &after[end..];
        } else {
            let mut rt = RichText::new(rest).color(if bold { Color32::WHITE } else { normal_col });
            if bold {
                rt = rt.strong();
            }
            ui.label(rt);
            break;
        }
    }
}

fn apply_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(11, 14, 20);
    visuals.panel_fill = Color32::from_rgb(11, 14, 20);
    visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(18, 23, 32);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(26, 34, 48);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(40, 52, 70);
    visuals.widgets.active.bg_fill = Color32::from_rgb(56, 189, 248);
    ctx.set_visuals(visuals);
}
