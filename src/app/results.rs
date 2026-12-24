//! The results of a scan and the list that shows them.

use super::*;

use eframe::egui::{Align2, CursorIcon, FontId, Pos2, Rect, Sense};

use crate::system;

const GROUP_HEIGHT: f32 = 46.0;
const FILE_HEIGHT: f32 = 30.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tab {
    Exact,
    Names,
    Photos,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Exact, Tab::Names, Tab::Photos];
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sort {
    Largest,
    MostFiles,
    BestMatch,
    Name,
}

impl Sort {
    fn label(self) -> &'static str {
        match self {
            Sort::Largest => "Largest first",
            Sort::MostFiles => "Most files first",
            Sort::BestMatch => "Best match first",
            Sort::Name => "By name",
        }
    }
}

/// Which file stays when the others in its group are ticked.
#[derive(Clone, Copy)]
enum Keep {
    Newest,
    Oldest,
    ShortestPath,
}

/// One line of the list: a group's heading, or one of its files.
#[derive(Clone, Copy)]
pub struct Row {
    pub(super) top: f32,
    pub(super) group: usize,
    pub(super) file: Option<usize>,
}

impl Row {
    fn height(&self) -> f32 {
        if self.file.is_some() { FILE_HEIGHT } else { GROUP_HEIGHT }
    }
}

pub struct Results {
    pub root: PathBuf,
    pub files: Arc<Vec<FileEntry>>,
    pub exact: Vec<ExactGroup>,
    /// The exact group each file is in, if any.
    pub exact_of: HashMap<usize, usize>,
    pub names: Vec<SimilarGroup>,
    /// The settings `names` was made with; `None` if names weren't compared.
    pub names_with: Option<NameOptions>,
    names_cut_short: bool,
    pub photos: Vec<SimilarGroup>,
    /// How alike photos had to be, in percent; `None` if they weren't compared.
    pub photos_with: Option<u32>,
    photos_cut_short: bool,
    /// What was left out when photos were compared.
    photo_notes: Vec<String>,
    /// Things worth knowing about the scan.
    pub notes: Vec<String>,
    /// Files and folders that couldn't be read or moved.
    pub problems: Vec<String>,
    /// The app can stay open for days, so the list says how old it is.
    checked_at: chrono::DateTime<chrono::Local>,
    pub elapsed: Duration,
    total_size: u64,
}

impl Results {
    pub fn new(root: PathBuf, files: Vec<FileEntry>, problems: Vec<String>) -> Self {
        Self {
            root,
            total_size: files.iter().map(|f| f.size).sum(),
            files: Arc::new(files),
            exact: Vec::new(),
            exact_of: HashMap::new(),
            names: Vec::new(),
            names_with: None,
            names_cut_short: false,
            photos: Vec::new(),
            photos_with: None,
            photos_cut_short: false,
            photo_notes: Vec::new(),
            notes: Vec::new(),
            problems,
            checked_at: chrono::Local::now(),
            elapsed: Duration::ZERO,
        }
    }

    pub fn set_exact(&mut self, found: content::ExactResult) {
        self.exact = found.groups;
        self.problems.extend(found.problems);
        if found.online_only > 0 {
            self.notes.push(format!(
                "{} kept online only (OneDrive) left out of the content check, so nothing gets downloaded.",
                count(found.online_only, "file")
            ));
        }
        if found.hard_links > 0 {
            self.notes.push(format!(
                "{} left out: second names (hard links) of files that are on the disk only once.",
                count(found.hard_links, "file")
            ));
        }
        self.index_exact();
    }

    pub fn set_names(&mut self, found: NameResult, options: NameOptions) {
        self.names = found.groups;
        self.names_cut_short = found.cut_short;
        self.names_with = Some(options);
    }

    pub fn set_photos(&mut self, found: PhotoResult, percent: u32) {
        self.photos = found.groups;
        self.photos_cut_short = found.cut_short;
        self.photos_with = Some(percent);
        self.photo_notes = found.problems;
        if found.online_only > 0 {
            let photos = count(found.online_only, "photo");
            self.photo_notes.insert(
                0,
                format!("{photos} kept online only (OneDrive) not compared by look, so nothing gets downloaded."),
            );
        }
    }

    /// Everything that was left out, or not moved.
    pub fn all_notes(&self) -> impl Iterator<Item = &String> {
        self.notes.iter().chain(&self.photo_notes).chain(&self.problems)
    }

    /// The groups of a tab where files are only similar.
    pub fn similar(&self, tab: Tab) -> &[SimilarGroup] {
        match tab {
            Tab::Exact => &[],
            Tab::Names => &self.names,
            Tab::Photos => &self.photos,
        }
    }

    pub fn groups(&self, tab: Tab) -> usize {
        if tab == Tab::Exact { self.exact.len() } else { self.similar(tab).len() }
    }

