use crate::config::{
    default_install_root, game_install_dir, load_config, load_installed_state, save_config,
};
use crate::discord::{DiscordPresence, LiveGamePresence};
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
use std::time::{Duration, Instant};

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
        game_name: String,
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
    state_file_path: Option<std::path::PathBuf>,
    last_presence: Option<LiveGamePresence>,
    last_poll: Instant,
    child: Child,
}

struct ToastMessage {
    text: String,
    is_error: bool,
    created_at: Instant,
}

pub struct SubStudioApp {
    config: LauncherConfig,
    saved_install_root: String,
    catalog: Option<GameCatalog>,
    selected_game_id: Option<String>,
    remote_states: HashMap<String, GameRemoteState>,
    installed_states: HashMap<String, InstalledGameState>,
    launcher_update: Option<GitHubRelease>,
    active_progress: Option<(String, ProgressUpdate)>,
    toast: Option<ToastMessage>,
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
        let saved_install_root = config.install_root.clone();
        let (tx, rx) = mpsc::channel();
        let discord = DiscordPresence::new(&config.discord_client_id_override);
        let hero_texture = load_hero_texture(&cc.egui_ctx);

        let mut app = Self {
            config,
            saved_install_root,
            catalog: None,
            selected_game_id: None,
            remote_states: HashMap::new(),
            installed_states: HashMap::new(),
            launcher_update: None,
            active_progress: None,
            toast: None,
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

    fn show_toast(&mut self, text: impl Into<String>, is_error: bool) {
        self.toast = Some(ToastMessage {
            text: text.into(),
            is_error,
            created_at: Instant::now(),
        });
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
        let game_name = game.name.clone();
        self.toast = None;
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
            let _ = tx.send(WorkerEvent::GameInstallFinished {
                game_id,
                game_name,
                result,
            });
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
            self.show_toast(
                format!(
                    "Executable missing at {}. Click Verify or Update.",
                    exe_path.display()
                ),
                true,
            );
            return;
        }

        match Command::new(&exe_path).current_dir(&dir).spawn() {
            Ok(child) => {
                // Switch Discord RPC to the launched game's Application ID (e.g. Project 1v1)
                let game_discord_id = if !game.discord_client_id.trim().is_empty() {
                    game.discord_client_id.trim().to_string()
                } else {
                    self.effective_discord_client_id()
                };
                self.discord.reconfigure(&game_discord_id);
                self.discord.set_playing(&game.name, branch);

                let state_file_path = if !game.discord_state_relpath.trim().is_empty() {
                    std::env::var_os("APPDATA")
                        .map(|appdata| std::path::PathBuf::from(appdata).join(&game.discord_state_relpath))
                } else {
                    None
                };

                self.running_game = Some(RunningGame {
                    game_id: game.id.clone(),
                    state_file_path,
                    last_presence: None,
                    last_poll: Instant::now(),
                    child,
                });
                self.toast = None;
            }
            Err(e) => {
                self.show_toast(format!("Failed to launch {}: {e}", game.name), true);
            }
        }
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        // Auto-dismiss non-error toasts after 4 seconds
        if let Some(t) = &self.toast {
            if !t.is_error {
                let elapsed = t.created_at.elapsed();
                if elapsed >= Duration::from_secs(4) {
                    self.toast = None;
                } else {
                    ctx.request_repaint_after(Duration::from_millis(250));
                }
            }
        }

        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                WorkerEvent::CatalogLoaded { catalog, warning } => {
                    if let Some(w) = warning {
                        self.show_toast(w, false);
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
                WorkerEvent::GameInstallFinished {
                    game_id,
                    game_name,
                    result,
                } => {
                    self.active_progress = None;
                    match result {
                        Ok(inst) => {
                            self.show_toast(
                                format!("{game_name} is up to date ({}).", inst.version_tag),
                                false,
                            );
                            self.installed_states.insert(game_id.clone(), inst);
                            self.verify_reports.remove(&game_id);
                        }
                        Err(e) => self.show_toast(e, true),
                    }
                }
                WorkerEvent::LauncherUpdateFailed(e) => {
                    self.active_progress = None;
                    self.show_toast(format!("Launcher update failed: {e}"), true);
                }
                WorkerEvent::VerifyFinished { game_id, result } => match result {
                    Ok(report) => {
                        if report.is_healthy() {
                            self.show_toast(
                                format!("Verified {} files: OK.", report.ok_count),
                                false,
                            );
                        } else {
                            self.show_toast(
                                format!(
                                    "{} missing, {} corrupted files. Click Repair.",
                                    report.missing.len(),
                                    report.corrupted.len()
                                ),
                                true,
                            );
                        }
                        self.verify_reports.insert(game_id, report);
                    }
                    Err(e) => self.show_toast(e, true),
                },
            }
        }

        if let Some(mut running) = self.running_game.take() {
            match running.child.try_wait() {
                Ok(Some(_)) => {
                    let launcher_id = self.effective_discord_client_id();
                    self.discord.reconfigure(&launcher_id);
                    self.discord.set_browsing();
                }
                Ok(None) => {
                    if running.last_poll.elapsed() >= Duration::from_secs(1) {
                        running.last_poll = Instant::now();
                        if let Some(path) = &running.state_file_path {
                            if let Ok(raw) = std::fs::read_to_string(path) {
                                if let Ok(live) = serde_json::from_str::<LiveGamePresence>(&raw) {
                                    if running.last_presence.as_ref() != Some(&live) {
                                        self.discord.set_live_state(&live);
                                        running.last_presence = Some(live);
                                    }
                                }
                            }
                        }
                    }
                    ctx.request_repaint_after(Duration::from_millis(500));
                    self.running_game = Some(running);
                }
                Err(_) => {
                    let launcher_id = self.effective_discord_client_id();
                    self.discord.reconfigure(&launcher_id);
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

        // Clean sidebar with Submarine logo + active state highlighting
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
                                Color32::from_rgb(26, 36, 52)
                            } else {
                                Color32::TRANSPARENT
                            })
                            .stroke(if is_selected {
                                Stroke::new(1.0_f32, Color32::from_rgb(56, 189, 248))
                            } else {
                                Stroke::NONE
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

                    // Active state highlight for Settings in sidebar
                    let settings_active = matches!(self.active_view, ActiveView::Settings);
                    let settings_btn = egui::Button::new(
                        RichText::new("Settings").color(if settings_active {
                            Color32::WHITE
                        } else {
                            Color32::from_rgb(203, 213, 225)
                        }),
                    )
                    .fill(if settings_active {
                        Color32::from_rgb(26, 36, 52)
                    } else {
                        Color32::from_rgb(22, 28, 38)
                    })
                    .stroke(if settings_active {
                        Stroke::new(1.0_f32, Color32::from_rgb(56, 189, 248))
                    } else {
                        Stroke::NONE
                    });

                    if ui
                        .add_sized([ui.available_width(), 34.0], settings_btn)
                        .clicked()
                    {
                        self.active_view = ActiveView::Settings;
                    }
                    ui.add_space(6.0);

                    if ui
                        .add_sized(
                            [ui.available_width(), 34.0],
                            egui::Button::new("Refresh").fill(Color32::from_rgb(22, 28, 38)),
                        )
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
                match self.active_view {
                    ActiveView::Library => {
                        // Show auto-dismissing toast ONLY on the Library screen
                        if let Some(toast) = &self.toast {
                            let bg = if toast.is_error {
                                Color32::from_rgb(90, 24, 28)
                            } else {
                                Color32::from_rgb(18, 58, 38)
                            };
                            let text = toast.text.clone();
                            let mut dismiss = false;
                            egui::Frame::new()
                                .fill(bg)
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&text).color(Color32::WHITE));
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.small_button("x").clicked() {
                                                    dismiss = true;
                                                }
                                            },
                                        );
                                    });
                                });
                            if dismiss {
                                self.toast = None;
                            }
                            ui.add_space(12.0);
                        }
                        self.render_library(ui, ctx);
                    }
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

        // Hero Banner Art Card with smooth multi-step dark bottom gradient & clean vertical spacing
        let banner_width = ui.available_width();
        let banner_height = 215.0;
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

        // Multi-step smooth dark gradient at bottom of hero banner for crisp text contrast
        let grad_steps = 12;
        let grad_height = 135.0;
        let step_h = grad_height / grad_steps as f32;
        for i in 0..grad_steps {
            let t = (i + 1) as f32 / grad_steps as f32;
            let alpha = (t * t * 225.0) as u8;
            let y0 = banner_rect.bottom() - grad_height + i as f32 * step_h;
            let strip = Rect::from_min_max(
                Pos2::new(banner_rect.left(), y0),
                Pos2::new(banner_rect.right(), y0 + step_h + 1.0),
            );
            ui.painter().rect_filled(
                strip,
                CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(10, 14, 22, alpha),
            );
        }
        ui.painter().rect_stroke(
            banner_rect,
            CornerRadius::same(12),
            Stroke::new(1.0_f32, Color32::from_rgb(40, 52, 70)),
            egui::StrokeKind::Inside,
        );

        // Top-down text layout pinned cleanly to bottom of banner (zero overlap!)
        let text_rect = Rect::from_min_max(
            Pos2::new(banner_rect.left() + 24.0, banner_rect.bottom() - 88.0),
            Pos2::new(banner_rect.right() - 24.0, banner_rect.bottom() - 14.0),
        );
        let mut child_ui = ui.new_child(egui::UiBuilder::new().max_rect(text_rect));
        child_ui.vertical(|ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(&game.name)
                        .size(30.0)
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
                        .fill(Color32::from_rgba_unmultiplied(15, 23, 42, 220))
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
            ui.add_space(6.0);
            ui.label(
                RichText::new(&game.tagline)
                    .size(13.5)
                    .color(Color32::from_rgb(210, 220, 232)),
            );
        });

        ui.add_space(16.0);

        // Primary Action Bar: Play/Install/Update + matching 46x46 square "..." button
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

        let btn_h = 46.0;
        ui.horizontal(|ui| {
            if is_running {
                ui.add_enabled(
                    false,
                    egui::Button::new(RichText::new("Running...").size(16.0).strong())
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(185.0, btn_h)),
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
                            .min_size(Vec2::new(185.0, btn_h)),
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
                            .min_size(Vec2::new(185.0, btn_h)),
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
                        .min_size(Vec2::new(185.0, btn_h)),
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
                        .min_size(Vec2::new(185.0, btn_h)),
                );
            }

            ui.add_space(6.0);

            // Square 46x46 "..." options button matching Play button height
            let popup_id = ui.make_persistent_id(format!("game_opts_{}", game.id));
            let more_resp = ui.add(
                egui::Button::new(RichText::new("...").size(18.0).strong())
                    .corner_radius(CornerRadius::same(8))
                    .min_size(Vec2::new(btn_h, btn_h)),
            );
            if more_resp.clicked() {
                ui.memory_mut(|mem| mem.toggle_popup(popup_id));
            }
            egui::popup_below_widget(
                ui,
                popup_id,
                &more_resp,
                egui::PopupCloseBehavior::CloseOnClickOutside,
                |ui| {
                    ui.set_min_width(210.0);
                    ui.label(
                        RichText::new("Beta / Branch")
                            .size(11.0)
                            .strong()
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    for b in &remote.branches {
                        let is_cur = *b == remote.selected_branch;
                        let label = if *b == game.default_branch {
                            format!("{b} (Stable)")
                        } else {
                            format!("{b} (Beta)")
                        };
                        if ui.selectable_label(is_cur, label).clicked() {
                            self.refresh_game_metadata(&game, Some(b.clone()), ctx.clone());
                            ui.memory_mut(|mem| mem.close_popup());
                        }
                    }

                    if installed.is_some() {
                        ui.separator();
                        if ui.button("Open Install Folder").clicked() {
                            let _ = open::that(game_install_dir(&self.config, &game.id));
                            ui.memory_mut(|mem| mem.close_popup());
                        }
                        if ui.button("Verify Files").clicked() {
                            self.start_verify(game.id.clone(), ctx.clone());
                            ui.memory_mut(|mem| mem.close_popup());
                        }
                        ui.separator();
                        if ui
                            .button(
                                RichText::new("Uninstall")
                                    .color(Color32::from_rgb(248, 113, 113)),
                            )
                            .clicked()
                        {
                            match uninstall_game(&self.config, &game.id) {
                                Ok(()) => {
                                    self.installed_states.remove(&game.id);
                                    self.verify_reports.remove(&game.id);
                                    self.show_toast(format!("Uninstalled {}.", game.name), false);
                                }
                                Err(e) => self.show_toast(e, true),
                            }
                            ui.memory_mut(|mem| mem.close_popup());
                        }
                    }
                },
            );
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

        // Clean Patch Notes panel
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

        let dirty = self.config.install_root.trim() != self.saved_install_root.trim();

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
                            if save_config(&self.config).is_ok() {
                                self.saved_install_root = self.config.install_root.clone();
                                self.refresh_all(ctx.clone());
                            }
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
                        .add_enabled(
                            dirty,
                            egui::Button::new(
                                RichText::new("Save Changes")
                                    .size(14.5)
                                    .strong()
                                    .color(if dirty {
                                        Color32::from_rgb(15, 23, 42)
                                    } else {
                                        Color32::from_rgb(100, 116, 139)
                                    }),
                            )
                            .corner_radius(CornerRadius::same(8))
                            .fill(if dirty {
                                Color32::from_rgb(56, 189, 248)
                            } else {
                                Color32::from_rgb(30, 38, 52)
                            })
                            .min_size(Vec2::new(148.0, 40.0)),
                        )
                        .clicked()
                    {
                        match save_config(&self.config) {
                            Ok(()) => {
                                self.saved_install_root = self.config.install_root.clone();
                                self.refresh_all(ctx.clone());
                            }
                            Err(e) => self.show_toast(e, true),
                        }
                    }
                    ui.add_space(8.0);
                    let default_path = default_install_root().to_string_lossy().to_string();
                    let is_default = self.config.install_root.trim() == default_path.trim();
                    if ui
                        .add_enabled(
                            !is_default,
                            egui::Button::new(RichText::new("Reset to Default").size(14.5))
                                .corner_radius(CornerRadius::same(8))
                                .min_size(Vec2::new(148.0, 40.0)),
                        )
                        .clicked()
                    {
                        self.config.install_root = default_path;
                        if save_config(&self.config).is_ok() {
                            self.saved_install_root = self.config.install_root.clone();
                            self.refresh_all(ctx.clone());
                        }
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
    p.line_segment([Pos2::new(cx, cy - 8.5), Pos2::new(cx, cy - 4.0)], Stroke::new(2.0_f32, cyan));
    p.line_segment([Pos2::new(cx, cy - 8.5), Pos2::new(cx + 3.5, cy - 8.5)], Stroke::new(2.0_f32, cyan));
    p.rect_filled(
        Rect::from_center_size(Pos2::new(cx, cy - 3.5), Vec2::new(7.0, 3.5)),
        CornerRadius::same(1),
        cyan,
    );
    p.rect_filled(
        Rect::from_center_size(Pos2::new(cx, cy + 1.0), Vec2::new(17.0, 6.5)),
        CornerRadius::same(3),
        Color32::WHITE,
    );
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
                ui.style_mut().spacing.item_spacing.x = 0.0;
                ui.label(RichText::new("  *  ").color(cyan));
                render_inline_markdown(ui, item);
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.style_mut().spacing.item_spacing.x = 0.0;
                render_inline_markdown(ui, line);
            });
        }
    }
}

fn render_inline_markdown(ui: &mut egui::Ui, text: &str) {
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
            let link_label = if url.contains("/compare/") {
                "View full changelog on GitHub"
            } else {
                url
            };
            ui.hyperlink_to(
                RichText::new(link_label).color(Color32::from_rgb(56, 189, 248)),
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
