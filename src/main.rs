#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, ensure};
use eframe::egui::{self, Align, Color32, Frame, Layout, RichText, TextEdit, ViewportCommand};
use locknote::{Note, Notes, Vault};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

const ACCENT: Color32 = Color32::from_rgb(126, 232, 191);
const MUTED: Color32 = Color32::from_rgb(161, 173, 180);
const ERROR: Color32 = Color32::from_rgb(255, 159, 148);
const SURFACE: Color32 = Color32::from_rgb(21, 28, 31);
const SYSTEM_KEYRING: bool = cfg!(any(target_os = "linux", target_os = "macos", windows));

fn main() -> eframe::Result {
    let icon = std::sync::Arc::new(app_icon());
    eframe::run_native(
        "Locknote",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_app_id("locknote")
                .with_icon(icon.clone())
                .with_inner_size([1020.0, 680.0])
                .with_min_inner_size([680.0, 480.0]),
            ..Default::default()
        },
        Box::new(move |creation| {
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = SURFACE;
            visuals.window_fill = Color32::from_rgb(26, 36, 39);
            visuals.extreme_bg_color = Color32::from_rgb(15, 22, 25);
            visuals.selection.bg_fill = Color32::from_rgb(36, 99, 81);
            creation.egui_ctx.set_visuals(visuals);
            creation.egui_ctx.style_mut(|style| {
                style.spacing.item_spacing = egui::vec2(10.0, 10.0);
                style.spacing.button_padding = egui::vec2(12.0, 7.0);
            });
            Ok(Box::new(Locknote::new_with_path(
                locknote::default_vault_path(),
                &creation.egui_ctx,
                &icon,
            )))
        }),
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Finish {
    Lock,
    Close,
}

struct Session {
    vault: Vault,
    notes: Notes,
    revision: u64,
    committed: u64,
    first_edit: Instant,
    last_edit: Instant,
    saving: Option<(u64, Receiver<Result<()>>)>,
    error: Option<String>,
}

impl Session {
    fn new(vault: Vault, notes: Notes) -> Self {
        let now = Instant::now();
        Self {
            vault,
            notes,
            revision: 0,
            committed: 0,
            first_edit: now,
            last_edit: now,
            saving: None,
            error: None,
        }
    }

    fn dirty(&self) -> bool {
        self.revision != self.committed
    }

    fn edited(&mut self) {
        let now = Instant::now();
        if !self.dirty() {
            self.first_edit = now;
        }
        self.last_edit = now;
        self.revision += 1;
    }

    fn start_save(&mut self, ctx: &egui::Context) {
        if !self.dirty() || self.saving.is_some() {
            return;
        }
        self.error = None;
        let job = self
            .vault
            .prepare_save(&self.notes)
            .and_then(|snapshot| worker(ctx, move || snapshot.commit()));
        match job {
            Ok(receiver) => self.saving = Some((self.revision, receiver)),
            Err(error) => self.error = Some(format!("{error:#}")),
        }
    }

    fn poll_save(&mut self) {
        if let Some((revision, receiver)) = &self.saving
            && let Some(result) = completed(receiver)
        {
            match result {
                Ok(()) => self.committed = *revision,
                Err(error) => self.error = Some(format!("{error:#}")),
            }
            self.saving = None;
        }
    }

    fn status(&self) -> (&str, Color32) {
        if self.error.is_some() {
            ("Save failed", ERROR)
        } else if self.saving.is_some() {
            ("Saving…", MUTED)
        } else if self.dirty() {
            ("Unsaved changes", MUTED)
        } else {
            ("Saved locally", ACCENT)
        }
    }
}

struct Authenticated {
    session: Session,
    keyring_warning: Option<String>,
}

struct PassphraseLookup {
    result: Receiver<Result<Option<Zeroizing<String>>>>,
    requested: bool,
}

struct Locknote {
    path: Result<PathBuf>,
    logo: egui::TextureHandle,
    session: Option<Session>,
    password: PassphraseEntry,
    confirmation: PassphraseEntry,
    auth: Option<Receiver<Result<Authenticated>>>,
    auth_error: Option<String>,
    remember_passphrase: bool,
    autofill_attempted: bool,
    passphrase_lookup: Option<PassphraseLookup>,
    keyring_warning: Option<String>,
    locked_action: Option<Receiver<Result<Option<String>>>>,
    locked_notice: Option<(String, bool)>,
    restoring: bool,
    file_path: String,
    selected: Option<Uuid>,
    search: Zeroizing<String>,
    delete: Option<Uuid>,
    finish: Option<Finish>,
    allow_close: bool,
    last_input: Instant,
    auto_lock: u64,
    settings: bool,
    backup: Option<PathBuf>,
    message: Option<(String, bool)>,
}

impl Locknote {
    fn new_with_path(path: Result<PathBuf>, ctx: &egui::Context, icon: &egui::IconData) -> Self {
        let auto_lock = path
            .as_ref()
            .ok()
            .map_or(5, |path| locknote::load_auto_lock(path));
        Self {
            path,
            logo: ctx.load_texture(
                "Locknote logo",
                egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                ),
                egui::TextureOptions::LINEAR,
            ),
            session: None,
            password: PassphraseEntry::default(),
            confirmation: PassphraseEntry::default(),
            auth: None,
            auth_error: None,
            remember_passphrase: false,
            autofill_attempted: false,
            passphrase_lookup: None,
            keyring_warning: None,
            locked_action: None,
            locked_notice: None,
            restoring: false,
            file_path: String::new(),
            selected: None,
            search: Zeroizing::default(),
            delete: None,
            finish: None,
            allow_close: false,
            last_input: Instant::now(),
            auto_lock,
            settings: false,
            backup: None,
            message: None,
        }
    }

    fn submit_unlock(&mut self, ctx: &egui::Context, exists: bool) {
        if self.lock_screen_busy() {
            return;
        }
        let Ok(path) = &self.path else { return };
        self.auth_error = None;
        if self.password.text.is_empty() {
            self.auth_error = Some("Enter a passphrase.".into());
            return;
        }
        if !exists
            && !self.restoring
            && (*self.password.text != *self.confirmation.text
                || self.password.text.chars().count() < 12)
        {
            self.auth_error =
                Some("Use at least 12 characters and enter the same passphrase twice.".into());
            return;
        }
        let path = path.clone();
        let restoring = self.restoring;
        let source = PathBuf::from(&self.file_path);
        let password = self.password.take();
        self.passphrase_lookup = None;
        let remember = std::mem::take(&mut self.remember_passphrase);
        self.confirmation.clear();
        self.locked_notice = None;
        clear_gui_secrets(ctx);
        match worker(ctx, move || {
            let (vault, notes) = if exists {
                Vault::open(&path, &password)?
            } else if restoring {
                ensure!(
                    source.is_absolute(),
                    "Enter the full path to the encrypted backup."
                );
                Vault::restore(&path, &source, &password)?
            } else {
                (Vault::create(&path, &password)?, Notes::default())
            };
            let keyring_warning = if remember {
                keyring_entry(vault.id())
                    .and_then(|entry| {
                        entry
                            .set_password(&password)
                            .context("Could not save to the system keyring")
                    })
                    .err()
                    .map(|error| format!("Passphrase was not saved. {error:#}"))
            } else {
                None
            };
            Ok(Authenticated {
                session: Session::new(vault, notes),
                keyring_warning,
            })
        }) {
            Ok(receiver) => self.auth = Some(receiver),
            Err(error) => self.auth_error = Some(error.to_string()),
        }
    }

    fn fill_saved_passphrase(&mut self, ctx: &egui::Context, requested: bool) {
        if self.lock_screen_busy() || self.passphrase_lookup.is_some() {
            return;
        }
        let Ok(path) = &self.path else { return };
        let path = path.clone();
        self.autofill_attempted = true;
        match worker(ctx, move || {
            let entry = keyring_entry(locknote::vault_id(&path)?)?;
            match entry.get_password() {
                Ok(password) => Ok(Some(Zeroizing::new(password))),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => Err(error).context("Could not read the system keyring"),
            }
        }) {
            Ok(result) => self.passphrase_lookup = Some(PassphraseLookup { result, requested }),
            Err(error) if requested => self.auth_error = Some(error.to_string()),
            Err(_) => {}
        }
    }

    fn finish_passphrase_fill(&mut self, ctx: &egui::Context) {
        let Some(lookup) = &self.passphrase_lookup else {
            return;
        };
        let Some(result) = completed(&lookup.result) else {
            return;
        };
        let requested = lookup.requested;
        self.passphrase_lookup = None;
        if !self.password.text.is_empty() {
            return;
        }

        match result {
            Ok(Some(password)) => {
                self.password.text = password;
                self.password.visible = false;
                self.auth_error = None;
            }
            Ok(None) if requested => {
                self.auth_error = Some("There is no saved passphrase for this vault.".into());
            }
            Err(error) if requested => self.auth_error = Some(format!("{error:#}")),
            _ => {}
        }
        ctx.request_repaint();
    }

    fn start_locked_action(
        &mut self,
        ctx: &egui::Context,
        action: impl FnOnce(PathBuf) -> Result<Option<String>> + Send + 'static,
    ) {
        if self.lock_screen_busy() {
            return;
        }
        let Ok(path) = &self.path else { return };
        let path = path.clone();
        self.locked_notice = None;
        self.auth_error = None;
        self.password.visible = false;
        match worker(ctx, move || action(path)) {
            Ok(receiver) => self.locked_action = Some(receiver),
            Err(error) => self.locked_notice = Some((error.to_string(), true)),
        }
    }

    fn lock_screen_busy(&self) -> bool {
        self.auth.is_some() || self.locked_action.is_some()
    }

    fn request_finish(&mut self, ctx: &egui::Context, finish: Finish) {
        self.finish = Some(finish);
        self.password.clear();
        self.remember_passphrase = false;
        self.keyring_warning = None;
        self.search.zeroize();
        self.delete = None;
        self.settings = false;
        self.backup = None;
        self.message = None;
        self.file_path.clear();
        clear_gui_secrets(ctx);
        ctx.request_repaint();
    }

    fn close_or_lock(&mut self, ctx: &egui::Context) {
        let finish = self.finish.take();
        self.session = None;
        self.auth_error = None;
        self.restoring = false;
        self.selected = None;
        self.password.clear();
        self.autofill_attempted = false;
        clear_gui_secrets(ctx);
        if finish == Some(Finish::Close) {
            self.allow_close = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn tick(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.locked_action.as_ref().and_then(completed) {
            self.locked_action = None;
            self.locked_notice = match result {
                Ok(message) => message.map(|message| (message, false)),
                Err(error) => Some((format!("{error:#}"), true)),
            };
        }
        if let Some(result) = self.auth.as_ref().and_then(completed) {
            self.auth = None;
            match result {
                Ok(Authenticated {
                    session,
                    keyring_warning,
                }) => {
                    self.selected = session.notes.notes.last().map(|note| note.id);
                    self.session = Some(session);
                    self.keyring_warning = keyring_warning;
                    self.last_input = Instant::now();
                    self.restoring = false;
                    self.file_path.clear();
                }
                Err(error) => self.auth_error = Some(format!("{error:#}")),
            }
        }
        if ctx.input(|input| input.viewport().close_requested()) && !self.allow_close {
            if self.session.is_some() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.request_finish(ctx, Finish::Close);
            } else if self.locked_action.is_some() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            }
        }
        if self.session.is_none() {
            return;
        }
        let timeout = Duration::from_secs(self.auto_lock * 60);
        if self.finish.is_none() {
            if self.last_input.elapsed() >= timeout {
                self.request_finish(ctx, Finish::Lock);
            } else {
                if ctx.input(|input| input.focused && !input.events.is_empty()) {
                    self.last_input = Instant::now();
                }
                ctx.request_repaint_after(timeout.saturating_sub(self.last_input.elapsed()));
            }
        }
        let session = self.session.as_mut().unwrap();
        session.poll_save();
        if session.dirty() && session.error.is_none() && session.saving.is_none() {
            let wait = Duration::from_secs(1)
                .saturating_sub(session.last_edit.elapsed())
                .min(Duration::from_secs(5).saturating_sub(session.first_edit.elapsed()));
            if wait.is_zero() || self.finish.is_some() || self.backup.is_some() {
                session.start_save(ctx);
            } else {
                ctx.request_repaint_after(wait);
            }
        }
        if session.error.is_none() && !session.dirty() && session.saving.is_none() {
            if self.finish.is_some() {
                self.close_or_lock(ctx);
            } else if let Some(path) = self.backup.take() {
                self.message = Some(match session.vault.backup(&path) {
                    Ok(()) => (
                        format!("Encrypted backup saved to {}", path.display()),
                        false,
                    ),
                    Err(error) => (error.to_string(), true),
                });
            }
        } else if session.error.is_some() {
            self.backup = None;
        }
    }

    fn unlock_ui(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(50.0);
                brand(ui, &self.logo);
                ui.add_space(24.0);
                let Ok(path) = &self.path else {
                    ui.colored_label(ERROR, self.path.as_ref().unwrap_err().to_string());
                    return;
                };
                let exists = path.exists();
                if exists && SYSTEM_KEYRING && !self.autofill_attempted && self.password.text.is_empty() {
                    self.fill_saved_passphrase(ctx, false);
                }
                let title = if exists {
                    "Unlock your notes"
                } else if self.restoring {
                    "Restore a vault"
                } else {
                    "Create your vault"
                };
                ui.heading(title);
                ui.label(RichText::new("Your notes are encrypted on this device.").color(MUTED));
                ui.add_space(9.0);
                ui.add_enabled_ui(!self.lock_screen_busy(), |ui| {
                    if self.restoring && !exists {
                        ui.add(
                            TextEdit::singleline(&mut self.file_path)
                                .hint_text("Full path to backup.locknote")
                                .desired_width(360.0),
                        );
                    }
                    let password = self.password.show(ui, "Vault passphrase");
                    if password.changed() {
                        self.autofill_attempted = true;
                        self.passphrase_lookup = None;
                    }
                    let confirm = if !exists && !self.restoring {
                        Some(self.confirmation.show(ui, "Confirm passphrase"))
                    } else {
                        None
                    };
                    let enter = (password.lost_focus()
                        || confirm.is_some_and(|response| response.lost_focus()))
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    if SYSTEM_KEYRING {
                        ui.checkbox(&mut self.remember_passphrase, "Remember passphrase on this device")
                            .on_hover_text("Save in your operating system's keyring.");
                        if self.remember_passphrase {
                            ui.label("Anyone who can use your unlocked system keyring can open this vault.");
                        }
                    }
                    if ui
                        .button(if exists {
                            "Unlock"
                        } else if self.restoring {
                            "Restore backup"
                        } else {
                            "Create vault"
                        })
                        .clicked()
                        || enter
                    {
                        self.submit_unlock(ctx, exists);
                    }
                    if exists {
                        if SYSTEM_KEYRING {
                            if ui.add_enabled(
                                self.password.text.is_empty() && self.passphrase_lookup.is_none(),
                                egui::Button::new("Fill saved passphrase"),
                            ).clicked() {
                                self.fill_saved_passphrase(ctx, true);
                            }
                            if ui.link("Forget saved passphrase").clicked() {
                                self.password.clear();
                                self.passphrase_lookup = None;
                                self.autofill_attempted = true;
                                clear_gui_secrets(ctx);
                                self.start_locked_action(ctx, forget_passphrase);
                            }
                        }
                        ui.add_space(8.0);
                        if ui.button("Save Backup…").on_hover_text("Copy the encrypted vault to a folder without unlocking it.").clicked() {
                            let mut dialog = rfd::FileDialog::new()
                                .set_parent(frame)
                                .set_title("Choose a folder for the encrypted backup");
                            if let Some(dirs) = directories::UserDirs::new() {
                                let start = dirs.document_dir().filter(|path| path.is_dir())
                                    .unwrap_or_else(|| dirs.home_dir());
                                dialog = dialog.set_directory(start);
                            }
                            self.start_locked_action(ctx, move |path| choose_locked_backup(dialog, path));
                        }
                    }
                    if !exists
                        && ui
                            .link(if self.restoring {
                                "Create a new vault"
                            } else {
                                "Restore an encrypted backup"
                            })
                            .clicked()
                    {
                        self.restoring = !self.restoring;
                        self.auth_error = None;
                        self.password.clear();
                        self.confirmation.clear();
                        self.remember_passphrase = false;
                        clear_gui_secrets(ctx);
                    }
                });
                if self.lock_screen_busy() {
                    ui.spinner();
                }
                if let Some(error) = &self.auth_error {
                    ui.colored_label(ERROR, error);
                }
                if let Some((message, failed)) = &self.locked_notice {
                    ui.colored_label(if *failed { ERROR } else { ACCENT }, message);
                }
            });
        });
    }

    fn pending_lock_ui(&mut self, ctx: &egui::Context) {
        let Some(session) = &mut self.session else {
            return;
        };
        let mut discard = false;
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(60.0);
                brand(ui, &self.logo);
                if let Some(error) = &session.error {
                    ui.heading("Unsaved changes");
                    ui.label("Your notes are hidden. Retry saving or discard the unsaved edits to finish locking.");
                    ui.colored_label(ERROR, error);
                    if ui.button("Retry save").clicked() {
                        session.start_save(ctx);
                    }
                    if ui.button("Discard unsaved edits").clicked() {
                        discard = true;
                    }
                    ui.add_space(10.0);
                    self.password.show(ui, "Passphrase to return to notes");
                    if ui.button("Return to notes").clicked() {
                        let password = self.password.take();
                        self.auth_error = session.vault.check_passphrase(&password).err().map(|e| e.to_string());
                        clear_gui_secrets(ctx);
                        if self.auth_error.is_none() {
                            self.finish = None;
                            self.last_input = Instant::now();
                        }
                    }
                    if let Some(error) = &self.auth_error {
                        ui.colored_label(ERROR, error);
                    }
                } else {
                    ui.heading("Saving before locking…");
                    ui.spinner();
                }
            });
        });
        if discard {
            self.close_or_lock(ctx);
        }
    }

    fn notes_ui(&mut self, ctx: &egui::Context) {
        let session = self.session.as_mut().unwrap();
        let mut lock = false;
        egui::TopBottomPanel::top("toolbar")
            .frame(Frame::new().fill(SURFACE).inner_margin(14))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    brand(ui, &self.logo);
                    let (status, color) = session.status();
                    ui.label(RichText::new(status).size(13.0).color(color));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        lock = ui.button("Lock").clicked();
                        if ui.button("Settings").clicked() {
                            self.settings = !self.settings;
                        }
                        if ui.button("Save").clicked() {
                            session.start_save(ctx);
                        }
                    });
                });
            });
        if lock {
            self.request_finish(ctx, Finish::Lock);
            return;
        }
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::S)) {
            session.start_save(ctx);
        }

        egui::SidePanel::left("notes")
            .default_width(246.0)
            .width_range(210.0..=350.0)
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(26, 36, 39))
                    .inner_margin(16),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("Notes");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("+ New note").clicked() {
                            let note = Note::new();
                            self.selected = Some(note.id);
                            self.search.zeroize();
                            session.notes.notes.push(note);
                            session.edited();
                        }
                    });
                });
                ui.add(
                    TextEdit::singleline(&mut *self.search)
                        .hint_text("Search notes")
                        .desired_width(f32::INFINITY),
                );
                ui.separator();
                let query = Zeroizing::new(self.search.trim().to_lowercase());
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let mut matches = 0;
                    for note in session.notes.notes.iter().rev() {
                        if !query.is_empty() && !matches_query(note, &query) {
                            continue;
                        }
                        matches += 1;
                        let title = note.label();
                        let response = ui.add_sized(
                            [ui.available_width(), 34.0],
                            egui::Button::selectable(self.selected == Some(note.id), title)
                                .truncate(),
                        );
                        if response.clicked() {
                            self.selected = Some(note.id);
                            self.delete = None;
                        }
                    }
                    if matches == 0 {
                        ui.label(
                            RichText::new(if query.is_empty() {
                                "No notes yet"
                            } else {
                                "No matching notes"
                            })
                            .color(MUTED),
                        );
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(Frame::new().fill(SURFACE).inner_margin(24))
            .show(ctx, |ui| {
                if let Some(error) = &session.error {
                    ui.colored_label(ERROR, error);
                }
                if let Some(warning) = &self.keyring_warning {
                    ui.colored_label(ERROR, warning);
                    if ui.small_button("Dismiss").clicked() {
                        self.keyring_warning = None;
                    }
                }
                if self.settings {
                    ui.heading("Settings");
                    let previous_timeout = self.auto_lock;
                    egui::ComboBox::from_label("Auto-lock after")
                        .selected_text(format!("{} min", self.auto_lock))
                        .show_ui(ui, |ui| {
                            for minutes in [1, 5, 15, 30] {
                                ui.selectable_value(
                                    &mut self.auto_lock,
                                    minutes,
                                    format!("{minutes} min"),
                                );
                            }
                        });
                    if self.auto_lock != previous_timeout {
                        self.last_input = Instant::now();
                        if let Err(error) =
                            locknote::save_auto_lock(session.vault.path(), self.auto_lock)
                        {
                            self.message = Some((error.to_string(), true));
                        }
                    }
                    ui.add_space(12.0);
                    ui.label("Data file");
                    ui.monospace(session.vault.path().display().to_string());
                    if ui.button("Open Data Folder").clicked()
                        && let Err(error) = open_folder(session.vault.path().parent().unwrap())
                    {
                        self.message = Some((error.to_string(), true));
                    }
                    ui.add_space(12.0);
                    ui.label("Encrypted backup");
                    ui.add(
                        TextEdit::singleline(&mut self.file_path)
                            .hint_text("Full path to a new backup.locknote")
                            .desired_width(f32::INFINITY),
                    );
                    if ui
                        .add_enabled(self.backup.is_none(), egui::Button::new("Save Backup"))
                        .clicked()
                    {
                        if self.file_path.trim().is_empty() {
                            self.message = Some(("Enter a destination path.".into(), true));
                        } else {
                            self.message = None;
                            self.backup = Some(PathBuf::from(self.file_path.trim()));
                            session.start_save(ctx);
                            ctx.request_repaint();
                        }
                    }
                    if self.backup.is_some() {
                        ui.label("Preparing encrypted backup…");
                    }
                    if let Some((message, failed)) = &self.message {
                        ui.colored_label(if *failed { ERROR } else { ACCENT }, message);
                    }
                    return;
                }
                let Some(index) = session
                    .notes
                    .notes
                    .iter()
                    .position(|note| Some(note.id) == self.selected)
                else {
                    ui.vertical_centered(|ui| {
                        ui.add_space(98.0);
                        ui.heading("Your notebook");
                        ui.label("Create a note or select one from the sidebar.");
                    });
                    return;
                };
                let note = &mut session.notes.notes[index];
                let mut remove = false;
                ui.horizontal(|ui| {
                    if self.delete == Some(note.id) {
                        ui.label("Delete this note?");
                        remove = ui.button("Delete note").clicked();
                        if ui.button("Cancel").clicked() {
                            self.delete = None;
                        }
                    } else if ui.button("Delete…").clicked() {
                        self.delete = Some(note.id);
                    }
                });
                if remove {
                    session.notes.notes.remove(index);
                    self.selected = session.notes.notes.last().map(|note| note.id);
                    self.delete = None;
                    clear_gui_secrets(ctx);
                    session.edited();
                    return;
                }
                let title = ui.add(
                    TextEdit::singleline(&mut note.title)
                        .id_source(("title", note.id))
                        .font(egui::TextStyle::Heading)
                        .hint_text("Untitled")
                        .char_limit(512)
                        .desired_width(f32::INFINITY),
                );
                ui.separator();
                let mut body_changed = false;
                egui::ScrollArea::vertical().show(ui, |ui| {
                    body_changed = ui
                        .add_sized(
                            [ui.available_width(), ui.available_height().max(170.0)],
                            TextEdit::multiline(&mut note.body)
                                .id_source(("body", note.id))
                                .char_limit(1_000_000)
                                .hint_text("Write your note…")
                                .desired_width(f32::INFINITY),
                        )
                        .changed();
                });
                if title.changed() || body_changed {
                    note.updated_at = locknote::unix_seconds();
                    session.edited();
                }
            });
    }
}

