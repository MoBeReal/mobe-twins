//! The window: settings on the left, results on the right. Scanning runs on a
//! background thread so the window stays responsive. Closing the window hides it to the
//! system tray (Windows), with the results still there.

mod compare;
mod pick;
mod results;
mod skip_ui;
mod update_ui;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke, Ui, Vec2};
use serde::{Deserialize, Serialize};

use crate::clips;
use crate::content::{self, ExactGroup};
use crate::look::LookResult;
use crate::names::{self, NameOptions, NameResult, SimilarGroup, TypeMatch};
use crate::photos;
use crate::remove::{self, Removal};
use crate::scan::{self, FileEntry, ScanOptions};
use crate::single_instance::{self, Listener, Request};
use crate::theme::{self, ThemeChoice};
use crate::{APP_NAME, ICON_PNG, Progress, decode_png, export, widgets};
use results::{Results, Row, Sort, Tab};

/// A folder to scan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Folder {
    path: PathBuf,
    /// "Never remove from here": its files are compared, but can't be ticked or removed.
    protected: bool,
}

/// Saved between runs.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    /// The protected folders. They stay on the list until they are taken off it.
    protected_folders: Vec<PathBuf>,
    exact: bool,
    names: bool,
    photos: bool,
    /// How alike photos must be, in percent.
    photo_percent: u32,
    videos: bool,
    /// How alike videos must be, in percent.
    video_percent: u32,
    /// How alike names must be, in percent.
    min_percent: u32,
    same_numbers: bool,
    file_types: TypeMatch,
    subfolders: bool,
    skip_hidden: bool,
    /// The skip list: folders, types as they were typed, and how many bytes a file must have.
    skip_folders: Vec<PathBuf>,
    skip_types: String,
    skip_smaller_than: u64,
    hide_exact_in_names: bool,
    /// Folders left empty go to the Recycle Bin with the files.
    remove_empty_folders: bool,
    /// The previews in the Compare view scroll as one.
    scroll_together: bool,
    /// Groups with files in protected folders only are not shown.
    hide_protected: bool,
    /// Closing the window hides it to the tray instead of quitting.
    close_to_tray: bool,
    /// Ask GitHub for a newer version, once a day.
    check_updates: bool,
    /// The day of the last check, as 2026-12-25.
    last_update_check: String,
    theme: ThemeChoice,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            protected_folders: Vec::new(),
            exact: true,
            names: true,
            photos: false,
            photo_percent: 70,
            videos: false,
            // Unrelated videos stay below 10%. Copies with fewer frames a second can be near 60%.
            video_percent: 60,
            min_percent: 85,
            same_numbers: true,
            file_types: TypeMatch::SameKind,
            subfolders: true,
            skip_hidden: true,
            skip_folders: Vec::new(),
            skip_types: String::new(),
            skip_smaller_than: 0,
            hide_exact_in_names: true,
            remove_empty_folders: true,
            scroll_together: true,
            hide_protected: true,
            close_to_tray: true,
            check_updates: true,
            last_update_check: String::new(),
            theme: ThemeChoice::System,
        }
    }
}

impl Settings {
    fn scan_options(&self) -> ScanOptions {
        ScanOptions { subfolders: self.subfolders, skip_hidden: self.skip_hidden }
    }
    /// How alike the files on the tab with photos or videos must be, in percent. `None` if
    /// they aren't compared.
    fn look_percent(&self, tab: Tab) -> Option<u32> {
        match tab {
            Tab::Photos => self.photos.then_some(self.photo_percent),
            Tab::Videos => self.videos.then_some(self.video_percent),
            Tab::Exact | Tab::Names | Tab::Picked => None,
        }
    }
    fn name_options(&self) -> NameOptions {
        NameOptions {
            min_score: self.min_percent as f64 / 100.0,
            same_numbers: self.same_numbers,
            types: self.file_types,
        }
    }
}

enum Outcome {
    Scanned(Box<Results>),
    /// The names were compared again after a setting changed.
    Names(NameResult, NameOptions),
    /// The same for the tab with photos or videos, with how alike they had to be, in percent.
    Look(Tab, LookResult, u32),
    Removed(Removal),
    Failed(String),
    Canceled,
}

/// What reaches the app from outside its window, which may be hidden at that time.
pub enum Wake {
    Show,
    Exit,
    /// The program was started a second time.
    Remote(Request),
}

#[derive(Clone, Copy, PartialEq)]
enum JobKind {
    Scan,
    Names,
    /// Photos or videos.
    Look,
    Remove,
}

/// Fingerprints of photos and videos that were read before.
#[derive(Clone)]
struct Memory {
    photos: Arc<photos::Memory>,
    videos: Arc<clips::Memory>,
}

impl Memory {
    fn new() -> Self {
        let folder = eframe::storage_dir(APP_NAME).filter(|_| !cfg!(test));
        let file = |name: &str| folder.as_ref().map(|d| d.join(name));
        Self {
            photos: Arc::new(photos::Memory::new(file("photo-fingerprints.bin"))),
            videos: Arc::new(clips::Memory::new(file("video-fingerprints.bin"))),
        }
    }

    /// How alike two photos or two videos look, if both were read before.
    fn alike(&self, a: &FileEntry, b: &FileEntry) -> Option<f64> {
        self.photos.alike(a, b).or_else(|| self.videos.alike(a, b))
    }