    fn index_exact(&mut self) {
        self.exact_of = self.exact.iter().enumerate().flat_map(|(g, x)| x.files.iter().map(move |&i| (i, g))).collect();
    }

    /// Takes removed files out of the groups.
    pub fn forget(&mut self, removed: &HashSet<usize>) {
        for g in &mut self.exact {
            g.files.retain(|i| !removed.contains(i));
        }
        for g in self.names.iter_mut().chain(&mut self.photos) {
            g.files.retain(|i| !removed.contains(i));
        }
        self.exact.retain(|g| g.files.len() > 1);
        self.names.retain(|g| g.files.len() > 1);
        self.photos.retain(|g| g.files.len() > 1);
        self.index_exact();
        // Leave them out when names or photos are compared again. Positions must not change, so
        // they stay in the file list with an empty name.
        let mut files = (*self.files).clone();
        for &i in removed {
            self.total_size -= files[i].size;
            files[i].name.clear();
        }
        self.files = Arc::new(files);
    }

    /// All files in this group are exact copies of one another.
    pub(super) fn all_identical(&self, g: &SimilarGroup) -> bool {
        let first = self.exact_of.get(&g.files[0]);
        first.is_some() && g.files.iter().all(|i| self.exact_of.get(i) == first)
    }

    pub fn shown(&self, tab: Tab, hide_exact: bool) -> Vec<SimilarGroup> {
        self.similar(tab).iter().filter(|g| !(hide_exact && self.all_identical(g))).cloned().collect()
    }

    /// Groups that must keep at least one file. A group of similar
    /// files doesn't need that when each
    /// of its files has an exact copy, because then the exact groups see to it.
    pub fn protected_groups(&self) -> Vec<Vec<usize>> {
        let similar = self.names.iter().chain(&self.photos).map(|g| &g.files);
        let similar = similar.filter(|g| g.iter().any(|i| !self.exact_of.contains_key(i)));
        self.exact.iter().map(|g| &g.files).chain(similar).cloned().collect()
    }

    /// Every file that is in some group.
    pub fn grouped_files(&self) -> HashSet<usize> {
        self.exact
            .iter()
            .map(|g| &g.files)
            .chain(self.names.iter().chain(&self.photos).map(|g| &g.files))
            .flatten()
            .copied()
            .collect()
    }

    pub(super) fn group(&self, tab: Tab, g: usize) -> &[usize] {
        match tab {
            Tab::Exact => &self.exact[g].files,
            Tab::Names | Tab::Photos => &self.similar(tab)[g].files,
        }
    }

    /// The file's folder, from the scanned folder on.
    pub(super) fn folder(&self, i: usize) -> String {
        let parent = self.files[i].path.parent().unwrap_or(Path::new(""));
        match parent.strip_prefix(&self.root) {
            Ok(p) if p.as_os_str().is_empty() => "(this folder)".into(),
            Ok(p) => p.display().to_string(),
            Err(_) => parent.display().to_string(),
        }
    }
}

impl App {
    pub(super) fn results_view(&mut self, ui: &mut Ui) {
        self.previews.poll(ui.ctx());
        self.refresh_rows();
        self.handle_keys(ui.ctx());
        if self.comparing && self.selected_row().is_some() {
            Frame::new()
                .inner_margin(Margin { left: 20, right: 20, top: 16, bottom: 6 })
                .show(ui, |ui| self.compare_view(ui));
            return;
        }
        self.comparing = false;
        Frame::new().inner_margin(Margin { left: 20, right: 20, top: 16, bottom: 0 }).show(ui, |ui| {
            self.header(ui);
            // The header may have switched tabs. The old rows would then point at groups
            // that the new tab doesn't have.
            self.refresh_rows();
            ui.add_space(6.0);
            self.list(ui);
        });
    }

    fn refresh_rows(&mut self) {
        if std::mem::take(&mut self.rows_changed) {
            let old = self.selected_row();
            self.rows = self.build_rows();
            self.keep_selection(old);
        }
    }