impl eframe::App for Locknote {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.tick(ctx);
        if self.finish.is_some() {
            self.pending_lock_ui(ctx);
        } else if self.session.is_some() {
            self.notes_ui(ctx);
        } else {
            self.unlock_ui(ctx, frame);
            self.finish_passphrase_fill(ctx);
        }
    }
}

fn app_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/locknote.png"))
        .expect("the bundled Locknote icon must be a valid PNG")
}

fn keyring_entry(id: Uuid) -> Result<keyring::Entry> {
    ensure!(
        SYSTEM_KEYRING,
        "No system keyring is available on this platform."
    );
    keyring::Entry::new("Locknote", &format!("vault-{id}"))
        .context("Could not access the system keyring")
}

fn forget_passphrase(path: PathBuf) -> Result<Option<String>> {
    let message = match keyring_entry(locknote::vault_id(&path)?)?.delete_credential() {
        Ok(()) => "Removed saved passphrase from the system keyring.",
        Err(keyring::Error::NoEntry) => "There is no saved passphrase for this vault.",
        Err(error) => return Err(error).context("Could not remove the saved passphrase"),
    };
    Ok(Some(message.into()))
}

fn choose_locked_backup(dialog: rfd::FileDialog, path: PathBuf) -> Result<Option<String>> {
    let Some(folder) = dialog.pick_folder() else {
        return Ok(None);
    };
    let suffix = Uuid::new_v4().simple().to_string();
    let name = format!(
        "locknote-backup-{}-{}.locknote",
        locknote::unix_seconds(),
        &suffix[..8]
    );
    let destination = folder.join(name);
    locknote::backup_locked(&path, &destination)?;
    Ok(Some(format!(
        "Encrypted backup saved to {}",
        destination.display()
    )))
}

