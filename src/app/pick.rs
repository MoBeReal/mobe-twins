//! Comparing a few chosen files, without a scan: they are dropped on the window or chosen
//! with "Compare files…". They are shown in the Compare view as a group of their own. The
//! results of a scan are set aside meanwhile, and a scan that is running goes on.

use super::*;

use crate::content::ExactResult;

/// More than this can't be compared by eye. A scan is better then.
const MOST: usize = 12;

/// Chosen files are being compared.
pub(super) struct Picked {
    /// The scan's side of the window: `swap_scan` exchanges it with what is shown.
    aside: Aside,
    check: Option<Check>,
    /// Some contents could not be compared.
    unsure: bool,
    /// Reset was clicked: no files, and the next ones can be dropped.
    waiting: bool,
}

#[derive(Default)]
struct Aside {
    results: Option<Results>,
    ticked: HashSet<usize>,
    tab: Tab,
    filter: String,
    rows: Vec<Row>,
    rows_changed: bool,
    selected: Option<usize>,
    comparing: bool,
    scrolls: HashMap<usize, compare::Scroll>,
    list_view: Option<egui::Rect>,
}

/// Compares the contents and looks of the chosen files in the background.
struct Check {
    cancel: Arc<AtomicBool>,
    done: Receiver<ExactResult>,
}

impl Drop for Check {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl App {
    /// Exchanges what is shown with the scan's side while chosen files are compared. Called
    /// again, it puts them back. Does nothing at other times.
    pub(super) fn swap_scan(&mut self) {
        use std::mem::swap;
        let Some(Picked { aside, .. }) = &mut self.picked else { return };
        swap(&mut self.results, &mut aside.results);
        swap(&mut self.ticked, &mut aside.ticked);
        swap(&mut self.tab, &mut aside.tab);
        swap(&mut self.filter, &mut aside.filter);
        swap(&mut self.rows, &mut aside.rows);
        swap(&mut self.rows_changed, &mut aside.rows_changed);
        swap(&mut self.selected, &mut aside.selected);
        swap(&mut self.comparing, &mut aside.comparing);
        swap(&mut self.scrolls, &mut aside.scrolls);
        swap(&mut self.list_view, &mut aside.list_view);
    }

    /// The results of the last scan, also while chosen files are compared.
    pub(super) fn scan_results(&self) -> Option<&Results> {
        self.picked.as_ref().map_or(&self.results, |p| &p.aside.results).as_ref()
    }

    /// The chosen files that are shown now.
    pub(super) fn picked_files(&self) -> &[usize] {
        match (&self.picked, &self.results) {
            (Some(_), Some(r)) => r.similar(Tab::Picked).first().map_or(&[], |g| &g.files),
            _ => &[],
        }
    }

    /// Whether new files take the place of the ones shown. A single file still waits for
    /// another one, so those join it.
    fn replaces(&self) -> bool {
        self.picked_files().len() > 1
    }

    /// Shows these files side by side: next to the ones that are already compared if `add` is
    /// set, and otherwise as a new comparison (see `replaces`).
    pub(super) fn pick(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, add: bool) {
        if self.removing() || paths.is_empty() {
            return;
        }
        let shown = self.results.as_ref().map(|r| r.files.clone()).unwrap_or_default();
        let replace = !add && self.replaces();
        let kept = if replace { &[] } else { self.picked_files() };
        let mut there: Vec<FileEntry> = kept.iter().map(|&i| shown[i].clone()).collect();
        let first_new = there.len();
        let (mut twice, mut too_many, mut unread) = (0, 0, Vec::new());
        for path in paths {
            let path = std::path::absolute(&path).unwrap_or(path);
            match scan::single_file(&path) {
                Err(e) => unread.push(format!("{} can't be read: {e}.", path.display())),
                Ok(file) if there.iter().any(|f| same(f, &file)) => twice += 1,
                Ok(_) if there.len() == MOST => too_many += 1,
                Ok(file) => there.push(file),
            }
        }
        let new = there.split_off(first_new);
        let mut notes = unread;
        if twice > 0 {
            notes.push(format!("{} left out: already here.", count(twice, "file")));
        }
        if too_many > 0 {
            let left_out = count(too_many, "file");
            notes.push(format!("{left_out} left out: at most {MOST} fit here. Drop their folder to scan them all."));
        }
        // If none of them can be read, the files shown stay.
        if replace && !new.is_empty() {
            self.reset_picked();
        }
        self.message = (!notes.is_empty()).then(|| notes.join(" "));
        if new.is_empty() {
            return;
        }

        self.confirm_remove = false;
        self.show_notes = false;
        if self.picked.is_none() {
            self.picked = Some(Picked { aside: Aside::default(), check: None, unsure: false, waiting: false });
            self.swap_scan();
            self.previews.clear();
            self.results = Some(Results::new(Vec::new(), Vec::new(), Vec::new()));
            self.tab = Tab::Picked;
        }
        if let Some(picked) = &mut self.picked {
            picked.waiting = false;
        }
        let results = self.results.as_mut().expect("chosen files are shown");
        let first = results.files.len();
        results.add_picked(new);
        for folder in self.folders.iter().filter(|f| f.protected) {
            results.protect(&folder.path, true);
        }
        self.selected = self.selected.or(Some(first));
        self.comparing = true;
        self.rows_changed = true;
        self.start_check(ctx);
    }