    /// Groups that pass the filter, in the chosen order.
    fn build_rows(&self) -> Vec<Row> {
        let Some(r) = &self.results else { return Vec::new() };
        let mut groups: Vec<usize> = match self.tab {
            Tab::Exact => (0..r.exact.len()).collect(),
            Tab::Names | Tab::Photos => (0..r.groups(self.tab))
                .filter(|&g| !(self.settings.hide_exact_in_names && r.all_identical(&r.similar(self.tab)[g])))
                .collect(),
        };
        let filter = self.filter.trim().to_lowercase();
        if !filter.is_empty() {
            let found = |&i: &usize| {
                let path = &r.files[i].path;
                path.strip_prefix(&r.root).unwrap_or(path).to_string_lossy().to_lowercase().contains(&filter)
            };
            groups.retain(|&g| r.group(self.tab, g).iter().any(found));
        }
        // Space the extra files take: all but the largest one.
        let extra = |g: usize| {
            let sizes = r.group(self.tab, g).iter().map(|&i| r.files[i].size);
            sizes.clone().sum::<u64>() - sizes.max().unwrap_or(0)
        };
        match self.sort {
            Sort::Largest => groups.sort_by_cached_key(|&g| std::cmp::Reverse(extra(g))),
            Sort::MostFiles => groups.sort_by_key(|&g| std::cmp::Reverse(r.group(self.tab, g).len())),
            Sort::BestMatch if self.tab != Tab::Exact => {
                let score = |g: usize| r.similar(self.tab)[g].score;
                groups.sort_by(|&a, &b| score(b).total_cmp(&score(a)));
            }
            Sort::BestMatch | Sort::Name => {
                groups.sort_by_cached_key(|&g| r.files[r.group(self.tab, g)[0]].name.to_lowercase());
            }
        }
        let mut rows = Vec::new();
        let mut top = 0.0;
        for group in groups {
            let files = r.group(self.tab, group).iter().map(|&i| Some(i));
            for file in std::iter::once(None).chain(files) {
                let row = Row { top, group, file };
                top += row.height();
                rows.push(row);
            }
        }
        rows
    }