fn brand(ui: &mut egui::Ui, logo: &egui::TextureHandle) {
    let title = egui::RichText::new("Locknote")
        .size(24.0)
        .strong()
        .color(ACCENT);
    let title = egui::WidgetText::from(title).into_galley(
        ui,
        None,
        f32::INFINITY,
        egui::TextStyle::Heading,
    );
    let logo_size = egui::Vec2::splat(32.0);
    let width = title.size().x + logo_size.x + ui.spacing().item_spacing.x;
    ui.allocate_ui_with_layout(
        egui::vec2(width, logo_size.y),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.image((logo.id(), logo_size));
            ui.label(title);
        },
    );
}

#[derive(Default)]
struct PassphraseEntry {
    text: Zeroizing<String>,
    visible: bool,
}

impl PassphraseEntry {
    fn clear(&mut self) {
        self.text.zeroize();
        self.visible = false;
    }

    fn take(&mut self) -> Zeroizing<String> {
        self.visible = false;
        std::mem::take(&mut self.text)
    }

    fn show(&mut self, ui: &mut egui::Ui, placeholder: &str) -> egui::Response {
        ui.allocate_ui_with_layout(
            egui::vec2(346.0, 0.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                let mut layouter = |ui: &egui::Ui, buffer: &dyn egui::TextBuffer, _: f32| {
                    let job = egui::text::LayoutJob::simple_singleline(
                        buffer.as_str().to_owned(),
                        egui::TextStyle::Body.resolve(ui.style()),
                        ui.visuals().text_color(),
                    );
                    ui.fonts_mut(|fonts| fonts.layout_job(job))
                };
                let field = TextEdit::singleline(&mut *self.text)
                    .password(true)
                    .char_limit(1024)
                    .hint_text(placeholder)
                    .desired_width(300.0);
                // Only change what is painted. Keep password copy and accessibility handling.
                let response = ui.add(if self.visible {
                    field.layouter(&mut layouter)
                } else {
                    field
                });
                let action = if self.visible {
                    "Hide passphrase"
                } else {
                    "Show passphrase"
                };
                let toggle = ui.add_sized([28.0, response.rect.height()], egui::Button::new(""));
                toggle.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), action)
                });
                eye_icon(ui, &toggle, self.visible);
                if toggle.on_hover_text(action).clicked() {
                    self.visible = !self.visible;
                }
                response
            },
        )
        .inner
    }
}