    /// Finds the similar files of the tab with photos or the one with videos.
    fn find(
        &self,
        tab: Tab,
        files: &[FileEntry],
        percent: u32,
        cancel: &AtomicBool,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> LookResult {
        let min_score = percent as f64 / 100.0;
        match tab {
            Tab::Photos => photos::find(files, min_score, &self.photos, cancel, progress),
            Tab::Videos => clips::find(files, min_score, &self.videos, cancel, progress),
            Tab::Exact | Tab::Names | Tab::Picked => LookResult::default(),
        }
    }
}

/// The work running in the background. At most one at a time.
struct Job {
    kind: JobKind,
    id: u64,
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<Progress>>,
}

pub struct App {
    settings: Settings,
    applied_dark: Option<bool>,
    icon: egui::TextureHandle,
    tx: Sender<(u64, Outcome)>,
    rx: Receiver<(u64, Outcome)>,
    wake: Receiver<Wake>,
    /// Whether there is a tray icon to bring a hidden window back with.
    has_tray: bool,
    #[cfg(windows)]
    _tray: Option<crate::tray::Tray>,
    /// Explorer's right-click menu has an entry for this .exe.
    #[cfg(windows)]
    context_menu: bool,
    /// The app is about to quit, once no files are being moved.
    quitting: bool,
    memory: Memory,
    job: Option<Job>,
    next_id: u64,
    /// The folders to scan, in the order they were added.
    folders: Vec<Folder>,
    results: Option<Results>,
    /// Files chosen by hand are compared. `results` then holds those, not the scan's.
    picked: Option<pick::Picked>,
    /// Ask which files to compare.
    choose_files: bool,
    /// Ask which files to add to the ones that are compared.
    add_files: bool,
    ticked: HashSet<usize>,
    tab: Tab,
    sort: Sort,
    filter: String,
    /// What the list shows; rebuilt when something changed.
    rows: Vec<Row>,
    rows_changed: bool,
    confirm_remove: bool,
    show_notes: bool,
    /// The window with the skip list is open.
    show_skip: bool,
    /// The last thing that happened, at the bottom of the window.
    message: Option<String>,
    /// The file picked in the list or the Compare view (not the same as ticked).
    selected: Option<usize>,
    /// The Compare view is shown in place of the list.
    comparing: bool,
    /// Bring the selected file into view.
    scroll_to_selected: bool,
    /// Scroll the selected file's preview by this many screens.
    scroll_preview: f32,
    scrolls: HashMap<usize, compare::Scroll>,
    /// The filter box has the keyboard, so letters aren't shortcuts.
    filter_focused: bool,
    /// What the list showed last, in list coordinates.
    list_view: Option<egui::Rect>,
    previews: compare::Previews,
    updates: update_ui::Updates,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, folder: Option<PathBuf>, listener: Option<Listener>) -> Self {
        theme::install_fonts(&cc.egui_ctx);
        let settings: Settings = cc.storage.and_then(|s| eframe::get_value(s, eframe::APP_KEY)).unwrap_or_default();
        let folders = settings.protected_folders.iter().map(|p| Folder { path: p.clone(), protected: true }).collect();
        let (rgba, width, height) = decode_png(ICON_PNG);
        let image = egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
        let (tx, rx) = channel();

        let (wake_tx, wake) = channel();
        // Without a tray icon the app still works; closing the window then quits.
        #[cfg(windows)]
        let tray = if cfg!(test) { None } else { crate::tray::Tray::new(&cc.egui_ctx, wake_tx.clone()).ok() };
        #[cfg(windows)]
        let has_tray = tray.is_some();
        #[cfg(not(windows))]
        let has_tray = false;
        if let Some(listener) = listener {
            let ctx = cc.egui_ctx.clone();
            single_instance::serve(listener, move |request| {
                let _ = wake_tx.send(Wake::Remote(request));
                ctx.request_repaint();
            });
        }
        let mut app = Self {
            settings,
            applied_dark: None,
            icon: cc.egui_ctx.load_texture("icon", image, egui::TextureOptions::LINEAR),
            tx,
            rx,
            wake,
            has_tray,
            #[cfg(windows)]
            _tray: tray,
            #[cfg(windows)]
            context_menu: !cfg!(test) && crate::context_menu::is_registered(),
            quitting: false,
            memory: Memory::new(),
            job: None,
            next_id: 0,
            folders,
            results: None,
            picked: None,
            choose_files: false,
            add_files: false,
            ticked: HashSet::new(),
            tab: Tab::Exact,
            sort: Sort::Largest,
            filter: String::new(),
            rows: Vec::new(),
            rows_changed: true,
            confirm_remove: false,
            show_notes: false,
            show_skip: false,
            message: None,
            selected: None,
            comparing: false,
            scroll_to_selected: false,
            scroll_preview: 0.0,
            scrolls: HashMap::new(),
            filter_focused: false,
            list_view: None,
            previews: compare::Previews::new(),
            updates: update_ui::Updates::new(),
        };
        if let Some(folder) = folder {
            app.scan_only(&cc.egui_ctx, folder);
        }
        app
    }

    // ----- background work -----