    /// Folder, tabs, filter and sorting.
    fn header(&mut self, ui: &mut Ui) {
        let Some(r) = &self.results else { return };
        let weak = |text: String| RichText::new(text).size(12.5).color(theme::p().text_2);
        ui.add(egui::Label::new(RichText::new(r.root.display().to_string()).font(theme::semibold(17.0))).truncate());
        ui.horizontal(|ui| {
            ui.label(weak(format!(
                "{}, {}, checked {} in {:.1} s",
                count(r.files.iter().filter(|f| !f.name.is_empty()).count(), "file"),
                size(r.total_size),
                r.checked_at.format("%Y-%m-%d %H:%M"),
                r.elapsed.as_secs_f32()
            )));
            let notes = r.all_notes().count();
            if notes > 0 {
                let text = weak(format!("Left out or not moved ({})", number(notes))).color(theme::p().warning);
                if ui.link(text).clicked() {
                    self.show_notes = true;
                }
            }
        });
        ui.add_space(6.0);

        let hide = self.settings.hide_exact_in_names;
        let similar = |tab| r.similar(tab).iter().filter(|g| !(hide && r.all_identical(g))).count();
        let freed: u64 = r.exact.iter().map(|g| g.size * (g.files.len() as u64 - 1)).sum();
        let mut tab = self.tab;
        let mut changed = false;
        ui.horizontal(|ui| {
            tab_button(ui, &mut tab, Tab::Exact, "Exact copies", r.exact.len());
            tab_button(ui, &mut tab, Tab::Names, "Similar names", similar(Tab::Names));
            if r.photos_with.is_some() || self.settings.photos || tab == Tab::Photos {
                tab_button(ui, &mut tab, Tab::Photos, "Similar photos", similar(Tab::Photos));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut sorts = vec![Sort::Largest, Sort::MostFiles, Sort::Name];
                if self.tab != Tab::Exact {
                    sorts.insert(2, Sort::BestMatch);
                }
                let shown = if sorts.contains(&self.sort) { self.sort } else { Sort::Name };
                egui::ComboBox::from_id_salt("sort").width(130.0).selected_text(shown.label()).show_ui(ui, |ui| {
                    for s in sorts {
                        changed |= ui.selectable_value(&mut self.sort, s, s.label()).changed();
                    }
                });
                // Less wide when there is little room.
                let width = (ui.available_width() - 24.0).clamp(80.0, 180.0);
                let filter = widgets::text_field(ui, &mut self.filter, "Filter by name or folder", width);
                changed |= filter.changed();
                self.filter_focused = filter.has_focus();
            });
        });
        ui.add_space(2.0);
        let mut keep = None;
        ui.horizontal(|ui| {
            ui.set_min_height(28.0);
            match self.tab {
                Tab::Exact if !r.exact.is_empty() => {
                    ui.label(weak(format!("The extra copies take {}.", size(freed))));
                    ui.menu_button("Tick the extra copies", |ui| {
                        ui.label(weak("In each group shown, keep:".into()));
                        for (label, rule) in [
                            ("The newest file", Keep::Newest),
                            ("The oldest file", Keep::Oldest),
                            ("The file with the shortest path", Keep::ShortestPath),
                        ] {
                            if ui.button(label).clicked() {
                                keep = Some(rule);
                                ui.close();
                            }
                        }
                    });
                }
                Tab::Names | Tab::Photos if r.groups(self.tab) > 0 => {
                    changed |=
                        widgets::checkbox(ui, &mut self.settings.hide_exact_in_names, "Hide groups of exact copies")
                            .on_hover_text("They are already on the Exact copies tab.")
                            .changed();
                    if if self.tab == Tab::Names { r.names_cut_short } else { r.photos_cut_short } {
                        let text = "Too many files look alike to compare them all. Ask for a closer match.";
                        ui.label(RichText::new(text).size(12.5).color(theme::p().warning));
                    }
                }
                _ => {}
            }
        });
        if tab != self.tab {
            self.tab = tab;
            self.selected = None;
            changed = true;
        }
        self.rows_changed |= changed;
        if let Some(rule) = keep {
            self.tick_all_but(rule);
        }
    }

    /// Ticks all files but one in every group that is shown.
    fn tick_all_but(&mut self, rule: Keep) {
        self.refresh_rows();
        let Some(r) = &self.results else { return };
        for row in self.rows.iter().filter(|row| row.file.is_none()) {
            let group = r.group(self.tab, row.group);
            let path = |i: usize| (r.files[i].path.components().count(), r.files[i].path.as_os_str().len(), i);
            let keep = match rule {
                Keep::Newest => {
                    group.iter().copied().max_by_key(|&i| (r.files[i].modified, std::cmp::Reverse(path(i))))
                }
                Keep::Oldest => group.iter().copied().min_by_key(|&i| (r.files[i].modified, path(i))),
                Keep::ShortestPath => group.iter().copied().min_by_key(|&i| path(i)),
            };
            for &i in group {
                if Some(i) == keep {
                    self.ticked.remove(&i);
                } else {
                    self.ticked.insert(i);
                }
            }
        }
    }

    fn list(&mut self, ui: &mut Ui) {
        if self.rows.is_empty() {
            let r = self.results.as_ref().expect("only shown with results");
            let text = match self.tab {
                _ if !self.filter.trim().is_empty() => "Nothing matches the filter.",
                Tab::Exact if !self.settings.exact && r.exact.is_empty() => {
                    "Tick \"Exact copies\" on the left and scan again."
                }
                Tab::Names if r.names_with.is_none() => "Tick \"Similar names\" on the left.",
                Tab::Exact => "No exact copies found.",
                Tab::Photos if r.photos_with.is_none() && self.job.is_some() => "Looking at the photos…",
                Tab::Photos if r.photos_with.is_none() => "Tick \"Similar photos\" on the left.",
                Tab::Names if !r.names.is_empty() => {
                    "All files with similar names are exact copies. See the Exact copies tab."
                }
                Tab::Photos if !r.photos.is_empty() => {
                    "All photos that look alike are exact copies. See the Exact copies tab."
                }
                Tab::Photos => "No similar photos found.",
                Tab::Names => "No similar names found.",
            };
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(text).size(15.0).color(theme::p().text_2));
            });
            return;
        }
        // Only the rows in view are drawn, so long lists stay fast.
        let height = self.rows.last().map_or(0.0, |r| r.top + r.height()) + 12.0;
        let enabled = !self.removing();
        let mut scroll = egui::ScrollArea::vertical().auto_shrink(false).id_salt(("list", self.tab as u8));
        // Keep the file picked with the keyboard in view, with its group's heading if it's the first.
        if std::mem::take(&mut self.scroll_to_selected)
            && let (Some(row), Some(view)) = (self.selected_row(), self.list_view)
        {
            let shown = self.rows[row];
            let first = row > 0 && self.rows[row - 1].file.is_none();
            let top = if first { self.rows[row - 1].top } else { shown.top };
            let bottom = shown.top + shown.height();
            if top < view.top() {
                scroll = scroll.vertical_scroll_offset(top);
            } else if bottom > view.bottom() {
                scroll = scroll.vertical_scroll_offset(bottom - view.height() + 8.0);
            }
        }
        scroll.show_viewport(ui, |ui, view| {
            self.list_view = Some(view);
            ui.set_height(height);
            let width = ui.available_width() - 6.0;
            let origin = ui.min_rect().min;
            let first = self.rows.partition_point(|r| r.top + r.height() < view.top());
            let shown: Vec<(usize, Row)> = (first..self.rows.len())
                .map(|n| (n, self.rows[n]))
                .take_while(|(_, r)| r.top < view.bottom())
                .collect();
            for (n, row) in shown {
                let rect = Rect::from_min_size(Pos2::new(origin.x, origin.y + row.top), Vec2::new(width, row.height()));
                match row.file {
                    None => self.group_row(ui, rect, row.group, n),
                    Some(i) => self.file_row(ui, rect, row.group, i, enabled),
                }
            }
        });
    }

    fn group_row(&mut self, ui: &Ui, rect: Rect, group: usize, row: usize) {
        let Some(r) = &self.results else { return };
        let files = r.group(self.tab, group);
        let y = rect.bottom() - 16.0;
        let p = ui.painter();
        if rect.top() > ui.min_rect().top() + 1.0 {
            p.hline(rect.x_range(), rect.top() + 7.0, Stroke::new(1.0, theme::p().border));
        }
        let largest = files.iter().map(|&i| r.files[i].size).max().unwrap_or(0);
        let mut pills: Vec<(String, Color32, Color32)> = Vec::new();
        if files.iter().all(|i| self.ticked.contains(i)) {
            pills.push(("Keep at least one".into(), theme::p().danger_bg, theme::p().danger));
        }
        let info = match self.tab {
            Tab::Exact => {
                pills.push((
                    count(files.len(), "copy").replace("copys", "copies"),
                    theme::p().accent_bg,
                    theme::p().accent_text,
                ));
                format!("{} each, extra copies take {}", size(largest), size(largest * (files.len() as u64 - 1)))
            }
            Tab::Names | Tab::Photos => {
                let g = &r.similar(self.tab)[group];
                let name = |i: usize| r.files[i].name.to_lowercase();
                let same = files.iter().all(|&i| name(i) == name(files[0]));
                let text = if same && self.tab == Tab::Names {
                    "Same name".into()
                } else {
                    format!("{} alike", export::percent(g.score))
                };
                pills.push((text, theme::p().accent_bg, theme::p().accent_text));
                if r.all_identical(g) {
                    pills.push(("Same content".into(), theme::p().success_bg, theme::p().success));
                }
                count(files.len(), "file")
            }
        };
        let info = widgets::text_galley(ui, &info, FontId::proportional(12.5), theme::p().text_2);
        let button = Rect::from_min_size(Pos2::new(rect.right() - 86.0, y - 12.0), Vec2::new(80.0, 24.0));
        let compare = ui
            .interact(button, ui.scope_id().with(("compare", group)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text("See the files side by side (C)");
        let c = theme::p();
        let fill = if compare.hovered() { c.accent_bg } else { Color32::TRANSPARENT };
        p.rect(button, CornerRadius::same(6), fill, Stroke::new(1.0, c.border), egui::StrokeKind::Inside);
        p.text(button.center(), Align2::CENTER_CENTER, "Compare", theme::semibold(12.5), c.accent_text);
        let right = button.left() - 14.0 - info.size().x;
        p.galley(Pos2::new(right, y - info.size().y / 2.0), info, theme::p().text_2);

        let room: f32 = pills.iter().map(|(t, ..)| widgets::pill_width(ui, t) + 8.0).sum();
        // For copies, the shortest name is usually the one without "(1)" or "Copy".
        let main = files.iter().min_by_key(|&&i| match self.tab {
            Tab::Exact => r.files[i].name.len(),
            Tab::Names | Tab::Photos => r.files[i].path.as_os_str().len(),
        });
        let title = main.map_or("", |&i| r.files[i].name.as_str());
        let title =
            widgets::truncated(ui, title, theme::semibold(14.5), theme::p().text, right - rect.left() - room - 24.0);
        let mut x = rect.left() + 8.0;
        p.galley(Pos2::new(x, y - title.size().y / 2.0), title.clone(), theme::p().text);
        x += title.size().x + 10.0;
        for (text, bg, fg) in pills {
            let w = widgets::pill_width(ui, &text);
            widgets::paint_pill(
                ui,
                Rect::from_min_size(Pos2::new(x, y - 10.0), Vec2::new(w, 20.0)),
                &text,
                bg,
                fg,
                false,
            );
            x += w + 8.0;
        }
        if compare.clicked() {
            self.compare_group(row);
        }
    }

    fn file_row(&mut self, ui: &mut Ui, rect: Rect, group: usize, i: usize, enabled: bool) {
        let Some(r) = &self.results else { return };
        let file = &r.files[i];
        let ticked = self.ticked.contains(&i);
        let id = ui.scope_id().with(("file", group, i));
        let selected = self.selected == Some(i);
        let row = ui.interact(rect, id, Sense::click());
        let show_rect = Rect::from_center_size(Pos2::new(rect.right() - 20.0, rect.center().y), Vec2::new(28.0, 24.0));
        let show = ui.interact(show_rect, id.with("show"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
        let open_rect =
            Rect::from_center_size(Pos2::new(show_rect.left() - 27.0, rect.center().y), Vec2::new(46.0, 22.0));
        let open = ui.interact(open_rect, id.with("open"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);

        let c = theme::p();
        let p = ui.painter();
        let over = row.hovered() || show.hovered() || open.hovered() || row.context_menu_opened();
        let bg = if ticked {
            c.danger_bg
        } else if over {
            c.row_hover
        } else {
            Color32::TRANSPARENT
        };
        p.rect_filled(rect.shrink2(Vec2::new(0.0, 1.0)), CornerRadius::same(6), bg);
        if selected {
            let outline = Stroke::new(1.5, c.accent);
            p.rect_stroke(rect.shrink2(Vec2::new(0.0, 1.0)), CornerRadius::same(6), outline, egui::StrokeKind::Inside);
        }
        let tick = Rect::from_center_size(Pos2::new(rect.left() + 18.0, rect.center().y), Vec2::splat(16.0));
        super::compare::paint_tick(ui, tick, ticked, row.hovered());

        // Columns: name, folder, size, date, buttons
        let font = FontId::proportional(13.5);
        let y = rect.center().y;
        let name_x = rect.left() + 38.0;
        let date_x = open_rect.left() - 122.0;
        let size_right = date_x - 16.0;
        let text_room = size_right - 82.0 - name_x;
        let folder_x = name_x + text_room * 0.52;
        let text = |x: f32, s: &str, color: Color32, room: f32| {
            let g = widgets::truncated(ui, s, font.clone(), color, room);
            p.galley(Pos2::new(x, y - g.size().y / 2.0), g, color);
        };
        let twin = self.tab != Tab::Exact && r.exact_of.contains_key(&i);
        let mut name_room = folder_x - name_x - 14.0;
        if twin {
            let label = "Has exact copy";
            let w = widgets::pill_width(ui, label);
            name_room -= w + 6.0;
            let pill = Rect::from_min_size(Pos2::new(folder_x - w - 14.0, y - 9.0), Vec2::new(w, 18.0));
            widgets::paint_pill(ui, pill, label, c.success_bg, c.success, false);
        }
        text(name_x, &file.name, c.text, name_room);
        text(folder_x, &r.folder(i), c.text_2, size_right - 78.0 - folder_x);
        p.text(Pos2::new(size_right, y), Align2::RIGHT_CENTER, size(file.size), font.clone(), c.text_2);
        p.text(Pos2::new(date_x, y), Align2::LEFT_CENTER, export::date(file), font.clone(), c.text_2);

        let fill = if open.hovered() { c.accent_bg } else { Color32::TRANSPARENT };
        p.rect(open_rect, CornerRadius::same(6), fill, Stroke::new(1.0, c.border), egui::StrokeKind::Inside);
        p.text(open_rect.center(), Align2::CENTER_CENTER, "Open", theme::semibold(12.5), c.accent_text);

        // "Show in folder" button: a small folder
        if show.hovered() {
            p.rect_filled(show_rect, CornerRadius::same(6), c.border);
        }
        let color = if show.hovered() { c.text } else { c.text_3 };
        let m = show_rect.center();
        let outline = [(-7.0, -5.0), (-2.5, -5.0), (-1.0, -3.0), (7.0, -3.0), (7.0, 5.5), (-7.0, 5.5)];
        let outline = outline.map(|(x, y)| m + Vec2::new(x, y)).to_vec();
        p.add(egui::Shape::closed_line(outline, Stroke::new(1.3, color)));

        // Actions
        let path = file.path.clone();
        if show.on_hover_text("Show in its folder").clicked() {
            system::show_in_folder(&path);
        }
        if open.on_hover_text("Open the file (Enter)").clicked() {
            system::open(&path);
        }
        let mut keep_only = false;
        let mut compare = false;
        row.context_menu(|ui| {
            if ui.button("Open").clicked() {
                system::open(&path);
                ui.close();
            }
            if ui.button("Show in its folder").clicked() {
                system::show_in_folder(&path);
                ui.close();
            }
            if ui.button("Compare this group").clicked() {
                compare = true;
                ui.close();
            }
            if ui.button("Copy path").clicked() {
                ui.copy_text(path.display().to_string());
                ui.close();
            }
            ui.separator();
            if ui.add_enabled(enabled, egui::Button::new("Keep this one, tick the others")).clicked() {
                keep_only = true;
                ui.close();
            }
        });
        let group_files = keep_only.then(|| r.group(self.tab, group).to_vec());
        let row = row.on_hover_text_at_pointer(path.display().to_string());
        // A double-click opens the file. Its two clicks leave the tick as it was.
        if row.clicked() {
            self.selected = Some(i);
            if enabled && !self.ticked.remove(&i) {
                self.ticked.insert(i);
            }
        }
        if row.double_clicked() {
            system::open(&path);
        }
        if compare {
            self.selected = Some(i);
            self.comparing = true;
        }
        if let Some(files) = group_files {
            self.ticked.extend(files);
            self.ticked.remove(&i);
        }
    }
}

fn tab_button(ui: &mut Ui, current: &mut Tab, tab: Tab, label: &str, n: usize) {
    let selected = *current == tab;
    let (bg, fg) = if selected {
        (theme::p().accent_bg, theme::p().accent_text)
    } else {
        (Color32::TRANSPARENT, theme::p().text_2)
    };
    let text = RichText::new(format!("{label}  {}", number(n))).font(theme::semibold(14.0)).color(fg);
    let button = egui::Button::new(text).fill(bg).corner_radius(8.0).min_size(Vec2::new(0.0, 34.0));
    if ui.add(button).on_hover_cursor(CursorIcon::PointingHand).clicked() {
        *current = tab;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn results(names: &[&str]) -> Results {
        let files = names
            .iter()
            .map(|n| FileEntry {
                path: Path::new("/root").join(n),
                name: n.rsplit('/').next().unwrap().into(),
                size: 10,
                modified: None,
                online_only: false,
            })
            .collect();
        Results::new("/root".into(), files, Vec::new())
    }

    #[test]
    fn exact_groups_protect_their_files_in_name_groups() {
        // z is a copy of both a's. Keeping only z is fine, though both a's are ticked.
        let mut r = results(&["a.txt", "a (1).txt", "z.txt", "b.txt", "b (1).txt"]);
        let hash = blake3::hash(b"");
        r.set_exact(content::ExactResult {
            groups: vec![ExactGroup { files: vec![0, 1, 2], size: 10, hash }],
            ..Default::default()
        });
        r.names = vec![SimilarGroup { files: vec![0, 1], score: 1.0 }, SimilarGroup { files: vec![3, 4], score: 1.0 }];
        assert_eq!(r.protected_groups(), [vec![0, 1, 2], vec![3, 4]]);
        assert_eq!(r.shown(Tab::Names, true).len(), 1);
        assert_eq!(r.shown(Tab::Names, false).len(), 2);

        r.forget(&HashSet::from([0, 1, 4]));
        assert!(r.exact.is_empty() && r.names.is_empty() && r.exact_of.is_empty());
        assert_eq!(r.total_size, 20);
    }

    #[test]
    fn folders_are_shown_from_the_scanned_folder_on() {
        let r = results(&["a.txt", "sub/deeper/b.txt"]);
        assert_eq!(r.folder(0), "(this folder)");
        assert_eq!(r.folder(1), "sub/deeper");
    }

    /// An app without a window, showing 60 groups of exact copies and 3 of similar names.
    fn app() -> (App, egui::Context) {
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None, None);
        theme::apply_style(&ctx, false);
        let names: Vec<String> = (0..126).map(|i| format!("sub{}/file {i}.txt", i % 7)).collect();
        let mut r = results(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let exact = |g: usize| ExactGroup { files: vec![2 * g, 2 * g + 1], size: 10, hash: blake3::hash(b"") };
        r.set_exact(content::ExactResult { groups: (0..60).map(exact).collect(), ..Default::default() });
        let similar = (60..63).map(|g| SimilarGroup { files: vec![2 * g, 2 * g + 1], score: 0.9 }).collect();
        r.set_names(NameResult { groups: similar, cut_short: false }, app.settings.name_options());
        let photos = (0..2).map(|g| SimilarGroup { files: vec![120 + g, 40 + g, 50 + g], score: 0.9 }).collect();
        r.set_photos(PhotoResult { groups: photos, ..Default::default() }, 80);
        app.results = Some(r);
        (app, ctx)
    }

    /// Draws one frame with these events.
    fn frame(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0));
        let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| app.results_view(ui));
        output.textures_delta.clear(); // nothing is really drawn
    }

    fn click(app: &mut App, ctx: &egui::Context, pos: Pos2) {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(app, ctx, vec![egui::Event::PointerMoved(pos)]);
        frame(app, ctx, vec![button(true)]);
        frame(app, ctx, vec![button(false)]);
        frame(app, ctx, vec![]);
    }

    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }
    }

    #[test]
    fn keyboard_and_compare_view() {
        let (mut app, ctx) = app();
        let press = |app: &mut App, k: egui::Key| frame(app, &ctx, vec![key(k)]);
        frame(&mut app, &ctx, vec![]);
        let file = |app: &App, row: usize| app.rows[row].file;
        press(&mut app, egui::Key::ArrowDown);
        assert_eq!(app.selected, file(&app, 1), "first file of the first group");
        press(&mut app, egui::Key::Space);
        assert!(app.ticked.contains(&app.selected.unwrap()));
        press(&mut app, egui::Key::Space);
        assert!(app.ticked.is_empty());
        press(&mut app, egui::Key::ArrowDown);
        press(&mut app, egui::Key::ArrowDown);
        assert_eq!(app.selected, file(&app, 4), "past the next group's heading");

        press(&mut app, egui::Key::C);
        assert!(app.comparing);
        press(&mut app, egui::Key::ArrowRight);
        assert_eq!(app.selected, file(&app, 5));
        press(&mut app, egui::Key::ArrowRight);
        assert_eq!(app.selected, file(&app, 5), "stays within the group");
        press(&mut app, egui::Key::ArrowDown);
        assert_eq!(app.selected, file(&app, 7), "the next group");
        press(&mut app, egui::Key::ArrowUp);
        press(&mut app, egui::Key::ArrowUp);
        press(&mut app, egui::Key::ArrowUp);
        assert_eq!(app.selected, file(&app, 1), "no further than the first group");
        press(&mut app, egui::Key::Space);
        assert!(app.ticked.contains(&app.selected.unwrap()));
        press(&mut app, egui::Key::Escape);
        assert!(!app.comparing);

        // Removing the selected file selects the one that took its place, and the
        // Compare view stays open while the group has files.
        press(&mut app, egui::Key::C);
        let removed = app.selected.unwrap();
        app.finish_removal(Removal { removed: vec![removed], ..Default::default() });
        app.rows_changed = true; // as `poll` does
        frame(&mut app, &ctx, vec![]);
        assert!(app.selected.is_some() && app.selected != Some(removed));
        assert!(app.comparing);

        // Typing a "c" in the filter box doesn't open the Compare view.
        press(&mut app, egui::Key::Escape);
        app.filter_focused = true;
        press(&mut app, egui::Key::C);
        assert!(!app.comparing);
    }

    #[test]
    fn a_click_ticks_and_the_open_button_does_not() {
        let (mut app, ctx) = app();
        frame(&mut app, &ctx, vec![]);
        // The list's place on the screen isn't fixed, so look for the middle of a file's row.
        let mut hits = HashMap::<usize, Vec<i32>>::new();
        for y in 120..260 {
            app.ticked.clear();
            click(&mut app, &ctx, Pos2::new(200.0, y as f32));
            for &i in &app.ticked {
                hits.entry(i).or_default().push(y);
            }
        }
        let row = hits.values().max_by_key(|ys| ys.len()).expect("a file to click");
        let y = row[row.len() / 2] as f32;
        app.ticked.clear();
        click(&mut app, &ctx, Pos2::new(200.0, y));
        let file = app.selected.unwrap();
        assert_eq!(app.ticked, HashSet::from([file]));
        click(&mut app, &ctx, Pos2::new(200.0, y));
        assert!(app.ticked.is_empty(), "a second click unticks");
        // Open, then show in folder
        for x in [900.0 - 73.0, 900.0 - 46.0] {
            click(&mut app, &ctx, Pos2::new(x, y));
            assert!(app.ticked.is_empty(), "at {x}");
        }
    }

    /// Switching from many groups to a few used to crash (version 0.3.0 and before).
    #[test]
    fn switching_tabs_scrolled_down() {
        let (mut app, ctx) = app();

        frame(&mut app, &ctx, vec![]);
        assert_eq!(app.rows.len(), 180);
        // Look for the tab buttons instead of relying on their exact place.
        let find = |app: &mut App, tab: Tab| {
            for y in (60..130).step_by(8) {
                for x in (30..330).step_by(30) {
                    click(app, &ctx, Pos2::new(x as f32, y as f32));
                    if app.tab == tab {
                        return;
                    }
                }
            }
            panic!("no button for {tab:?}");
        };
        for _ in 0..3 {
            find(&mut app, Tab::Names);
            assert_eq!(app.rows.len(), 9);
            find(&mut app, Tab::Exact);
            assert_eq!(app.rows.len(), 180);
        }
    }

    /// Clicks, scrolls and types all over the results. Nothing may crash.
    #[test]
    fn random_clicks() {
        let (mut app, ctx) = app();

        let mut seed = 2026u64;
        let mut random = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut tabs = HashSet::new();
        let mut seen_compare = false;
        for step in 0..2000 {
            // Half of the clicks go to the top, where the controls are. The strip on the
            // right is left out: its buttons open Explorer.
            let height = if random(2) == 0 { 170 } else { 600 };
            let pos = Pos2::new(random(820) as f32, random(height) as f32);
            click(&mut app, &ctx, pos);
            const KEYS: [egui::Key; 11] = [
                egui::Key::ArrowUp,
                egui::Key::ArrowDown,
                egui::Key::ArrowLeft,
                egui::Key::ArrowRight,
                egui::Key::PageUp,
                egui::Key::PageDown,
                egui::Key::Space,
                egui::Key::Enter,
                egui::Key::Escape,
                egui::Key::Backspace,
                egui::Key::C,
            ];
            for _ in 0..random(3) {
                frame(&mut app, &ctx, vec![key(KEYS[random(KEYS.len() as u64) as usize])]);
            }
            seen_compare |= app.comparing;
            match random(12) {
                0 => frame(&mut app, &ctx, vec![egui::Event::Text(random(10).to_string())]),
                1 => app.filter.clear(),
                2 => {
                    let delta = Vec2::new(0.0, random(4000) as f32 - 2000.0);
                    let wheel = egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta,
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: Default::default(),
                    };
                    frame(&mut app, &ctx, vec![egui::Event::PointerMoved(Pos2::new(400.0, 400.0)), wheel]);
                }
                _ => {}
            }
            if step % 500 == 499 {
                // Files go to the Recycle Bin, and the names are compared again.
                let removal = Removal { removed: vec![step / 500 * 2, 120 + step / 1000], ..Default::default() };
                app.finish_removal(removal);
                app.rows_changed = true;
            }
            tabs.insert(app.tab as u8);
        }
        assert_eq!(tabs.len(), 3, "all tabs were visited");
        assert!(seen_compare, "the Compare view was visited");
    }
}
