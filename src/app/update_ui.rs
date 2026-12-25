//! "Check now" at the bottom left, and the window that offers a new version.

use super::*;

use std::sync::atomic::AtomicU64;

use crate::system;
use crate::update::{self, Installable, Outcome, Release};

enum Found {
    Checked { manual: bool, result: Result<Outcome, String> },
    Downloaded(Result<PathBuf, String>),
}

/// "Update now" at work.
enum Step {
    Downloading {
        done: Arc<AtomicU64>,
        size: u64,
        cancel: Arc<AtomicBool>,
    },
    /// Downloaded and checked. Installed once no files are being moved.
    Ready(PathBuf),
    Failed(String),
}

pub struct Updates {
    tx: Sender<Found>,
    rx: Receiver<Found>,
    checking: bool,
    check_now: bool,
    newer: Option<Release>,
    /// The window about the new version is open.
    open: bool,
    step: Option<Step>,
    /// The answer to "Check now", unless there is a newer version.
    note: Option<String>,
}

impl Updates {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Self { tx, rx, checking: false, check_now: false, newer: None, open: false, step: None, note: None }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// At the top left, where it can't be scrolled out of view: a newer version, if there is one.
    pub fn available(&mut self, ui: &mut Ui) {
        let Some(newer) = &self.newer else { return };
        let text = RichText::new(format!("Version {} is available", newer.version));
        let text = text.font(theme::semibold(13.0)).color(theme::p().accent_text);
        let button = egui::Button::new(text).fill(theme::p().accent_bg).corner_radius(8.0);
        let button = button.min_size(Vec2::new(ui.available_width(), 30.0));
        if ui.add(button).on_hover_text("See what's new, and update").clicked() {
            self.open = true;
        }
        ui.add_space(6.0);
    }

    /// At the bottom left: this version, and a button to check for a newer one.
    pub fn sidebar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let weak = |text: &str| RichText::new(text).size(12.0).color(theme::p().text_2);
            ui.label(weak(&format!("Version {}", update::CURRENT)));
            let label = if self.checking { "Checking…" } else { "Check now" };
            let button = egui::Button::new(weak(label).color(theme::p().accent_text)).frame(false);
            if ui.add_enabled(!self.checking, button).on_hover_text("Check for a newer version").clicked() {
                self.check_now = true;
            }
        });
        if let Some(note) = &self.note {
            ui.add(egui::Label::new(RichText::new(note).size(12.0).color(theme::p().text_2)).wrap());
        }
    }

    fn check(&mut self, ctx: &egui::Context, manual: bool) {
        if self.checking {
            return;
        }
        self.checking = true;
        self.note = None;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Found::Checked { manual, result: update::check() });
            ctx.request_repaint();
        });
    }

    fn download(&mut self, ctx: &egui::Context, new: Installable) {
        let (done, cancel) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        self.step = Some(Step::Downloading { done: done.clone(), size: new.size, cancel: cancel.clone() });
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let exe = std::env::current_exe().map_err(|e| e.to_string());
            let result = exe.and_then(|exe| update::download(&new, &exe, &done, &cancel));
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx.send(Found::Downloaded(result));
                ctx.request_repaint();
            } else if let Ok(file) = result {
                let _ = std::fs::remove_file(file); // canceled at the very end
            }
        });
    }

    fn cancel(&mut self) {
        match self.step.take() {
            Some(Step::Downloading { cancel, .. }) => cancel.store(true, Ordering::Relaxed),
            Some(Step::Ready(file)) => drop(std::fs::remove_file(file)),
            _ => {}
        }
    }

    /// Takes in what a check found.
    fn checked(&mut self, manual: bool, result: Result<Outcome, String>) {
        self.checking = false;
        let text = match result {
            Ok(Outcome::Newer(release)) => {
                self.newer = Some(release);
                self.open |= manual;
                return;
            }
            Ok(Outcome::UpToDate { .. }) => format!("You have the latest version ({}).", update::CURRENT),
            Ok(Outcome::NoReleases) => "No releases were found on GitHub.".into(),
            Err(e) => format!("The update check didn't work: {e}"),
        };
        // Nobody asked for the daily check, so it only speaks up about a new version.
        self.note = manual.then_some(text);
    }
}

impl App {
    /// After an update: says so.
    pub fn updated(mut self, updated: bool) -> Self {
        if updated {
            self.message = Some(format!("Updated to version {}.", update::CURRENT));
        }
        self
    }