    /// Starts `work` on its own thread, in place of whatever is running.
    fn start(
        &mut self,
        ctx: &egui::Context,
        kind: JobKind,
        work: impl FnOnce(&AtomicBool, &(dyn Fn(Progress) + Sync)) -> Outcome + Send + 'static,
    ) {
        self.cancel();
        self.next_id += 1;
        let job = Job {
            kind,
            id: self.next_id,
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new(Progress::default())),
        };
        let (id, cancel, progress) = (job.id, job.cancel.clone(), job.progress.clone());
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        self.job = Some(job);
        std::thread::spawn(move || {
            let outcome = work(&cancel, &|p| *progress.lock().unwrap() = p);
            let _ = tx.send((id, outcome));
            ctx.request_repaint();
        });
    }

    fn cancel(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Files are being moved; nothing else may start until that's done.
    fn removing(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.kind == JobKind::Remove)
    }

    fn scanning(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.kind == JobKind::Scan)
    }

    /// Scans this folder together with the protected ones, in place of the other folders.
    fn scan_only(&mut self, ctx: &egui::Context, folder: PathBuf) {
        if self.removing() {
            return;
        }
        self.folders.retain(|f| f.protected);
        self.put_on_list(folder);
        self.scan(ctx);
    }

    /// Adds folders to the list. The first ones are scanned right away. After that it waits for
    /// a click on "Scan", so that more folders can be added first.
    fn add_folders(&mut self, ctx: &egui::Context, folders: Vec<PathBuf>) {
        if self.removing() || folders.is_empty() {
            return;
        }
        let first = self.folders.iter().all(|f| f.protected);
        let added = folders.into_iter().filter(|f| self.put_on_list(f.clone())).count();
        if added == 0 {
            self.message = Some("That folder is already on the list.".into());
        } else if first {
            self.scan(ctx);
        } else {
            self.stop_scan();
            self.message = Some(format!("{} added. Click Scan when the list is complete.", count(added, "folder")));
        }
    }

    /// False if the folder was on the list already.
    fn put_on_list(&mut self, folder: PathBuf) -> bool {
        let folder = std::path::absolute(&folder).unwrap_or(folder);
        let same = |f: &Folder| scan::is_inside(&f.path, &folder) && scan::is_inside(&folder, &f.path);
        if self.folders.iter().any(same) {
            return false;
        }
        // Taken off the list and added again: still protected in the results that are shown.
        let protected = self.scan_results().is_some_and(|r| r.protects(&folder));
        self.folders.push(Folder { path: folder, protected });
        self.remember_protected();
        true
    }

    /// Takes a folder off the list. Results that are shown stay as they are, and so does the
    /// protection of the files in them.
    fn drop_folder(&mut self, n: usize) {
        if self.removing() {
            return;
        }
        self.folders.remove(n);
        self.remember_protected();
        self.stop_scan();
    }

    /// Turns "Never remove from here" on or off. This also counts for the results that are shown.
    fn protect(&mut self, n: usize, on: bool) {
        if self.removing() {
            return;
        }
        self.folders[n].protected = on;
        self.remember_protected();
        self.protect_shown(n, on);
        if self.picked.is_some() {
            self.swap_scan();
            self.protect_shown(n, on);
            self.swap_scan();
        }
    }

    fn protect_shown(&mut self, n: usize, on: bool) {
        if let Some(results) = &mut self.results {
            results.protect(&self.folders[n].path, on);
            self.ticked.retain(|&i| !results.is_protected(i));
            self.rows_changed = true;
        }
    }

    fn remember_protected(&mut self) {
        // Settings are saved as text, which a few odd names can't be.
        let kept = self.folders.iter().filter(|f| f.protected && f.path.to_str().is_some());
        self.settings.protected_folders = kept.map(|f| f.path.clone()).collect();
    }

    fn stop_scan(&mut self) {
        if self.scanning() {
            self.cancel();
            self.message = Some("Scan stopped, because the folders changed.".into());
        }
    }

    /// The results were made with other folders than those on the list now.
    fn folders_changed(&self) -> bool {
        self.results.as_ref().is_some_and(|r| {
            r.roots.len() != self.folders.len() || self.folders.iter().any(|f| !r.roots.contains(&f.path))
        })
    }

    /// The same for the options that decide which files are listed.
    fn options_changed(&self) -> bool {
        let now = (self.settings.scan_options(), self.settings.skip());
        self.results.as_ref().is_some_and(|r| r.listed_with.as_ref().is_some_and(|then| *then != now))
    }

    fn scan(&mut self, ctx: &egui::Context) {
        if self.removing() || self.folders.is_empty() {
            return;
        }
        self.leave_picked();
        self.message = None;
        self.results = None;
        self.ticked.clear();
        self.rows_changed = true;
        self.selected = None;
        self.comparing = false;
        self.previews.clear();
        self.scrolls.clear();
        let folders = self.folders.iter().map(|f| f.path.clone()).collect();
        let settings = self.settings.clone();
        let memory = self.memory.clone();
        self.start(ctx, JobKind::Scan, move |cancel, progress| run_scan(folders, &settings, &memory, cancel, progress));
    }

    /// Back to the start: no results, and only the protected folders on the list. Nothing on
    /// the disk changes.
    fn clear_results(&mut self) {
        if self.removing() {
            return;
        }
        self.leave_picked();
        self.cancel();
        self.folders.retain(|f| f.protected);
        self.results = None;
        self.ticked.clear();
        self.rows.clear();
        self.rows_changed = true;
        self.filter.clear();
        self.confirm_remove = false;
        self.show_notes = false;
        self.message = None;
        self.selected = None;
        self.comparing = false;
        self.previews.clear();
        self.scrolls.clear();
    }

    /// Compares the names, photos and videos again if their settings changed, without reading the
    /// folder again.
    fn match_again(&mut self, ctx: &egui::Context) {
        let Some(results) = &self.results else { return };
        if self.job.as_ref().is_some_and(|j| !matches!(j.kind, JobKind::Names | JobKind::Look)) {
            return;
        }
        let files = results.files.clone();
        let options = self.settings.name_options();
        let to_look = Tab::LOOKS.into_iter().find_map(|tab| {
            let percent = self.settings.look_percent(tab)?;
            (results.look(tab).with != Some(percent)).then_some((tab, percent))
        });
        if self.settings.names && results.names_with != Some(options) {
            self.start(ctx, JobKind::Names, move |cancel, progress| {
                let found = names::find(&files, options, cancel, progress);
                if cancel.load(Ordering::Relaxed) { Outcome::Canceled } else { Outcome::Names(found, options) }
            });
        } else if let Some((tab, percent)) = to_look {
            let memory = self.memory.clone();
            self.start(ctx, JobKind::Look, move |cancel, progress| {
                let found = memory.find(tab, &files, percent, cancel, progress);
                if cancel.load(Ordering::Relaxed) { Outcome::Canceled } else { Outcome::Look(tab, found, percent) }
            });
        } else {
            // Switched off, or back to what the results were made with.
            self.cancel();
        }
    }

    fn remove_ticked(&mut self, ctx: &egui::Context) {
        let Some(results) = &self.results else { return };
        let files = results.files.clone();
        // Both ways to write them, because a folder can be reached through another one.
        let roots: Vec<PathBuf> = results.roots.iter().chain(&results.real_roots).cloned().collect();
        let protected_files = results.protected_files.clone();
        let protected_folders = results.protected.clone();
        let empty_folders = self.settings.remove_empty_folders;
        let groups = results.protected_groups();
        let ticked = std::mem::take(&mut self.ticked);
        self.start(ctx, JobKind::Remove, move |_, progress| {
            let total = ticked.len() as u64;
            // Such files can't be ticked. This is the last check, on where they really are.
            let protected = |i: usize| {
                let real = scan::real_path(&files[i].path);
                protected_files.contains(&i) || protected_folders.iter().any(|p| scan::is_inside(&real, p))
            };
            let mut removal = remove::remove(&files, &groups, &ticked, protected, remove::to_recycle_bin, |n| {
                progress(Progress { stage: "Moving to the Recycle Bin", done: n as u64, total, bytes: false });
            });
            if empty_folders {
                remove::remove_empty_folders(&roots, &files, &mut removal, remove::to_recycle_bin);
            }
            Outcome::Removed(removal)
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((id, outcome)) = self.rx.try_recv() {
            if self.job.as_ref().is_none_or(|j| j.id != id) {
                continue; // canceled or replaced meanwhile
            }
            self.job = None;
            // Everything but a removal is about the scan, also while chosen files are compared.
            let about_scan = !matches!(outcome, Outcome::Removed(_));
            if about_scan {
                self.swap_scan();
            }
            self.rows_changed = true;
            match outcome {
                Outcome::Scanned(mut results) => {
                    for f in self.folders.iter().filter(|f| f.protected) {
                        results.protect(&f.path, true);
                    }
                    // Stay on the same tab if there is something on it.
                    let s = &self.settings;
                    let shown = |t| results.visible(t, s.hide_exact_in_names, s.hide_protected).len();
                    if shown(self.tab) == 0 {
                        let mut tabs = Tab::ALL.into_iter();
                        self.tab = tabs.find(|t| shown(*t) > 0).unwrap_or(match &self.settings {
                            s if s.exact => Tab::Exact,
                            s if s.names => Tab::Names,
                            s if s.photos => Tab::Photos,
                            _ => Tab::Videos,
                        });
                    }
                    self.results = Some(*results);
                    if self.picked.is_some() {
                        self.message = Some("The scan is done. Click Back to see what it found.".into());
                    }
                    // In case a setting changed during the scan.
                    self.match_again(ctx);
                }
                Outcome::Names(found, options) => {
                    if let Some(results) = &mut self.results {
                        results.set_names(found, options);
                        // Don't leave ticks on files that are no longer in the list.
                        let shown = results.grouped_files();
                        self.ticked.retain(|i| shown.contains(i));
                    }
                    self.match_again(ctx);
                }
                Outcome::Look(tab, found, percent) => {
                    if let Some(results) = &mut self.results {
                        results.set_look(tab, found, percent);
                        let shown = results.grouped_files();
                        self.ticked.retain(|i| shown.contains(i));
                    }
                    self.match_again(ctx);
                }
                Outcome::Removed(removal) => {
                    self.finish_removal(removal);
                    if self.quitting {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                Outcome::Failed(error) => self.message = Some(error),
                Outcome::Canceled => {}
            }
            if about_scan {
                self.swap_scan();
            }
        }
        if self.job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }

    // ----- tray -----

    fn show_window(&self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn handle_wakes(&mut self, ctx: &egui::Context) {
        while let Ok(wake) = self.wake.try_recv() {
            match wake {
                Wake::Show => self.show_window(ctx),
                Wake::Exit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Wake::Remote(request) => {
                    self.show_window(ctx);
                    if let Some(folder) = request.folder {
                        self.scan_only(ctx, folder.into());
                    }
                }
            }
        }
    }

    /// Hides the window instead of closing it, when that's what should happen.
    fn handle_close(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        let to_tray = self.has_tray && self.settings.close_to_tray && !self.quitting;
        if to_tray {
            // Windows may shut down while the app is in the tray, so save the settings now.
            if let Some(storage) = frame.storage_mut() {
                eframe::set_value(storage, eframe::APP_KEY, &self.settings);
                storage.flush();
            }
        } else if self.removing() {
            // Finish moving the files first; `poll` closes the window after that.
            self.quitting = true;
        } else {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    }

    fn finish_removal(&mut self, removal: Removal) {
        let Some(results) = &mut self.results else { return };
        let bytes: u64 = removal.removed.iter().map(|&i| results.files[i].size).sum();
        let mut moved = count(removal.removed.len(), "file");
        if removal.folders > 0 {
            moved += &format!(" and {}", count(removal.folders, "empty folder"));
        }
        let mut text = format!("{moved} moved to the Recycle Bin ({}).", size(bytes));
        for (problems, what) in [(removal.problems, "file"), (removal.folder_problems, "empty folder")] {
            if !problems.is_empty() {
                text += &format!(" Not moved: {}.", count(problems.len(), what));
                results.problems.splice(0..0, problems);
                self.show_notes = true;
            }
        }
        self.message = Some(text);
        let gone: Vec<PathBuf> = removal.removed.iter().map(|&i| results.files[i].path.clone()).collect();
        results.forget(&removal.removed.into_iter().collect());
        self.forget_in_scan(&gone);
    }

    fn choose_folders(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let mut dialog = rfd::FileDialog::new().set_title("Choose one or more folders to check").set_parent(frame);
        if let Some(folder) = self.folders.last() {
            // Next to the last one, where the other folders often are.
            dialog = dialog.set_directory(folder.path.parent().unwrap_or(&folder.path));
        }
        if let Some(folders) = dialog.pick_folders() {
            self.add_folders(ctx, folders);
        }
    }

    fn save_csv(&mut self, frame: &eframe::Frame) {
        let Some(results) = &self.results else { return };
        let mut name = results.roots[0].file_name().map_or("drive".into(), |n| n.to_string_lossy().into_owned());
        if results.roots.len() > 1 {
            name += &format!(" and {}", count(results.roots.len() - 1, "other folder"));
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title("Save the list")
            .set_parent(frame)
            .add_filter("CSV (Excel)", &["csv"])
            .set_file_name(format!("Duplicates in {name}.csv"))
            .save_file()
        else {
            return;
        };
        let similar = [Tab::Names, Tab::Photos, Tab::Videos]
            .map(|tab| (tab.label(), results.shown(tab, self.settings.hide_exact_in_names)));
        self.message = Some(match std::fs::write(&path, export::csv(&results.files, &results.exact, &similar)) {
            Ok(()) => format!("List saved to {}.", path.display()),
            Err(e) => format!("The list could not be saved: {e}"),
        });
    }

    // ----- parts of the window -----

    fn sidebar(&mut self, ui: &mut Ui, frame: &eframe::Frame, height: f32) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.add(egui::Image::new(&self.icon).fit_to_exact_size(Vec2::splat(34.0)));
            ui.label(RichText::new(APP_NAME).font(theme::semibold(18.0)));
        });
        ui.add_space(12.0);
        self.updates.available(ui);
        let wide = |ui: &mut Ui, text: &str, primary: bool| {
            let (fill, color) =
                if primary { (theme::p().accent, Color32::WHITE) } else { (theme::p().app_bg, theme::p().text) };
            let text = RichText::new(text).font(theme::semibold(14.0)).color(color);
            // Growing space on both sides centers the text.
            let mut button = egui::Button::new((egui::Atom::grow(), text, egui::Atom::grow()))
                .fill(fill)
                .corner_radius(8.0)
                .min_size(Vec2::new(ui.available_width(), 36.0));
            if !primary {
                button = button.stroke(Stroke::new(1.0, theme::p().border));
            }
            ui.add(button).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
        };
        ui.add_enabled_ui(!self.removing(), |ui| {
            let nothing_to_check = self.folders.iter().all(|f| f.protected);
            if wide(ui, if self.folders.is_empty() { "Choose folder…" } else { "Add folder…" }, nothing_to_check) {
                self.choose_folders(&ctx, frame);
            }
            if wide(ui, "Compare files…", false) {
                self.choose_files = true;
            }
            self.folder_list(ui);
            if !self.folders.is_empty() {
                let scanning = self.scanning();
                let s = &self.settings;
                let nothing_on = !s.exact && !s.names && !s.photos && !s.videos;
                if scanning {
                    if wide(ui, "Stop", false) {
                        self.cancel();
                        self.message = Some("Scan stopped.".into());
                    }
                } else {
                    ui.add_enabled_ui(!nothing_on, |ui| {
                        if wide(
                            ui,
                            if self.scan_results().is_some() { "Scan again" } else { "Scan" },
                            !nothing_to_check,
                        ) {
                            self.scan(&ctx);
                        }
                    });
                    if self.scan_results().is_some() && wide(ui, "Clear results", false) {
                        self.clear_results();
                    }
                }
            }
        });

        #[cfg(windows)]
        if wide(ui, "Open Recycle Bin", false) {
            crate::system::open_recycle_bin();
        }

        let caption = |ui: &mut Ui, text: &str| {
            ui.add_space(16.0);
            ui.label(RichText::new(text).size(12.0).color(theme::p().text_3));
        };
        let explain = |ui: &mut Ui, text: &str| {
            ui.add_space(-4.0);
            Frame::new().inner_margin(Margin { left: 26, ..Margin::ZERO }).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(text).size(12.0).color(theme::p().text_2)).wrap());
            });
        };
        let s = &mut self.settings;
        let mut changed = false;

        caption(ui, "Find");
        widgets::checkbox(ui, &mut s.exact, "Exact copies");
        explain(ui, "Same content, whatever the name");
        ui.add_space(4.0);
        changed |= widgets::checkbox(ui, &mut s.names, "Similar names").changed();
        explain(ui, "Names that look alike, whatever the content");
        ui.add_enabled_ui(s.names, |ui| {
            ui.indent("names", |ui| {
                ui.add_space(4.0);
                let alike = if s.min_percent == 100 {
                    "Same name, apart from copy marks".to_string()
                } else {
                    format!("At least {}% alike", s.min_percent)
                };
                ui.label(alike);
                let slider = percent_slider(ui, &mut s.min_percent, 60).on_hover_text(
                    "Lower finds more, but also more names that only look alike.\nCopy marks such as (1), \
                         - Copy and Copie de are always ignored, and so are capitals and accents.",
                );
                changed |= slider.drag_stopped() || (slider.changed() && !slider.dragged());
                changed |= widgets::checkbox(ui, &mut s.same_numbers, "Same numbers and dates")
                    .on_hover_text(
                        "Keeps IMG_0001 apart from IMG_0002, June from July,\nPart II from Part III and Annex A from \
                         Annex B.",
                    )
                    .changed();
                ui.add_space(4.0);
                let kinds: Vec<String> =
                    names::KINDS.iter().map(|(kind, types)| format!("{kind}: {}", types.join(", "))).collect();
                let hint = format!(
                    "Same kind compares pictures with pictures, videos with videos, and so on:\n\n{}\n\n\
                     Other types are only compared with the same type.",
                    kinds.join("\n")
                );
                egui::ComboBox::from_id_salt("types")
                    .width(ui.available_width() - 8.0)
                    .selected_text(s.file_types.label())
                    .show_ui(ui, |ui| {
                        for t in TypeMatch::ALL {
                            changed |= ui.selectable_value(&mut s.file_types, t, t.label()).changed();
                        }
                    })
                    .response
                    .on_hover_text(hint);
            });
        });

        ui.add_space(4.0);
        changed |= widgets::checkbox(ui, &mut s.photos, "Similar photos")
            .on_hover_text(
                "Finds resized, re-saved, converted and lightly edited copies.\nEvery photo has to be read once, so \
                 the first scan takes longer.",
            )
            .changed();
        explain(ui, "Pictures that look alike, whatever the name");
        if s.photos {
            ui.indent("photos", |ui| {
                ui.add_space(4.0);
                ui.label(format!("At least {}% alike", s.photo_percent));
                let slider = percent_slider(ui, &mut s.photo_percent, 60).on_hover_text(
                    "Lower also finds cropped copies and photos taken right after each other,\nbut also more photos \
                     that only look alike.",
                );
                changed |= slider.drag_stopped() || (slider.changed() && !slider.dragged());
            });
        }

        ui.add_space(4.0);
        changed |= widgets::checkbox(ui, &mut s.videos, "Similar videos")
            .on_hover_text(
                "Finds copies that were made smaller, compressed or saved in another format.\nEvery video has to be \
                 read once, which can take a few seconds each.",
            )
            .changed();
        explain(ui, "Videos that look alike, whatever the name");
        if s.videos {
            ui.indent("videos", |ui| {
                ui.add_space(4.0);
                ui.label(format!("At least {}% alike", s.video_percent));
                let slider = percent_slider(ui, &mut s.video_percent, 40).on_hover_text(
                    "Lower also finds copies that lack more of their end, but also more videos that only look \
                     alike.\nThe sound isn't compared.",
                );
                changed |= slider.drag_stopped() || (slider.changed() && !slider.dragged());
            });
        }

        caption(ui, "Where");
        widgets::checkbox(ui, &mut s.subfolders, "Include subfolders");
        widgets::checkbox(ui, &mut s.skip_hidden, "Skip hidden files and folders");
        self.skip_button(ui);
        let s = &mut self.settings;

        // The app's own options sit at the bottom; their height is known from the last frame.
        let id = ui.scope_id().with("bottom");
        let needed: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(100.0);
        let used = ui.cursor().top() - ui.min_rect().top();
        ui.add_space((height - used - needed - 2.0).max(16.0));
        let bottom = ui.scope(|ui| {
            #[cfg(windows)]
            {
                let mut on = self.context_menu;
                let hint = "Right-click a folder, or the empty space inside one, and choose \
                            \"Find duplicates\".\nOn Windows 11 it's under \"Show more options\".";
                if widgets::checkbox(ui, &mut on, "Explorer right-click menu").on_hover_text(hint).changed() {
                    let result = if on { crate::context_menu::register() } else { crate::context_menu::unregister() };
                    self.context_menu = crate::context_menu::is_registered();
                    self.message = Some(match result {
                        Ok(()) if on => "Added to Explorer's right-click menu.".into(),
                        Ok(()) => "Removed from Explorer's right-click menu.".into(),
                        Err(e) => format!("Explorer's right-click menu could not be changed: {e}"),
                    });
                }
            }
            if self.has_tray {
                widgets::checkbox(ui, &mut s.close_to_tray, "Stay in the tray when closed").on_hover_text(
                    "Closing the window keeps the app and its results ready.\nTo quit, right-click the tray icon and choose Exit.",
                );
            }
            widgets::checkbox(ui, &mut s.check_updates, "Check for updates daily").on_hover_text(
                "Asks GitHub whether there is a newer version. Nothing is installed until you say so.",
            );
            let text = RichText::new(s.theme.label()).size(12.0).color(theme::p().text_2);
            if ui.add(egui::Button::new(text).frame(false)).clicked() {
                s.theme = s.theme.next();
            }
            self.updates.sidebar(ui);
        });
        ui.data_mut(|d| d.insert_temp(id, bottom.response.rect.height()));
        if changed {
            self.swap_scan();
            self.match_again(&ctx);
            self.swap_scan();
        }
    }

    /// The folders to scan, each with "Never remove from here".
    fn folder_list(&mut self, ui: &mut Ui) {
        let mut take_off = None;
        let mut protect = None;
        for (n, folder) in self.folders.iter().enumerate() {
            let around = |f: &&Folder| f.path != folder.path && f.protected && scan::is_inside(&folder.path, &f.path);
            let around = self.folders.iter().find(around);
            let frame = Frame::new().fill(theme::p().app_bg).corner_radius(8.0).inner_margin(Margin::symmetric(10, 6));
            frame.stroke(Stroke::new(1.0, theme::p().border)).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let path = folder.path.display().to_string();
                    let name = folder.path.file_name().map_or(path.clone(), |n| n.to_string_lossy().into_owned());
                    let close = egui::Button::new(RichText::new("×").size(16.0).color(theme::p().text_2)).frame(false);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(close).on_hover_text("Take off the list. The folder itself stays.").clicked() {
                            take_off = Some(n);
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let name = egui::Label::new(RichText::new(name).font(theme::semibold(13.5))).truncate();
                            ui.add(name).on_hover_text(path);
                        });
                    });
                });
                let hint = "Files in here are compared with the others, but can't be ticked or removed.\nThe app \
                            remembers this folder until you take it off the list.";
                match around {
                    Some(outer) => {
                        let text = RichText::new("Never removed from").size(12.5).color(theme::p().text_2);
                        let hint = format!("It's inside {}, which is marked.", outer.path.display());
                        ui.label(text).on_hover_text(hint);
                    }
                    None => {
                        let mut on = folder.protected;
                        if widgets::checkbox(ui, &mut on, "Never remove from here").on_hover_text(hint).changed() {
                            protect = Some((n, on));
                        }
                    }
                }
            });
        }
        if let Some((n, on)) = protect {
            self.protect(n, on);
        }
        if let Some(n) = take_off {
            self.drop_folder(n);
        }
    }

    /// Shown before the first scan, and while a scan runs.
    fn center(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let ctx = ui.ctx().clone();
        let hint = self.drop_hint(&ctx);
        let hovering = hint.is_some();
        let color = if hovering { theme::p().accent } else { theme::p().border };
        let rect = ui.available_rect_before_wrap().shrink(24.0);
        let fill = if hovering { theme::p().accent_bg } else { Color32::TRANSPARENT };
        ui.painter().rect(rect, CornerRadius::same(16), fill, Stroke::new(1.5, color), egui::StrokeKind::Inside);

        let middle = egui::Rect::from_center_size(rect.center(), Vec2::new(rect.width().min(460.0), 250.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(middle), |ui| {
            ui.vertical_centered(|ui| {
                ui.add(egui::Image::new(&self.icon).fit_to_exact_size(Vec2::splat(96.0)));
                ui.add_space(10.0);
                let weak = |text: &str| RichText::new(text).color(theme::p().text_2);
                match &self.job {
                    Some(job) => {
                        let p = job.progress.lock().unwrap().clone();
                        let stage = if p.stage.is_empty() { "Starting" } else { p.stage };
                        ui.label(RichText::new(format!("{stage}…")).font(theme::semibold(18.0)));
                        let (part, text) = describe(&p);
                        match part {
                            Some(part) => {
                                ui.add(egui::ProgressBar::new(part).desired_width(320.0).fill(theme::p().accent));
                            }
                            None => {
                                ui.spinner();
                            }
                        }
                        ui.label(weak(&text));
                    }
                    None => {
                        let title = if self.folders.iter().any(|f| !f.protected) {
                            "Drop more folders here, or click Scan"
                        } else {
                            "Drop a folder to scan it, or files to compare them"
                        };
                        let text = "Nothing is changed or removed by a scan or a comparison.";
                        let (title, text) = hint.unwrap_or((title.into(), text));
                        ui.label(RichText::new(title).font(theme::semibold(18.0)));
                        ui.label(weak(text));
                        ui.add_space(8.0);
                        let folder = if self.folders.is_empty() { "Choose folder…" } else { "Add folder…" };
                        let files = "Compare files…";
                        // Both buttons in the middle. They are this much wider than their text.
                        let text = |text: &str, font| widgets::text_galley(ui, text, font, Color32::WHITE).size().x;
                        let width = text(folder, theme::semibold(14.0))
                            + 28.0
                            + text(files, egui::FontId::proportional(14.0))
                            + 24.0
                            + ui.spacing().item_spacing.x;
                        ui.horizontal(|ui| {
                            ui.add_space((ui.available_width() - width) / 2.0);
                            if widgets::primary_button(ui, folder).clicked() {
                                self.choose_folders(&ctx, frame);
                            }
                            if widgets::ghost_button(ui, files).clicked() {
                                self.choose_files = true;
                            }
                        });
                        if let Some(message) = &self.message {
                            ui.add_space(8.0);
                            ui.label(weak(message));
                        }
                    }
                }
            });
        });
    }

    /// Ticked files, and what can be done with them.
    fn bottom_bar(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let Some(results) = &self.results else { return };
        let bytes: u64 = self.ticked.iter().map(|&i| results.files[i].size).sum();
        let removing = self.removing();
        let picked = self.picked.is_some();
        let files = self.picked_files().len();
        let mut save = false;
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !self.ticked.is_empty() {
                    // Moving files would end a scan that goes on behind the chosen files.
                    ui.add_enabled_ui(!picked || self.job.is_none(), |ui| {
                        let button = widgets::danger_button(ui, "Move to Recycle Bin…");
                        if button.on_disabled_hover_text("Wait until the scan is done, or stop it.").clicked() {
                            self.confirm_remove = true;
                        }
                    });
                    if widgets::ghost_button(ui, "Untick all").clicked() {
                        self.ticked.clear();
                    }
                }
                save = !removing && !picked && widgets::ghost_button(ui, "Save list…").clicked();
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if let Some(job) = &self.job {
                        let p = job.progress.lock().unwrap().clone();
                        ui.spinner();
                        ui.label(format!("{}… {}", p.stage, describe(&p).1));
                    } else if !self.ticked.is_empty() {
                        let text = format!("{} ticked, {}", count(self.ticked.len(), "file"), size(bytes));
                        ui.label(RichText::new(text).font(theme::semibold(14.0)));
                    } else {
                        let text = self.message.as_deref().unwrap_or(match (picked, files) {
                            (true, 0) => "Only the comparison was cleared, not the files.",
                            (true, 1) => "Add at least one more file to compare.",
                            (true, _) => "Tick the files you don't need.",
                            _ => "Tick the files you don't need.    ↑ ↓ choose   Space tick   Enter open   C compare",
                        });
                        ui.add(egui::Label::new(RichText::new(text).color(theme::p().text_2)).truncate());
                    }
                });
            });
        });
        if save {
            self.save_csv(frame);
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(results) = &self.results else {
            self.confirm_remove = false;
            return;
        };
        if self.confirm_remove {
            let mut answer = None;
            let groups = results.protected_groups();
            let full = remove::fully_ticked(groups.iter().map(Vec::as_slice), &self.ticked);
            let picked = self.picked.is_some();
            // A chosen file can go together with its copies, so one that stays has to be a copy.
            let has_copy = |i: &usize| match results.exact_of.get(i) {
                Some(&g) if picked => results.exact[g].files.iter().any(|k| !self.ticked.contains(k)),
                found => found.is_some(),
            };
            let by_name = self.ticked.iter().filter(|i| !has_copy(i)).count();
            let bytes: u64 = self.ticked.iter().map(|&i| results.files[i].size).sum();
            let frame = Frame::popup(&ctx.global_style()).inner_margin(24.0).corner_radius(12.0);
            egui::Modal::new(egui::Id::unique("confirm")).frame(frame).show(ctx, |ui| {
                ui.set_width(440.0);
                if full > 0 {
                    if picked {
                        ui.heading("Keep at least one file");
                        ui.label("Every file is ticked. Untick the one to keep, then try again.");
                    } else {
                        ui.heading("Keep one file in each group");
                        ui.label(format!(
                            "Every file is ticked in {}. Untick the one to keep there, then try again.",
                            count(full, "group")
                        ));
                    }
                    ui.add_space(14.0);
                    if widgets::primary_button(ui, "OK").clicked() {
                        answer = Some(false);
                    }
                } else {
                    ui.heading(format!("Move {} to the Recycle Bin?", count(self.ticked.len(), "file")));
                    let stays = if picked { "" } else { " At least one file stays in every group." };
                    ui.label(format!("This frees {} once the Recycle Bin is emptied.{stays}", size(bytes)));
                    if by_name > 0 {
                        ui.add_space(4.0);
                        let text = if picked {
                            let has = if by_name == 1 { "has" } else { "have" };
                            format!("{} {has} no exact copy among the files you keep.", count(by_name, "file"))
                        } else {
                            let were = if by_name == 1 { "1 file was".into() } else { format!("{} files were", number(by_name)) };
                            format!("{were} matched by name or by look only. The content may not be the same as in the file you keep.")
                        };
                        Frame::new().fill(theme::p().warning_bg).corner_radius(8.0).inner_margin(10.0).show(ui, |ui| {
                            ui.label(RichText::new(text).color(theme::p().warning));
                        });
                    }
                    if !picked {
                        ui.add_space(6.0);
                        widgets::checkbox(
                            ui,
                            &mut self.settings.remove_empty_folders,
                            "Also move folders that are left empty",
                        )
                        .on_hover_text("The folders you scanned always stay, and so do folders that were already empty.");
                    }
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if widgets::danger_button(ui, "Move to Recycle Bin").clicked() {
                            answer = Some(true);
                        }
                        if widgets::ghost_button(ui, "Cancel").clicked() {
                            answer = Some(false);
                        }
                    });
                }
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    answer = Some(false);
                }
            });
            if let Some(yes) = answer {
                self.confirm_remove = false;
                if yes {
                    self.remove_ticked(ctx);
                    return;
                }
            }
        }

        if self.show_notes {
            egui::Window::new("Left out or not moved")
                .open(&mut self.show_notes)
                .collapsible(false)
                .default_size([560.0, 300.0])
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().auto_shrink(false).show_rows(
                        ui,
                        18.0,
                        results.all_notes().count(),
                        |ui, rows| {
                            for line in results.all_notes().skip(rows.start).take(rows.len()) {
                                ui.add(egui::Label::new(line).truncate()).on_hover_text(line);
                            }
                        },
                    );
                });
        }
    }
}