fn eye_icon(ui: &egui::Ui, response: &egui::Response, revealed: bool) {
    let center = response.rect.center();
    let stroke = ui.style().interact(response).fg_stroke;
    let left = center - egui::vec2(8.0, 0.0);
    let right = center + egui::vec2(8.0, 0.0);
    for offset in [-9.0, 9.0] {
        ui.painter()
            .add(egui::epaint::QuadraticBezierShape::from_points_stroke(
                [left, center + egui::vec2(0.0, offset), right],
                false,
                Color32::TRANSPARENT,
                stroke,
            ));
    }
    ui.painter().circle_stroke(center, 2.1, stroke);
    if revealed {
        ui.painter().line_segment(
            [center - egui::vec2(7.0, 6.0), center + egui::vec2(7.0, 6.0)],
            stroke,
        );
    }
}

fn clear_gui_secrets(ctx: &egui::Context) {
    ctx.memory_mut(|memory| memory.data = Default::default());
}

fn matches_query(note: &Note, query: &str) -> bool {
    Zeroizing::new(note.label().to_lowercase()).contains(query)
        || Zeroizing::new(note.body.to_lowercase()).contains(query)
}

fn worker<T: Send + 'static>(
    ctx: &egui::Context,
    task: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<Receiver<Result<T>>> {
    let (sender, receiver) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::Builder::new().spawn(move || {
        let _ = sender.send(task());
        ctx.request_repaint();
    })?;
    Ok(receiver)
}