    pub(super) fn handle_updates(&mut self, ctx: &egui::Context) {
        // Also when the window comes back after days in the tray.
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let due = self.settings.check_updates && self.settings.last_update_check != today;
        let manual = std::mem::take(&mut self.updates.check_now);
        if (due || manual) && !cfg!(test) {
            self.settings.last_update_check = today;
            self.updates.check(ctx, manual);
        }
        while let Ok(found) = self.updates.rx.try_recv() {
            match found {
                Found::Checked { manual, result } => self.updates.checked(manual, result),
                // Dropped if it was canceled meanwhile.
                Found::Downloaded(result) if matches!(self.updates.step, Some(Step::Downloading { .. })) => {
                    self.updates.step = Some(result.map_or_else(Step::Failed, Step::Ready));
                }
                Found::Downloaded(result) => drop(result.map(std::fs::remove_file)),
            }
        }
        if !self.removing()
            && let Some(Step::Ready(file)) = &self.updates.step
        {
            let exe = std::env::current_exe().map_err(|e| e.to_string());
            match exe.and_then(|exe| update::install(&exe, file, update::start_updated)) {
                Ok(()) => {
                    // The new version waits until this one has saved its settings and closed.
                    self.updates.step = None;
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Err(e) => self.updates.step = Some(Step::Failed(e)),
            }
        }
    }

    /// "Version 0.12.0 is available", with what's new.
    pub(super) fn update_window(&mut self, ctx: &egui::Context) {
        let Some(release) = self.updates.newer.as_ref().filter(|_| self.updates.open) else { return };
        #[derive(PartialEq)]
        enum Do {
            Install,
            Download,
            Page,
            Close,
        }
        let mut action = None;
        let installable = release.installable.as_ref().filter(|_| cfg!(windows));
        let failed = matches!(self.updates.step, Some(Step::Failed(_)));
        let frame = Frame::popup(&ctx.global_style()).inner_margin(24.0).corner_radius(12.0);
        egui::Modal::new(egui::Id::unique("update")).frame(frame).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading(format!("Version {} is available", release.version));
            ui.label(RichText::new(format!("You have version {}.", update::CURRENT)).color(theme::p().text_2));
            let notes = plain_notes(&release.notes);
            if !notes.is_empty() {
                ui.add_space(8.0);
                egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| ui.label(notes));
            }
            ui.add_space(12.0);
            match &self.updates.step {
                Some(Step::Downloading { done, size, .. }) => {
                    let done = done.load(Ordering::Relaxed);
                    let part = done as f32 / *size as f32;
                    ui.add(egui::ProgressBar::new(part).fill(theme::p().accent));
                    ui.label(format!("Downloading: {} of {}", super::size(done), super::size(*size)));
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
                Some(Step::Ready(_)) => {
                    ui.label("Downloaded. The app restarts as soon as your files have been moved.");
                }
                Some(Step::Failed(e)) => {
                    let text = format!("The update didn't work: {e}");
                    ui.label(RichText::new(text).color(theme::p().danger));
                }
                None if installable.is_some() && (self.results.is_some() || self.job.is_some()) => {
                    ui.label("The app restarts, which clears the results and ticks. Your settings are kept.");
                }
                None => {}
            }
            if installable.is_none() || failed {
                ui.label(
                    "To update by hand, download the new .exe, choose Exit from the tray icon and replace the old one.",
                );
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let busy = matches!(self.updates.step, Some(Step::Downloading { .. } | Step::Ready(_)));
                if !busy {
                    if installable.is_some() && widgets::primary_button(ui, "Update now").clicked() {
                        action = Some(Do::Install);
                    }
                    let by_hand = (installable.is_none() || failed) && release.download_url.is_some();
                    if by_hand && widgets::ghost_button(ui, "Download").clicked() {
                        action = Some(Do::Download);
                    }
                    if widgets::ghost_button(ui, "Release page").clicked() {
                        action = Some(Do::Page);
                    }
                }
                if widgets::ghost_button(ui, if busy { "Cancel" } else { "Later" }).clicked() {
                    action = Some(Do::Close);
                }
            });
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                action = Some(Do::Close);
            }
        });
        match action {
            Some(Do::Install) => {
                if let Some(new) = installable.cloned() {
                    self.updates.download(ctx, new);
                }
            }
            Some(Do::Download) => system::open_web_page(release.download_url.as_deref().unwrap_or_default()),
            Some(Do::Page) => system::open_web_page(&release.page_url),
            Some(Do::Close) => {
                self.updates.cancel();
                self.updates.open = false;
            }
            None => {}
        }
    }
}

/// Release notes without the marks of Markdown.
fn plain_notes(notes: &str) -> String {
    let line = |line: &str| {
        let line = line.trim_end().trim_start_matches('#').replace("**", "").replace('`', "");
        match line.trim_start().strip_prefix("- ").or(line.trim_start().strip_prefix("* ")) {
            Some(item) => format!("•  {item}"),
            None => line.trim().to_string(),
        }
    };
    notes.trim().lines().map(line).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> Release {
        Release {
            version: "99.0.0".into(),
            title: "v99.0.0".into(),
            notes: "## What's new\n\n- **Faster:** scans take `half` the time.".into(),
            page_url: String::new(),
            download_url: None,
            installable: None,
        }
    }

    #[test]
    fn notes_are_readable() {
        assert_eq!(plain_notes(&release().notes), "What's new\n\n•  Faster: scans take half the time.");
    }

    #[test]
    fn only_a_check_by_hand_speaks_up() {
        let mut u = Updates::new();
        let mut note = |manual, result| {
            u.checked(manual, result);
            u.note.take().unwrap_or_default()
        };
        assert_eq!(note(false, Err("offline".into())), "");
        assert!(note(true, Err("offline".into())).contains("offline"));
        assert_eq!(note(false, Ok(Outcome::NoReleases)), "");
        assert!(note(true, Ok(Outcome::UpToDate { latest: String::new() })).contains("latest"));
        // The daily check shows the button at the top left, not the window.
        u.checked(false, Ok(Outcome::Newer(release())));
        assert!(u.newer.is_some() && !u.open);
        u.checked(true, Ok(Outcome::Newer(release())));
        assert!(u.open);
    }

    #[test]
    fn a_canceled_download_is_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("app.exe.new");
        std::fs::write(&file, "new").unwrap();
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None, None);
        app.updates.tx.send(Found::Downloaded(Ok(file.clone()))).unwrap();
        app.handle_updates(&ctx);
        assert!(app.updates.step.is_none() && !app.quitting);
        assert!(!file.exists(), "nothing is left behind");
    }
}