/// A slider for how alike things must be, from `least` percent on.
fn percent_slider(ui: &mut Ui, percent: &mut u32, least: u32) -> egui::Response {
    ui.scope(|ui| {
        let track = widgets::blend(theme::p().border, theme::p().text_3, 0.35);
        ui.visuals_mut().widgets.inactive.bg_fill = track;
        ui.visuals_mut().widgets.hovered.bg_fill = track;
        ui.visuals_mut().selection.bg_fill = theme::p().accent;
        ui.spacing_mut().slider_width = ui.available_width() - 8.0;
        ui.add(egui::Slider::new(percent, least..=100).show_value(false).trailing_fill(true))
    })
    .inner
}

/// The whole scan: list the files, then run the chosen methods.
fn run_scan(
    folders: Vec<PathBuf>,
    settings: &Settings,
    memory: &Memory,
    cancel: &AtomicBool,
    progress: &(dyn Fn(Progress) + Sync),
) -> Outcome {
    let started = Instant::now();
    let (options, skip) = (settings.scan_options(), settings.skip());
    let listing = match scan::list_folders(&folders, options, &skip, cancel, &mut |p| progress(p)) {
        Ok(listing) => listing,
        Err(e) => return Outcome::Failed(e),
    };
    let mut results = Results::new(folders, listing.files, listing.problems);
    results.skipped = (listing.skipped_files.len(), listing.skipped_folders.len());
    results.listed_with = Some((options, skip));
    if settings.exact {
        let found = content::find(&results.files, cancel, progress);
        results.set_exact(found);
    }
    if settings.names {
        let options = settings.name_options();
        results.set_names(names::find(&results.files, options, cancel, progress), options);
    }
    for tab in Tab::LOOKS {
        if let Some(percent) = settings.look_percent(tab) {
            results.set_look(tab, memory.find(tab, &results.files, percent, cancel, progress), percent);
        }
    }
    results.elapsed = started.elapsed();
    if cancel.load(Ordering::Relaxed) { Outcome::Canceled } else { Outcome::Scanned(Box::new(results)) }
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.settings);
    }

    /// Runs even while the window is hidden in the tray.
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.poll(ctx);
        self.handle_wakes(ctx);
        self.handle_updates(ctx);
        self.handle_close(ctx, frame);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dark = match self.settings.theme {
            ThemeChoice::System => ctx.system_theme() == Some(egui::Theme::Dark),
            ThemeChoice::Light => false,
            ThemeChoice::Dark => true,
        };
        if self.applied_dark != Some(dark) {
            theme::apply_style(&ctx, dark);
            self.applied_dark = Some(dark);
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            if self.show_skip {
                self.skip_folders(dropped.into_iter().filter(|p| p.is_dir()).collect());
            } else {
                self.dropped(&ctx, dropped);
            }
        }

        egui::Panel::left("sidebar")
            .exact_size(262.0)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(theme::p().sidebar_bg)
                    .inner_margin(Margin { left: 16, right: 16, top: 16, bottom: 10 })
                    .stroke(Stroke::new(1.0, theme::p().border)),
            )
            .show(ui, |ui| {
                let height = ui.available_height();
                // Scrolls when the window is too short for all the options.
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.sidebar(ui, frame, height));
            });

        if self.results.is_some() {
            egui::Panel::bottom("actions")
                .frame(
                    Frame::new()
                        .fill(theme::p().app_bg)
                        .inner_margin(Margin::symmetric(20, 10))
                        .stroke(Stroke::new(1.0, theme::p().border)),
                )
                .show(ui, |ui| self.bottom_bar(ui, frame));
        }
        let central = egui::CentralPanel::default()
            .frame(Frame::new().fill(theme::p().app_bg))
            .show(ui, |ui| if self.results.is_some() { self.results_view(ui) } else { self.center(ui, frame) });
        if self.results.is_some() || self.job.is_some() {
            self.drop_overlay(ui, central.response.rect);
        }
        let (choose, add) = (std::mem::take(&mut self.choose_files), std::mem::take(&mut self.add_files));
        if choose || add {
            self.choose_files(&ctx, frame, add);
        }
        self.dialogs(&ctx);
        self.skip_window(&ctx, frame);
        self.update_window(&ctx);
    }
}