    /// Back to the scan's results, or to the start.
    pub(super) fn leave_picked(&mut self) {
        if self.removing() {
            self.comparing = true; // the files being moved are these
            return;
        }
        self.swap_scan();
        if self.picked.take().is_some() {
            self.previews.clear();
            self.confirm_remove = false;
            self.show_notes = false;
            self.message = None;
            self.scroll_to_selected = true;
            self.rows_changed = true;
        }
    }

    /// Takes a file out of the comparison. The file itself stays.
    pub(super) fn take_out(&mut self, i: usize) {
        if self.removing() {
            return;
        }
        let Some(results) = &mut self.results else { return };
        results.forget(&HashSet::from([i]));
        self.ticked.remove(&i);
        self.rows_changed = true;
        self.message = None;
    }

    /// Clears the comparison, for other files. The files stay, and so do the scan's results.
    pub(super) fn reset_picked(&mut self) {
        if self.removing() {
            return;
        }
        let Some(picked) = &mut self.picked else { return };
        picked.check = None;
        picked.unsure = false;
        picked.waiting = true;
        self.results = Some(Results::new(Vec::new(), Vec::new(), Vec::new()));
        self.previews.clear();
        self.scrolls.clear();
        self.ticked.clear();
        self.rows.clear();
        self.selected = None;
        self.confirm_remove = false;
        self.show_notes = false;
        self.message = None;
    }