fn completed<T>(receiver: &Receiver<Result<T>>) -> Option<Result<T>> {
    match receiver.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Disconnected) => {
            Some(Err(anyhow!("The background task stopped unexpectedly.")))
        }
        Err(TryRecvError::Empty) => None,
    }
}

fn open_folder(path: &std::path::Path) -> Result<()> {
    let command = if cfg!(target_os = "windows") {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(command).arg(path).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_passphrase_fills_a_masked_field_without_unlocking() -> Result<()> {
        let context = egui::Context::default();
        let mut app = Locknote::new_with_path(Ok(PathBuf::new()), &context, &app_icon());
        let (sender, result) = mpsc::channel();
        app.passphrase_lookup = Some(PassphraseLookup {
            result,
            requested: false,
        });
        app.password.visible = true;
        sender.send(Ok(Some(Zeroizing::new(
            "synthetic saved passphrase".into(),
        ))))?;

        app.finish_passphrase_fill(&context);

        assert_eq!(app.password.text.as_str(), "synthetic saved passphrase");
        assert!(!app.password.visible);
        assert!(app.session.is_none());
        assert!(app.auth.is_none());

        let (sender, result) = mpsc::channel();
        app.passphrase_lookup = Some(PassphraseLookup {
            result,
            requested: false,
        });
        app.password.text = Zeroizing::new("manually entered passphrase".into());
        sender.send(Ok(Some(Zeroizing::new("late saved passphrase".into()))))?;

        app.finish_passphrase_fill(&context);
        assert_eq!(app.password.text.as_str(), "manually entered passphrase");
        Ok(())
    }

    #[test]
    fn finishing_an_older_save_keeps_new_edits_pending() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("vault.locknote");
        let vault = Vault::create(&path, "synthetic test passphrase")?;
        let mut session = Session::new(vault, Notes::default());
        session.edited();
        let (sender, receiver) = mpsc::channel();
        session.saving = Some((session.revision, receiver));
        session.edited();
        sender.send(Ok(()))?;
        session.poll_save();
        assert_eq!(session.committed, 1);
        assert_eq!(session.revision, 2);
        assert!(session.dirty());
        Ok(())
    }

    #[test]
    fn a_failed_save_keeps_the_session_hidden_and_the_edit_pending() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("vault.locknote");
        let vault = Vault::create(&path, "synthetic test passphrase")?;
        let mut note = Note::new();
        note.body = "unsaved content".into();

        let context = egui::Context::default();
        let mut app = Locknote::new_with_path(Ok(path), &context, &app_icon());
        let mut session = Session::new(vault, Notes { notes: vec![note] });
        session.edited();
        let (sender, receiver) = mpsc::channel();
        session.saving = Some((session.revision, receiver));
        app.session = Some(session);

        app.request_finish(&context, Finish::Lock);
        sender.send(Err(anyhow!("Synthetic write failure")))?;
        app.tick(&context);
        assert!(app.finish == Some(Finish::Lock));
        let session = app.session.as_ref().unwrap();
        assert_eq!(session.notes.notes[0].body, "unsaved content");
        assert_eq!(session.error.as_deref(), Some("Synthetic write failure"));
        assert!(session.dirty());

        app.close_or_lock(&context);
        assert!(app.session.is_none());
        assert!(
            locknote::recover(
                directory.path().join("vault.locknote").as_path(),
                "synthetic test passphrase"
            )?
            .notes
            .is_empty()
        );
        Ok(())
    }
}