/// How far along (if known), and in words.
fn describe(p: &Progress) -> (Option<f32>, String) {
    if p.total == 0 {
        return (None, if p.done > 0 { format!("{} so far", count(p.done as usize, "file")) } else { String::new() });
    }
    let text = if p.bytes {
        format!("{} of {}", size(p.done), size(p.total))
    } else {
        format!("{} of {}", number(p.done as usize), number(p.total as usize))
    };
    (Some((p.done as f32 / p.total as f32).min(1.0)), text)
}

/// "12,345"
fn number(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// "1 file" / "12 files"
fn count(n: usize, what: &str) -> String {
    format!("{} {what}{}", number(n), if n == 1 { "" } else { "s" })
}

/// "4.2 MB", counted the way Explorer does.
fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return count(bytes as usize, "byte");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023.5 KB would round to "1024 KB".
    while value >= 1023.5 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value < 99.95 { format!("{value:.1} {}", UNITS[unit]) } else { format!("{value:.0} {}", UNITS[unit]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_numbers() {
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(1023), "1,023 bytes");
        assert_eq!(size(1536), "1.5 KB");
        assert_eq!(size(1024 * 1024 - 1), "1.0 MB");
        assert_eq!(size(250 * 1024 * 1024), "250 MB");
        assert_eq!(number(1234567), "1,234,567");
        assert_eq!(count(1, "file"), "1 file");
    }
}