    /// Shown after a reset. False if there are files to show.
    pub(super) fn waiting_view(&mut self, ui: &mut Ui) -> bool {
        if !self.picked.as_ref().is_some_and(|p| p.waiting) {
            return false;
        }
        // Escape closes a window that is open first.
        let mut back = !self.show_skip
            && !self.updates.is_open()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        Frame::new().inner_margin(Margin { left: 20, right: 20, top: 16, bottom: 16 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                back |= widgets::ghost_button(ui, "‹  Back").on_hover_text("Esc").clicked();
                ui.add_space(8.0);
                ui.label(RichText::new("No files yet").font(theme::semibold(16.0)));
            });
            ui.add_space(8.0);
            let rect = ui.available_rect_before_wrap();
            self.choose_files |= compare::empty_place(ui, rect, "Drop the files to compare");
        });
        if back {
            self.leave_picked();
            ui.ctx().request_repaint();
        }
        true
    }

    fn start_check(&mut self, ctx: &egui::Context) {
        let ids = self.picked_files().to_vec();
        let (Some(picked), Some(results)) = (&mut self.picked, &self.results) else { return };
        picked.check = None;
        if ids.len() < 2 {
            return;
        }
        let files: Vec<FileEntry> = ids.iter().map(|&i| results.files[i].clone()).collect();
        let (tx, done) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        picked.check = Some(Check { cancel: cancel.clone(), done });
        let (memory, ctx) = (self.memory.clone(), ctx.clone());
        std::thread::spawn(move || {
            // Reads the photos and videos, so that `memory` knows how alike they are.
            for tab in Tab::LOOKS {
                memory.find(tab, &files, 100, &cancel, &|_| {});
                ctx.request_repaint();
            }
            let mut found = content::find(&files, &cancel, &|_| {});
            for g in &mut found.groups {
                g.files.iter_mut().for_each(|i| *i = ids[*i]);
            }
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx.send(found);
                ctx.request_repaint();
            }
        });
    }

    pub(super) fn poll_check(&mut self) {
        let shown: HashSet<usize> = self.picked_files().iter().copied().collect();
        let (Some(picked), Some(results)) = (&mut self.picked, &mut self.results) else { return };
        let Some(Ok(mut found)) = picked.check.as_ref().map(|c| c.done.try_recv()) else { return };
        picked.check = None;
        let empty = shown.iter().filter(|&&i| results.files[i].size == 0).count();
        picked.unsure = !found.problems.is_empty() || found.online_only > 0 || empty > 1;
        // Some may have been taken out or removed meanwhile.
        found.groups.iter_mut().for_each(|g| g.files.retain(|i| shown.contains(i)));
        found.groups.retain(|g| g.files.len() > 1);
        results.exact = found.groups;
        results.index_exact();
    }

    /// Removed files are also gone from the scan's results.
    pub(super) fn forget_in_scan(&mut self, gone: &[PathBuf]) {
        let Some(picked) = &mut self.picked else { return };
        let Some(results) = &mut picked.aside.results else { return };
        let gone: HashSet<PathBuf> = gone.iter().map(|p| scan::comparable(p)).collect();
        let listed = results.files.iter().enumerate().filter(|(_, f)| !f.name.is_empty());
        let gone = listed.filter(|(_, f)| gone.contains(&scan::comparable(&f.path))).map(|(i, _)| i).collect();
        results.forget(&gone);
        picked.aside.ticked.retain(|i| !gone.contains(i));
        picked.aside.rows_changed = true;
    }

    /// What is known about the chosen files as a whole, and what that means. True if it's
    /// worth a badge.
    pub(super) fn verdict(&self) -> Option<(String, &'static str, bool)> {
        let (picked, r) = (self.picked.as_ref()?, self.results.as_ref()?);
        let group = r.similar(Tab::Picked).first().filter(|g| g.files.len() > 1)?;
        if r.all_identical(group) {
            return Some(("Exact copies".into(), "All of these files have the same content.", true));
        }
        let files = &group.files;
        let pairs = files.iter().enumerate().flat_map(|(n, &a)| files[..n].iter().map(move |&b| (a, b)));
        let alike: Option<Vec<f64>> = pairs.map(|(a, b)| self.memory.alike(&r.files[a], &r.files[b])).collect();
        if let Some(alike) = alike {
            let least = if files.len() > 2 { "At least " } else { "" };
            let score = alike.into_iter().fold(1.0, f64::min);
            return Some((format!("{least}{} alike", export::percent(score)), compare::LOOK_HINT, true));
        }
        let (text, hint) = if picked.check.is_some() {
            ("Comparing…", "Looking for exact copies among these files, and at how alike photos and videos look.")
        } else if !r.exact.is_empty() {
            ("Some are exact copies", "The files with the same content say so.")
        } else if picked.unsure {
            ("Contents not compared", "Some files are empty, online only (OneDrive) or can't be read.")
        } else {
            ("No exact copies", "The contents differ. The files can still look or sound the same.")
        };
        Some((text.into(), hint, false))
    }

    pub(super) fn choose_files(&mut self, ctx: &egui::Context, frame: &eframe::Frame, add: bool) {
        let mut dialog = rfd::FileDialog::new().set_title("Choose the files to compare").set_parent(frame);
        let last = self.picked_files().last().and_then(|&i| self.results.as_ref()?.files[i].path.parent());
        if let Some(folder) = last.or(self.folders.last().map(|f| f.path.as_path())) {
            dialog = dialog.set_directory(folder);
        }
        if let Some(files) = dialog.pick_files() {
            self.pick(ctx, files, add);
        }
    }

    /// Folders are scanned, and files are compared. In a mix, the folders count.
    pub(super) fn dropped(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        let (folders, files): (Vec<_>, Vec<_>) = paths.into_iter().partition(|p| p.is_dir());
        if folders.is_empty() {
            self.pick(ctx, files, false);
        } else {
            self.add_folders(ctx, folders);
            if !files.is_empty() && !self.removing() {
                self.message = Some("Files left out. Drop them without a folder to compare them.".into());
            }
        }
    }

    /// What dropping the files held over the window would do.
    pub(super) fn drop_hint(&self, ctx: &egui::Context) -> Option<(String, &'static str)> {
        let held: Vec<bool> =
            ctx.input(|i| i.raw.hovered_files.iter().map(|f| f.path.as_ref().is_some_and(|p| p.is_dir())).collect());
        if held.is_empty() || self.show_skip || self.removing() {
            return None;
        }
        Some(drop_words(
            held.iter().filter(|d| **d).count(),
            held.iter().filter(|d| !**d).count(),
            self.picked_files().len(),
        ))
    }

    /// The same over whatever is shown, when that isn't the start screen.
    pub(super) fn drop_overlay(&self, ui: &Ui, rect: egui::Rect) {
        let Some((title, text)) = self.drop_hint(ui.ctx()) else { return };
        let c = theme::p();
        let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop"));
        let p = ui.ctx().layer_painter(layer);
        let rect = rect.shrink(12.0);
        let edge = Stroke::new(1.5, c.accent);
        p.rect(rect, CornerRadius::same(16), c.accent_bg.gamma_multiply(0.94), edge, egui::StrokeKind::Inside);
        let line = |y: f32, text: &str, font, color| {
            p.text(rect.center() + Vec2::new(0.0, y), egui::Align2::CENTER_CENTER, text, font, color);
        };
        line(-13.0, &title, theme::semibold(18.0), c.text);
        line(13.0, text, egui::FontId::proportional(14.0), c.text_2);
    }
}

/// Another way to the same file, which would look like a copy of it. Opening an online-only
/// file could download it, so those go by their path.
fn same(a: &FileEntry, b: &FileEntry) -> bool {
    scan::comparable(&a.path) == scan::comparable(&b.path)
        || (!a.online_only && !b.online_only && same_file::is_same_file(&a.path, &b.path).unwrap_or(false))
}

fn drop_words(folders: usize, files: usize, shown: usize) -> (String, &'static str) {
    let nothing = "Nothing is changed or removed by this.";
    match (folders, files) {
        (0, n) if shown == 1 => (format!("Release to add {}", count(n, "file")), "Next to the file shown here."),
        (0, n) if shown > 1 => (
            format!("Release to compare {}", count(n, "file")),
            "In place of the files shown here. To keep those, use Add files…",
        ),
        (0, 1) => ("Release to compare this file".into(), "Then add the file to compare it with."),
        (0, n) => {
            (format!("Release to compare {}", count(n, "file")), "They open side by side right away, without a scan.")
        }
        (1, 0) => ("Release to add this folder".into(), nothing),
        (n, 0) => (format!("Release to add {}", count(n, "folder")), nothing),
        (n, _) => (
            format!("Release to add {}", count(n, "folder")),
            "The files are left out. Drop them without a folder to compare them.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Test {
        app: App,
        ctx: egui::Context,
        dir: tempfile::TempDir,
    }

    impl Test {
        /// An app without a window, and these files: name and content.
        fn new(files: &[(&str, &str)]) -> Self {
            let ctx = egui::Context::default();
            let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None, None);
            theme::apply_style(&ctx, false);
            let dir = tempfile::tempdir().unwrap();
            for (name, content) in files {
                let path = dir.path().join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, content).unwrap();
            }
            Self { app, ctx, dir }
        }

        fn drop(&mut self, names: &[&str]) {
            let paths = names.iter().map(|n| self.dir.path().join(n)).collect();
            self.app.dropped(&self.ctx, paths);
        }

        fn add(&mut self, names: &[&str]) {
            let paths = names.iter().map(|n| self.dir.path().join(n)).collect();
            self.app.pick(&self.ctx, paths, true);
        }

        fn frame(&mut self, key: Option<egui::Key>) {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 600.0));
            let event = |key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            };
            let events = key.map(event).into_iter().collect();
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let app = &mut self.app;
            let mut output = self.ctx.run_ui(input, |ui| {
                if app.results.is_some() {
                    app.bottom_bar(ui, &eframe::Frame::_new_kittest());
                    app.results_view(ui);
                }
            });
            output.textures_delta.clear(); // nothing is really drawn
        }

        fn wait(&mut self, done: impl Fn(&App) -> bool) {
            for _ in 0..1000 {
                self.app.poll(&self.ctx);
                self.app.poll_check();
                if done(&self.app) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("it takes too long");
        }

        fn checked(&mut self) {
            self.wait(|app| app.picked.as_ref().unwrap().check.is_none());
        }

        fn names(&self) -> Vec<String> {
            self.app.picked_files().iter().map(|&i| self.app.results.as_ref().unwrap().files[i].name.clone()).collect()
        }

        fn verdict(&self) -> String {
            self.app.verdict().map_or(String::new(), |v| v.0)
        }
    }

    #[test]
    fn dropped_files_are_compared_right_away() {
        let mut t = Test::new(&[("x/a.mp4", "one"), ("y/b.mp4", "two"), ("c.txt", "one"), ("d.txt", "four")]);
        t.drop(&["x/a.mp4"]);
        t.frame(None);
        assert!(t.app.comparing && t.app.picked.is_some());
        assert_eq!(t.verdict(), "");

        t.drop(&["y/b.mp4", "x/a.mp4"]);
        t.frame(None);
        assert_eq!(t.names(), ["a.mp4", "b.mp4"]);
        assert_eq!(t.app.message.as_deref(), Some("1 file left out: already here."));
        t.checked();
        assert_eq!(t.verdict(), "No exact copies");

        t.add(&["c.txt"]);
        t.checked();
        assert_eq!(t.verdict(), "Some are exact copies");
        t.app.take_out(1);
        t.frame(None);
        assert_eq!((t.names(), t.verdict()), (vec!["a.mp4".into(), "c.txt".into()], "Exact copies".into()));

        // One that was taken out can come back.
        t.add(&["y/b.mp4", "nothing here.txt"]);
        t.frame(None);
        assert_eq!(t.names(), ["a.mp4", "c.txt", "b.mp4"]);
        assert!(t.app.message.as_ref().unwrap().contains("can't be read"));

        // The up and down keys have nowhere to go.
        t.frame(Some(egui::Key::ArrowRight));
        let selected = t.app.selected;
        t.frame(Some(egui::Key::ArrowDown));
        assert!(selected.is_some() && t.app.selected == selected);

        t.frame(Some(egui::Key::Escape));
        assert!(t.app.picked.is_none() && t.app.results.is_none() && !t.app.comparing);
    }

    #[test]
    fn taking_out_the_last_file_goes_back() {
        let mut t = Test::new(&[("a.txt", "one")]);
        t.drop(&["a.txt"]);
        t.frame(None);
        t.app.take_out(0);
        t.frame(None);
        assert!(t.app.picked.is_none() && t.app.results.is_none());
        t.drop(&["no such file"]);
        assert!(t.app.picked.is_none() && t.app.message.is_some());
    }

    #[test]
    fn a_drop_starts_a_new_comparison() {
        let mut t = Test::new(&[("a.txt", "same"), ("b.txt", "same"), ("c.txt", "one"), ("d.txt", "two")]);
        // One at a time: the second joins the first.
        t.drop(&["a.txt"]);
        t.drop(&["b.txt"]);
        t.frame(None);
        assert_eq!(t.names(), ["a.txt", "b.txt"]);
        t.checked();
        t.app.toggle_tick(0);

        // Nothing that can be read: the files shown stay, with their ticks.
        t.drop(&["no such file"]);
        t.frame(None);
        assert_eq!((t.names().len(), t.app.ticked.len()), (2, 1));

        // One of the files shown can be in the new comparison too.
        t.drop(&["c.txt", "d.txt", "b.txt"]);
        t.frame(None);
        assert_eq!(t.names(), ["c.txt", "d.txt", "b.txt"]);
        assert!(t.app.ticked.is_empty() && t.app.message.is_none() && t.app.selected == Some(0));
        t.checked();
        assert_eq!(t.verdict(), "No exact copies");

        t.add(&["a.txt"]);
        t.checked();
        assert_eq!((t.names().len(), t.verdict()), (4, "Some are exact copies".into()));
        t.drop(&["c.txt"]);
        t.frame(None);
        assert_eq!(t.names(), ["c.txt"]);
    }

    #[test]
    fn reset_waits_for_other_files() {
        let mut t = Test::new(&[("in/a.txt", "same"), ("in/b.txt", "same"), ("c.txt", "other")]);
        t.drop(&["in"]);
        t.wait(|app| app.results.is_some());
        t.drop(&["in/a.txt", "in/b.txt"]);
        t.frame(None);
        t.app.toggle_tick(0);
        t.app.reset_picked();
        t.frame(None);
        assert!(t.app.picked.is_some() && t.names().is_empty() && t.app.ticked.is_empty());
        assert_eq!(t.app.scan_results().unwrap().exact.len(), 1, "the scan stays");
        assert!(t.dir.path().join("in/a.txt").exists());

        t.drop(&["c.txt", "in/b.txt"]);
        t.checked();
        t.frame(None);
        assert_eq!((t.names(), t.verdict()), (vec!["c.txt".into(), "b.txt".into()], "No exact copies".into()));

        t.app.reset_picked();
        t.frame(Some(egui::Key::Escape));
        assert!(t.app.picked.is_none());
        assert_eq!(t.app.results.as_ref().unwrap().exact.len(), 1);
    }

    #[test]
    fn not_more_than_fit() {
        let names: Vec<String> = (0..MOST + 3).map(|n| format!("{n}.txt")).collect();
        let mut t = Test::new(&names.iter().map(|n| (n.as_str(), n.as_str())).collect::<Vec<_>>());
        t.drop(&names.iter().map(String::as_str).collect::<Vec<_>>());
        t.frame(None);
        assert_eq!(t.names().len(), MOST);
        assert!(t.app.message.as_ref().unwrap().starts_with("3 files left out"));
    }

    #[test]
    fn the_scan_is_still_there_afterwards() {
        let mut t = Test::new(&[("a.txt", "same"), ("b.txt", "same"), ("sub/c.txt", "same"), ("d.txt", "other")]);
        t.drop(&[""]);
        t.wait(|app| app.results.is_some());
        t.frame(None);
        t.app.filter = "txt".into();
        t.app.ticked = HashSet::from([0, 1]);

        t.drop(&["a.txt", "d.txt"]);
        t.frame(None);
        assert!(t.app.ticked.is_empty() && t.app.filter.is_empty());
        assert_eq!(t.app.scan_results().unwrap().files.len(), 4);
        // The names are matched again behind the chosen files.
        t.app.settings.min_percent = 60;
        t.app.swap_scan();
        let ctx = t.ctx.clone();
        t.app.match_again(&ctx);
        t.app.swap_scan();
        t.wait(|app| app.job.is_none());
        assert_eq!(t.names(), ["a.txt", "d.txt"]);
        assert_eq!(t.app.scan_results().unwrap().names_with.unwrap().min_score, 0.6);

        // A file that is removed here is gone from the scan too, with its tick.
        t.app.finish_removal(Removal { removed: vec![0], ..Default::default() });
        t.app.rows_changed = true;
        t.frame(None);
        assert_eq!(t.names(), ["d.txt"]);
        t.frame(Some(egui::Key::Escape));
        assert!(t.app.picked.is_none() && t.app.filter == "txt");
        assert_eq!(t.app.ticked, HashSet::from([1]));
        assert_eq!(t.app.results.as_ref().unwrap().exact[0].files, [1, 3]);
        t.frame(None);
        assert!(!t.app.rows.is_empty());
    }

    #[test]
    fn a_running_scan_goes_on_behind_the_chosen_files() {
        let mut t = Test::new(&[("in/a.txt", "same"), ("in/b.txt", "same"), ("c.txt", "one"), ("d.txt", "two")]);
        t.drop(&["in"]);
        assert!(t.app.scanning());
        t.drop(&["c.txt", "d.txt"]);
        t.wait(|app| app.job.is_none());
        t.frame(None);
        assert_eq!(t.names(), ["c.txt", "d.txt"]);
        assert!(t.app.message.as_ref().unwrap().contains("scan is done"));
        t.app.leave_picked();
        assert_eq!(t.app.results.as_ref().unwrap().exact.len(), 1);
        // A new scan closes the comparison.
        t.drop(&["c.txt", "d.txt"]);
        let ctx = t.ctx.clone();
        t.app.scan(&ctx);
        assert!(t.app.picked.is_none() && t.app.results.is_none() && !t.app.comparing);
    }

    #[test]
    fn protected_files_stay_and_so_does_one_other() {
        let mut t = Test::new(&[("old/a.txt", "same"), ("b.txt", "same"), ("c.txt", "other")]);
        t.app.folders = vec![Folder { path: t.dir.path().join("old"), protected: true }];
        t.drop(&["old/a.txt", "b.txt", "c.txt"]);
        t.frame(None);
        t.app.toggle_tick(0);
        assert!(t.app.ticked.is_empty());
        t.app.protect(0, false);
        t.app.toggle_tick(0);
        assert_eq!(t.app.ticked.len(), 1);
        t.app.protect(0, true);
        assert!(t.app.ticked.is_empty(), "marking a folder unticks its files");

        // One of all the files has to stay, not one of each group of copies.
        t.checked();
        let r = t.app.results.as_ref().unwrap();
        assert_eq!((r.exact.len(), r.protected_groups()), (1, vec![vec![0, 1, 2]]));

        // While files are being moved, nothing changes under them.
        let job = Job {
            kind: JobKind::Remove,
            id: 0,
            cancel: Default::default(),
            progress: Default::default(),
            steps: Default::default(),
            started: Instant::now(),
        };
        t.app.job = Some(job);
        t.frame(Some(egui::Key::Escape));
        t.app.take_out(1);
        assert_eq!(t.names().len(), 3);
        assert!(t.app.picked.is_some() && t.app.comparing);
    }

    #[test]
    fn photos_say_how_alike_they_are() {
        let mut t = Test::new(&[]);
        let photo = image::RgbImage::from_fn(320, 200, |x, y| {
            image::Rgb([(x * 7 / 10) as u8, (y * x / 300) as u8, ((x / 40 + y / 50) % 2 * 200) as u8])
        });
        photo.save(t.dir.path().join("a.png")).unwrap();
        photo.save(t.dir.path().join("b.bmp")).unwrap();
        image::RgbImage::new(320, 200).save(t.dir.path().join("empty.png")).unwrap();
        t.drop(&["a.png", "b.bmp"]);
        t.checked();
        assert_eq!(t.verdict(), "100% alike");
        // An empty page says nothing.
        t.add(&["empty.png"]);
        t.checked();
        assert_eq!(t.verdict(), "No exact copies");
    }

    #[test]
    fn videos_say_how_alike_they_are() {
        let mut t = Test::new(&[("notes.txt", "x")]);
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/test");
        if crate::video::Video::open(&assets.join("scene.mp4")).is_none_or(|v| !v.info().frames) {
            eprintln!("Neither Windows nor ffmpeg can read videos here, so it wasn't tested");
            return;
        }
        t.app.dropped(&t.ctx, vec![assets.join("scene.mp4"), assets.join("scene small.mp4")]);
        t.checked();
        assert!(t.verdict().ends_with("% alike"), "{}", t.verdict());
        let r = t.app.results.as_ref().unwrap();
        assert!(t.app.memory.alike(&r.files[0], &r.files[1]).unwrap() > 0.8);
        // Nothing to say about a video and a text.
        t.add(&["notes.txt"]);
        t.checked();
        assert_eq!(t.verdict(), "No exact copies");
    }

    #[test]
    fn says_what_a_drop_does() {
        let words = |folders, files, shown| drop_words(folders, files, shown).0;
        assert_eq!(words(0, 3, 0), "Release to compare 3 files");
        assert_eq!(words(0, 3, 2), "Release to compare 3 files");
        assert!(drop_words(0, 3, 2).1.starts_with("In place of"));
        assert_eq!(words(0, 1, 0), "Release to compare this file");
        assert_eq!(words(0, 1, 1), "Release to add 1 file");
        assert_eq!(words(1, 0, 2), "Release to add this folder");
        assert_eq!(words(2, 5, 0), "Release to add 2 folders");
    }
}
