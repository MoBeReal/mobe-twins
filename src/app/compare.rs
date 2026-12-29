//! The Compare view: the files of one group side by side, with previews. Also the
//! keyboard shortcuts, which work in the list and in the Compare view.

use super::*;

use eframe::egui::{Align2, CursorIcon, FontId, Key, Modifiers, Pos2, Rect, Sense, TextureHandle, TextureOptions};

use crate::documents::Block;
use crate::preview::{self, Content, Layout, Preview};
use crate::system;
use crate::video;

pub(super) const LOOK_HINT: &str =
    "How alike the files look. Unrelated ones are near 0%.\nThe sound of videos isn't compared.";

/// Work for the background thread. The newest is done first.
enum Request {
    Preview(FileEntry),
    /// Draw this page of a PDF.
    Page(FileEntry, usize),
    /// Get this frame of a video. The frames are this many seconds apart.
    Frame(FileEntry, usize, f64),
}

enum Done {
    Preview(Preview),
    /// The pixels and size of a page, or `None` if it can't be drawn.
    Page(usize, Option<(Vec<u8>, [usize; 2])>),
    Frame(usize, f64, Option<video::Frame>),
    /// This page or frame was not made, because many others were asked for since.
    Skipped(usize),
}

pub struct Previews {
    /// Goes up with every scan, so that late previews of old files are dropped.
    generation: u64,
    requests: Option<Sender<(u64, usize, Request)>>,
    done_tx: Sender<(u64, usize, Done)>,
    done: Receiver<(u64, usize, Done)>,
    slots: HashMap<usize, Slot>,
}

pub enum Slot {
    Loading,
    Image {
        texture: TextureHandle,
        dimensions: Option<(u32, u32)>,
    },
    Text {
        blocks: Vec<Block>,
        layout: Layout,
    },
    Pdf {
        sizes: Vec<[f32; 2]>,
        pages: HashMap<usize, Page>,
    },
    /// `step`: seconds between two frames, the same for all videos in the group.
    Video {
        info: video::Info,
        step: f64,
        pages: HashMap<usize, Page>,
    },
    Nothing(&'static str),
}

pub enum Page {
    Loading,
    Ready(TextureHandle),
    Failed,
}

/// Previews kept before the ones out of view are dropped.
const KEEP: usize = 40;
/// PDF pages and frames kept above and below the ones in view.
const KEEP_PAGES: usize = 3;
/// Pages and frames that can wait their turn. When scrolling fast, older ones are skipped.
const MAX_WAITING: usize = 40;

impl Previews {
    pub fn new() -> Self {
        let (done_tx, done) = channel();
        Self { generation: 0, requests: None, done_tx, done, slots: HashMap::new() }
    }

    /// Forgets everything, for a new scan.
    pub fn clear(&mut self) {
        self.generation += 1;
        self.slots.clear();
    }

    fn request(&mut self, ctx: &egui::Context, i: usize, request: Request) {
        let generation = self.generation;
        let requests = self.requests.get_or_insert_with(|| worker(self.done_tx.clone(), ctx.clone()));
        let _ = requests.send((generation, i, request));
    }

    /// Asks for these previews. The last one asked for is made first.
    fn want(&mut self, ctx: &egui::Context, files: &[FileEntry], wanted: &[usize]) {
        if self.slots.len() > KEEP {
            self.slots.retain(|i, _| wanted.contains(i));
        }
        for (i, slot) in &mut self.slots {
            if let Slot::Pdf { pages, .. } | Slot::Video { pages, .. } = slot
                && !wanted.contains(i)
            {
                pages.clear(); // they take a lot of memory
            }
        }
        for &i in wanted {
            if !self.slots.contains_key(&i) {
                self.request(ctx, i, Request::Preview(files[i].clone()));
                self.slots.insert(i, Slot::Loading);
            }
        }
    }

    fn video(&self, i: usize) -> Option<&video::Info> {
        match self.slots.get(&i) {
            Some(Slot::Video { info, .. }) => Some(info),
            _ => None,
        }
    }

    /// Gives all videos in the group the same times, so that they can be compared.
    fn line_up_videos(&mut self, files: &[usize]) {
        let longest = files.iter().filter_map(|&i| self.video(i)).map(|v| v.seconds).fold(0.0, f64::max);
        let shared = frame_step(longest);
        for i in files {
            if let Some(Slot::Video { step, pages, .. }) = self.slots.get_mut(i)
                && *step != shared
            {
                *step = shared;
                pages.clear();
            }
        }
    }

    /// Asks for the PDF pages or frames in view, and drops those far from them.
    fn want_pages(&mut self, ctx: &egui::Context, i: usize, file: &FileEntry, view: std::ops::Range<usize>) {
        let (pages, step) = match self.slots.get_mut(&i) {
            Some(Slot::Pdf { pages, .. }) => (pages, None),
            Some(Slot::Video { pages, step, info }) if info.frames => (pages, Some(*step)),
            _ => return,
        };
        let near = view.start.saturating_sub(KEEP_PAGES)..view.end + KEEP_PAGES;
        // One being drawn stays, or it would be asked for again and again.
        pages.retain(|n, page| near.contains(n) || matches!(page, Page::Loading));
        let missing: Vec<usize> = view.rev().filter(|n| !pages.contains_key(n)).collect();
        pages.extend(missing.iter().map(|&n| (n, Page::Loading)));
        for n in missing {
            let file = file.clone();
            let request = match step {
                Some(step) => Request::Frame(file, n, step),
                None => Request::Page(file, n),
            };
            self.request(ctx, i, request);
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((generation, i, done)) = self.done.try_recv() {
            if generation != self.generation {
                continue;
            }
            let texture = |rgba: &[u8], size: [usize; 2], name: String| {
                let image = egui::ColorImage::from_rgba_unmultiplied(size, rgba);
                // Mipmaps keep big pictures sharp when they are shown small.
                let options = TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
                ctx.load_texture(name, image, options)
            };
            match (done, self.slots.get_mut(&i)) {
                (_, None) => {}
                (Done::Preview(preview), Some(slot)) => {
                    *slot = match preview.content {
                        Content::Image { rgba, size } => Slot::Image {
                            texture: texture(&rgba, size, format!("preview {i}")),
                            dimensions: preview.dimensions,
                        },
                        Content::Text { blocks, layout } => Slot::Text { blocks, layout },
                        Content::Pdf(sizes) => Slot::Pdf { sizes, pages: HashMap::new() },
                        Content::Video(info) => Slot::Video { info, step: 0.0, pages: HashMap::new() },
                        Content::Nothing(reason) => Slot::Nothing(reason),
                    };
                }
                (Done::Page(n, image), Some(Slot::Pdf { pages, .. })) => {
                    // Not if it was dropped meanwhile.
                    if let Some(page) = pages.get_mut(&n) {
                        *page = match image {
                            Some((rgba, size)) => Page::Ready(texture(&rgba, size, format!("page {i} {n}"))),
                            None => Page::Failed,
                        };
                    }
                }
                (Done::Frame(n, at, image), Some(Slot::Video { pages, step, .. })) if at == *step => {
                    if let Some(page) = pages.get_mut(&n) {
                        *page = match image {
                            Some((rgba, size)) => Page::Ready(texture(&rgba, size, format!("frame {i} {n}"))),
                            None => Page::Failed,
                        };
                    }
                }
                (Done::Skipped(n), Some(Slot::Pdf { pages, .. } | Slot::Video { pages, .. })) => {
                    // Asked for again if it's in view.
                    if matches!(pages.get(&n), Some(Page::Loading)) {
                        pages.remove(&n);
                    }
                }
                (Done::Page(..) | Done::Frame(..) | Done::Skipped(_), Some(_)) => {}
            }
        }
    }
}

/// Starts the thread that makes the previews.
fn worker(done: Sender<(u64, usize, Done)>, ctx: egui::Context) -> Sender<(u64, usize, Request)> {
    let (tx, rx) = channel::<(u64, usize, Request)>();
    std::thread::spawn(move || {
        let mut loader = preview::Loader::new();
        let mut pending = Vec::new();
        loop {
            if pending.is_empty() {
                match rx.recv() {
                    Ok(request) => pending.push(request),
                    Err(_) => return, // the app is closing
                }
            }
            pending.extend(rx.try_iter());
            let part = |r: &(u64, usize, Request)| match r.2 {
                Request::Page(_, n) | Request::Frame(_, n, _) => Some(n),
                Request::Preview(_) => None,
            };
            let waiting = pending.iter().filter(|r| part(r).is_some()).count();
            for _ in MAX_WAITING..waiting {
                let oldest = pending.iter().position(|r| part(r).is_some()).expect("there are some");
                let (generation, i, request) = pending.remove(oldest);
                let n = part(&(generation, i, request)).expect("it is a page or frame");
                let _ = done.send((generation, i, Done::Skipped(n)));
            }
            let (generation, i, request) = pending.pop().expect("there is a request");
            let result = match request {
                Request::Preview(file) => Done::Preview(loader.load(&file)),
                Request::Page(file, n) => Done::Page(n, loader.page(&file, n)),
                Request::Frame(file, n, step) => Done::Frame(n, step, loader.frame(&file, n as f64 * step)),
            };
            if done.send((generation, i, result)).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    });
    tx
}

const GAP: f32 = 14.0;
const MIN_CARD: f32 = 250.0;
const MAX_CARD: f32 = 560.0;

impl App {
    // ----- selection -----

    /// Where the selected file is in the list.
    pub(super) fn selected_row(&self) -> Option<usize> {
        let selected = self.selected?;
        self.rows.iter().position(|r| r.file == Some(selected))
    }

    fn select(&mut self, row: usize) {
        self.selected = self.rows[row].file;
        self.scroll_to_selected = true;
    }

    /// After the list was rebuilt: the same file if it's still there, else the one
    /// that took its place.
    pub(super) fn keep_selection(&mut self, old_row: Option<usize>) {
        if self.selected.is_some() && self.selected_row().is_some() {
            return;
        }
        let near = old_row.and_then(|old| {
            let files = |r: &(usize, &Row)| r.1.file.is_some();
            let after = self.rows.iter().enumerate().skip(old).find(files);
            after.or_else(|| self.rows.iter().enumerate().take(old).rfind(files)).map(|(i, _)| i)
        });
        match near {
            Some(row) => self.selected = self.rows[row].file,
            None => {
                self.selected = None;
                self.comparing = false;
            }
        }
    }

    /// The list rows of the files in the group of `row`.
    fn group_rows(&self, row: usize) -> std::ops::Range<usize> {
        let start = self.rows[..=row].iter().rposition(|r| r.file.is_none()).map_or(0, |h| h + 1);
        let end = self.rows[start..].iter().position(|r| r.file.is_none()).map_or(self.rows.len(), |n| start + n);
        start..end
    }

    fn step_file(&mut self, step: isize) {
        let files: Vec<usize> = (0..self.rows.len()).filter(|&i| self.rows[i].file.is_some()).collect();
        let Some(&last) = files.last() else { return };
        let row = match self.selected_row().and_then(|s| files.iter().position(|&f| f == s)) {
            Some(n) => files[n.saturating_add_signed(step).min(files.len() - 1)],
            None if step > 0 => files[0],
            None => last,
        };
        self.select(row);
    }

    fn step_in_group(&mut self, step: isize) {
        let Some(row) = self.selected_row() else { return };
        let group = self.group_rows(row);
        self.select(row.saturating_add_signed(step).clamp(group.start, group.end - 1));
    }

    fn step_group(&mut self, step: isize) {
        if self.picked.is_some() {
            return; // the only group
        }
        let headers: Vec<usize> = (0..self.rows.len()).filter(|&i| self.rows[i].file.is_none()).collect();
        let current = self.selected_row().map(|row| self.group_rows(row).start - 1);
        let n = match current.and_then(|h| headers.iter().position(|&x| x == h)) {
            Some(n) => n.saturating_add_signed(step).min(headers.len() - 1),
            None => 0,
        };
        if let Some(&header) = headers.get(n) {
            self.select(header + 1);
        }
    }

    pub(super) fn compare_group(&mut self, header_row: usize) {
        self.select(header_row + 1);
        self.comparing = true;
    }

    /// Every tick set by hand goes through here. Protected files don't take one.
    pub(super) fn toggle_tick(&mut self, i: usize) {
        if self.removing() {
            return;
        }
        if self.results.as_ref().is_some_and(|r| r.is_protected(i)) {
            self.message = Some("This file is in a folder marked \"Never remove from here\".".into());
            return;
        }
        if !self.ticked.remove(&i) {
            self.ticked.insert(i);
        }
    }

    /// The shortcuts. Typing in the filter box is left alone.
    pub(super) fn handle_keys(&mut self, ctx: &egui::Context) {
        if self.filter_focused
            || self.confirm_remove
            || self.show_skip
            || self.updates.is_open()
            || self.rows.is_empty()
        {
            return;
        }
        let pressed = |key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key));
        if self.comparing {
            if pressed(Key::Escape) || pressed(Key::Backspace) {
                self.comparing = false;
                self.scroll_to_selected = true;
            }
            if pressed(Key::ArrowRight) {
                self.step_in_group(1);
            }
            if pressed(Key::ArrowLeft) {
                self.step_in_group(-1);
            }
            if pressed(Key::ArrowDown) {
                self.step_group(1);
            }
            if pressed(Key::ArrowUp) {
                self.step_group(-1);
            }
            if pressed(Key::PageDown) {
                self.scroll_preview = 1.0;
            }
            if pressed(Key::PageUp) {
                self.scroll_preview = -1.0;
            }
        } else {
            if pressed(Key::ArrowDown) {
                self.step_file(1);
            }
            if pressed(Key::ArrowUp) {
                self.step_file(-1);
            }
            if pressed(Key::C) {
                if self.selected_row().is_none() {
                    self.step_file(1);
                }
                self.comparing = self.selected.is_some();
            }
        }
        if pressed(Key::Space)
            && let Some(i) = self.selected
        {
            self.toggle_tick(i);
        }
        if pressed(Key::Enter)
            && let (Some(i), Some(r)) = (self.selected, &self.results)
        {
            system::open(&r.files[i].path);
        }
    }

    // ----- the view -----

    pub(super) fn compare_view(&mut self, ui: &mut Ui) {
        let Some(row) = self.selected_row() else { return };
        let ctx = ui.ctx().clone();
        let rows = self.group_rows(row);
        let files: Vec<usize> = self.rows[rows.clone()].iter().filter_map(|r| r.file).collect();
        let headers: Vec<usize> = (0..self.rows.len()).filter(|&i| self.rows[i].file.is_none()).collect();
        let picked = self.picked.is_some();
        let position = headers.iter().position(|&h| h == rows.start - 1).unwrap_or(0);

        // This group's previews, and the next group's so that they are ready.
        let r = self.results.as_ref().expect("only shown with results");
        let mut wanted: Vec<usize> = match headers.get(position + 1) {
            Some(&next) => self.rows[self.group_rows(next + 1)].iter().filter_map(|r| r.file).collect(),
            None => Vec::new(),
        };
        wanted.extend(files.iter().rev());
        self.previews.want(&ctx, &r.files, &wanted);
        self.previews.line_up_videos(&files);
        if self.scroll_preview != 0.0
            && let Some(i) = self.selected
        {
            let by = Vec2::new(0.0, self.scroll_preview * 0.85 * self.scrolls.get(&i).map_or(0.0, |s| s.page));
            scroll_by(&mut self.scrolls, &files, i, by, self.settings.scroll_together);
        }
        self.scroll_preview = 0.0;

        // How alike the files are, for the top line.
        let group = self.rows[rows.start - 1].group;
        let alike = r.similar(self.tab).get(group).filter(|_| !picked).map(|g| {
            let least = if files.len() > 2 { "At least " } else { "" };
            let percent = export::percent(g.score);
            if Tab::LOOKS.contains(&self.tab) {
                (format!("{least}{percent} alike"), LOOK_HINT)
            } else {
                (format!("Names {percent} alike"), "The two names least alike in this group. Only names were compared.")
            }
        });

        // Top line
        let mut go: Option<isize> = None;
        let mut back = false;
        let mut add = false;
        let mut reset = false;
        let verdict = self.verdict();
        // In a narrow window the buttons get a line of their own.
        let narrow = ui.available_width() < 860.0;
        let mut buttons = |ui: &mut Ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if picked {
                    add =
                        widgets::ghost_button(ui, "Add files…").on_hover_text("Next to the files shown here").clicked();
                    let hint = "Clears the comparison, so that you can drop other files.\nThe files themselves stay.";
                    reset = widgets::ghost_button(ui, "Reset").on_hover_text(hint).clicked();
                } else {
                    ui.add_enabled_ui(position + 1 < headers.len(), |ui| {
                        if widgets::ghost_button(ui, "Next  ›").on_hover_text("↓").clicked() {
                            go = Some(1);
                        }
                    });
                    ui.add_enabled_ui(position > 0, |ui| {
                        if widgets::ghost_button(ui, "‹  Previous").on_hover_text("↑").clicked() {
                            go = Some(-1);
                        }
                    });
                }
                ui.add_space(8.0);
                widgets::checkbox(ui, &mut self.settings.scroll_together, "Scroll together").on_hover_text(
                    "Scrolling one preview scrolls the others by the same amount.\nIf they are out of step, untick \
                     this, line them up, and tick it again.",
                );
            });
        };
        ui.horizontal(|ui| {
            let label = if picked { "‹  Back" } else { "‹  Back to the list" };
            back = widgets::ghost_button(ui, label).on_hover_text("Esc").clicked();
            ui.add_space(8.0);
            let title = match (picked, files.len()) {
                (true, 1) => "1 file so far".into(),
                (true, n) => format!("{n} files to compare"),
                (false, _) => format!("Group {} of {}", number(position + 1), number(headers.len())),
            };
            ui.label(RichText::new(title).font(theme::semibold(16.0)));
            let badge = verdict.as_ref().filter(|v| v.2).map(|(text, hint, _)| (text, hint));
            if let Some((text, hint, false)) = &verdict {
                ui.label(RichText::new(text).size(13.0).color(theme::p().text_2)).on_hover_text(*hint);
            }
            if let Some((text, hint)) = alike.as_ref().map(|(text, hint)| (text, hint)).or(badge) {
                ui.add_space(8.0);
                let text = RichText::new(text).font(theme::semibold(18.0)).color(theme::p().app_bg);
                let badge = Frame::new().fill(theme::p().accent).corner_radius(10.0);
                let badge = badge.inner_margin(Margin::symmetric(12, 4)).show(ui, |ui| ui.label(text));
                badge.response.on_hover_text(*hint);
            }
            if !narrow {
                buttons(ui);
            }
        });
        if narrow {
            ui.add_space(4.0);
            ui.horizontal(buttons);
        }
        ui.add_space(8.0);

        // The cards
        let hint_height = 26.0;
        let area = ui.available_rect_before_wrap();
        let height = (area.height() - hint_height).max(200.0);
        // A single chosen file has an empty place next to it.
        let n = if picked { files.len().max(2) } else { files.len() } as f32;
        let mut actions = Vec::new();
        egui::ScrollArea::horizontal().id_salt("cards").max_height(height).auto_shrink(false).show(ui, |ui| {
            // In whole pixels, so that all cards are equally wide and rows of frames stay level.
            // A pixel to spare, or rounding shows a scroll bar when the cards fit exactly.
            let width = ((ui.available_width() - 1.0 - GAP * (n - 1.0)) / n).clamp(MIN_CARD, MAX_CARD).floor();
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                for (k, &i) in files.iter().enumerate() {
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height - 4.0), Sense::hover());
                    if self.selected == Some(i) && self.scroll_to_selected {
                        ui.scroll_to_rect(rect, None);
                    }
                    // A child of its own, so that what's inside doesn't move the next card.
                    let mut card = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("card", i)));
                    self.card(&mut card, rect, &files, k, &mut actions);
                }
                if picked && files.len() == 1 {
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height - 4.0), Sense::hover());
                    add |= empty_place(ui, rect, "Drop the file to compare it with");
                }
            });
        });
        self.scroll_to_selected = false;
        // Only one preview is scrolled at a time. The others report rounding differences, which
        // would add up and put them out of step.
        let scrolled = actions.iter().filter_map(|(action, i)| match action {
            Action::Scrolled(s) if s.active => Some((*i, s.by)),
            _ => None,
        });
        if let Some((i, by)) = scrolled.max_by(|a, b| a.1.length().total_cmp(&b.1.length())) {
            scroll_by(&mut self.scrolls, &files, i, by, self.settings.scroll_together);
        }
        let mut hint = "← →  choose a file     Space  tick     Enter  open     Page Up / Down  scroll its preview     \
                        ↑ ↓  other groups     Esc  back"
            .to_string();
        if picked {
            hint = hint.replace("↑ ↓  other groups     ", "");
        }
        ui.add_space(4.0);
        ui.add(egui::Label::new(RichText::new(hint).size(12.0).color(theme::p().text_3)).truncate());

        for (action, i) in actions {
            match action {
                Action::Select => self.selected = Some(i),
                Action::Tick => {
                    self.selected = Some(i);
                    self.toggle_tick(i);
                }
                Action::TakeOut => self.take_out(i),
                Action::Pages(first, end) => {
                    let r = self.results.as_ref().expect("only shown with results");
                    self.previews.want_pages(&ctx, i, &r.files[i], first..end);
                }
                Action::Scrolled(s) => {
                    let scroll = self.scrolls.entry(i).or_default();
                    (scroll.max, scroll.page) = (s.max, s.page);
                }
            }
        }
        if let Some(step) = go {
            self.step_group(step);
        }
        self.add_files |= add;
        if reset {
            self.reset_picked();
        }
        if back {
            self.comparing = false;
            self.scroll_to_selected = true;
        }
    }

    /// One file of the group, as a card.
    fn card(&self, ui: &mut Ui, rect: Rect, files: &[usize], k: usize, actions: &mut Vec<(Action, usize)>) {
        let r = self.results.as_ref().expect("only shown with results");
        let c = theme::p();
        let i = files[k];
        let file = &r.files[i];
        let selected = self.selected == Some(i);
        let ticked = self.ticked.contains(&i);
        let id = ui.scope_id().with(("card", i));
        let card = ui.interact(rect, id, Sense::click());
        if card.clicked() {
            actions.push((Action::Select, i));
        }
        if card.double_clicked() {
            system::open(&file.path);
        }

        let p = ui.painter();
        let stroke = if selected {
            Stroke::new(2.0, c.accent)
        } else if ticked {
            Stroke::new(1.0, c.danger)
        } else {
            Stroke::new(1.0, c.border)
        };
        let fill = if ticked { widgets::blend(c.app_bg, c.danger_bg, 0.6) } else { c.app_bg };
        p.rect(rect, CornerRadius::same(12), fill, stroke, egui::StrokeKind::Inside);
        let inner = rect.shrink(12.0);

        // Top: letter, what stands out (on a second line if needed), and the tick box.
        let y = inner.top() + 11.0;
        let picked = self.picked.is_some();
        let right = if picked { inner.right() - 30.0 } else { inner.right() };
        let tick_rect = Rect::from_min_max(Pos2::new(right - 82.0, inner.top()), Pos2::new(right, inner.top() + 22.0));
        let mut pills = vec![(letter(k), c.accent, c.app_bg)];
        // In a group of two the top line says it all.
        if matches!(self.tab, Tab::Photos | Tab::Videos | Tab::Picked)
            && k > 0
            && files.len() > 2
            && let Some(score) = self.memory.alike(&r.files[files[0]], file)
        {
            pills.push((format!("{} like A", export::percent(score)), c.accent, c.app_bg));
        }
        pills.extend(self.highlights(files, k).into_iter().map(|t| (t, c.accent_bg, c.accent_text)));
        let (mut x, mut line_y, mut lines) = (inner.left(), y, 1.0);
        for (text, bg, fg) in pills {
            let w = widgets::pill_width(ui, &text);
            let end = if lines == 1.0 { tick_rect.left() - 6.0 } else { inner.right() };
            if x + w > end {
                if lines == 2.0 {
                    break;
                }
                (x, line_y, lines) = (inner.left(), line_y + 26.0, 2.0);
            }
            let pill = Rect::from_min_size(Pos2::new(x, line_y - 10.0), Vec2::new(w, 20.0));
            widgets::paint_pill(ui, pill, &text, bg, fg, false);
            x += w + 6.0;
        }
        if picked {
            let cross = Rect::from_center_size(Pos2::new(inner.right() - 8.0, y), Vec2::splat(22.0));
            let hint = "Take out of the comparison. The file itself stays.";
            let taken = ui.interact(cross, id.with("take out"), Sense::click());
            let taken = taken.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(hint);
            let color = if taken.hovered() { c.text } else { c.text_2 };
            ui.painter().text(cross.center(), Align2::CENTER_CENTER, "×", FontId::proportional(16.0), color);
            if taken.clicked() {
                actions.push((Action::TakeOut, i));
            }
        }
        // Nothing to remove when there is nothing to keep.
        if !(picked && files.len() == 1) {
            let boxed = Rect::from_center_size(Pos2::new(tick_rect.left() + 9.0, y), Vec2::splat(16.0));
            let tick = ui.interact(tick_rect, id.with("tick"), Sense::click());
            let protected = r.is_protected(i);
            if protected {
                tick.on_hover_text("In a folder marked \"Never remove from here\"");
                paint_lock(ui, boxed.center());
            } else {
                let tick = tick.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Space");
                if tick.clicked() {
                    actions.push((Action::Tick, i));
                }
                paint_tick(ui, boxed, ticked, tick_rect.contains(ui.ctx().pointer_hover_pos().unwrap_or_default()));
            }
            let p = ui.painter();
            let label = match (protected, ticked) {
                (true, _) => "Protected",
                (false, true) => "To remove",
                (false, false) => "Remove",
            };
            let color = if ticked { c.danger } else { c.text_2 };
            p.text(Pos2::new(boxed.right() + 7.0, y), Align2::LEFT_CENTER, label, FontId::proportional(13.0), color);
        }
        let p = ui.painter();

        // Preview
        // Videos have two more lines of details. The previews of a group are equally high.
        let videos: Vec<&video::Info> = files.iter().filter_map(|&i| self.previews.video(i)).collect();
        let details_height = if videos.is_empty() { 112.0 } else { 148.0 };
        let view = Rect::from_min_max(
            Pos2::new(inner.left(), inner.top() + 6.0 + 26.0 * lines),
            Pos2::new(inner.right(), inner.bottom() - details_height),
        );
        p.rect_filled(view, CornerRadius::same(8), c.sidebar_bg);
        let mut dimensions = None;
        let mut pages = 0;
        let scroll = self.scrolls.get(&i).copied().unwrap_or_default();
        match self.previews.slots.get(&i) {
            None | Some(Slot::Loading) => {
                ui.put(Rect::from_center_size(view.center(), Vec2::splat(22.0)), egui::Spinner::new());
            }
            Some(Slot::Image { texture, dimensions: d }) => {
                dimensions = *d;
                let size = texture.resolution_vec2();
                let scale = ((view.width() - 16.0) / size.x).min((view.height() - 16.0) / size.y).min(2.0);
                let shown = Rect::from_center_size(view.center(), size * scale);
                let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                p.image(texture.id(), shown, uv, Color32::WHITE);
            }
            Some(Slot::Text { blocks, layout }) => {
                let ((), s) = scroll_area(ui, view, ("text", i), scroll, |ui| show_text(ui, blocks, *layout));
                actions.push((Action::Scrolled(s), i));
            }
            Some(Slot::Pdf { sizes, pages: drawn }) => {
                pages = sizes.len();
                let tiles: Vec<Tile> = sizes.iter().map(|[w, h]| Tile { shape: h / w, label: None }).collect();
                let show = |ui: &mut Ui| show_tiles(ui, &tiles, drawn, Color32::WHITE);
                let (shown, s) = scroll_area(ui, view, ("pdf", i), scroll, show);
                actions.push((Action::Pages(shown.start, shown.end), i));
                actions.push((Action::Scrolled(s), i));
            }
            Some(Slot::Video { info, .. }) if !info.frames => {
                let text = "Windows can't show this video. Its codec isn't installed. The details below are right.";
                let note = p.layout(text.into(), FontId::proportional(12.5), c.text_2, view.width() - 32.0);
                p.galley(view.center() - note.size() / 2.0, note, c.text_2);
            }
            Some(Slot::Video { info, step, pages: drawn }) => {
                // Frames of all videos are equally high, so that the same times are side by side.
                let shape = videos.iter().map(|v| v.height as f32 / v.width as f32).fold(0.0, f32::max);
                let highest = (view.height() - 24.0) / (view.width() - 20.0).max(1.0);
                let shape = shape.min(highest.max(0.3));
                let label = |n: usize| Some(time(n as f64 * step, *step < 1.0));
                let tiles: Vec<Tile> =
                    (0..frame_count(info.seconds, *step)).map(|n| Tile { shape, label: label(n) }).collect();
                let show = |ui: &mut Ui| show_tiles(ui, &tiles, drawn, Color32::BLACK);
                let (shown, s) = scroll_area(ui, view, ("video", i), scroll, show);
                actions.push((Action::Pages(shown.start, shown.end), i));
                actions.push((Action::Scrolled(s), i));
            }
            Some(Slot::Nothing(reason)) => {
                let extension = file.path.extension().map(|e| format!(".{}", e.to_string_lossy().to_uppercase()));
                let big = p.layout_no_wrap(extension.unwrap_or_default(), theme::semibold(24.0), c.text_3);
                let note = p.layout(reason.to_string(), FontId::proportional(12.5), c.text_2, view.width() - 32.0);
                let top = view.center().y - (big.size().y + 6.0 + note.size().y) / 2.0;
                let note_top = top + big.size().y + 6.0;
                p.galley(Pos2::new(view.center().x - big.size().x / 2.0, top), big, c.text_3);
                p.galley(Pos2::new(view.center().x - note.size().x / 2.0, note_top), note, c.text_2);
            }
        }

        // Details
        let mut y = view.bottom() + 10.0;
        let mut line = |text: &str, font: FontId, color: Color32, height: f32| {
            let g = widgets::truncated(ui, text, font, color, inner.width());
            ui.painter().galley(Pos2::new(inner.left(), y), g, color);
            y += height;
        };
        line(&file.name, theme::semibold(14.0), c.text, 21.0);
        line(&r.folder(i), FontId::proportional(12.5), c.text_2, 18.0);
        let mut facts = format!("{}  ·  {}", size(file.size), export::date(file));
        if let Some((w, h)) = dimensions {
            facts += &format!("  ·  {w} × {h}");
        }
        if pages > 0 {
            facts += &format!("  ·  {}", count(pages, "page"));
        }
        line(&facts, FontId::proportional(12.5), c.text_2, 18.0);
        if let Some(v) = self.previews.video(i) {
            let mut facts = format!("{}  ·  {} × {}", time(v.seconds, v.seconds < 60.0), v.width, v.height);
            if let Some(rate) = v.rate {
                facts += &format!("  ·  {} fps", (rate * 100.0).round() / 100.0);
            }
            line(&facts, FontId::proportional(12.5), c.text, 18.0);
            let audio = v.audio.as_ref().map_or("no sound".into(), |a| format!("{a} audio"));
            let facts = format!("{} video  ·  {audio}  ·  {}", v.video, bit_rate(file.size, v.seconds));
            line(&facts, FontId::proportional(12.5), c.text, 18.0);
        }

        let buttons = Rect::from_min_max(Pos2::new(inner.left(), inner.bottom() - 30.0), inner.max);
        let path = file.path.clone();
        ui.scope_builder(egui::UiBuilder::new().max_rect(buttons), |ui| {
            ui.horizontal(|ui| {
                if widgets::ghost_button(ui, "Open").on_hover_text("Enter, or double-click the card").clicked() {
                    system::open(&path);
                }
                if widgets::ghost_button(ui, "Show in folder").clicked() {
                    system::show_in_folder(&path);
                }
            });
        });
    }

    /// What stands out about this file compared with the others in the group.
    fn highlights(&self, files: &[usize], k: usize) -> Vec<String> {
        let r = self.results.as_ref().expect("only shown with results");
        let f = |i: usize| &r.files[i];
        let mut out = Vec::new();
        if self.tab != Tab::Exact
            && let Some(group) = r.exact_of.get(&files[k])
            && let Some(j) = files[..k].iter().position(|i| r.exact_of.get(i) == Some(group))
        {
            out.push(format!("Same content as {}", letter(j)));
        }
        let best = |value: &dyn Fn(usize) -> Option<u64>, label: &str, out: &mut Vec<String>| {
            let values: Vec<Option<u64>> = files.iter().map(|&i| value(i)).collect();
            let known: Vec<u64> = values.iter().flatten().copied().collect();
            let max = known.iter().max();
            if known.len() > 1 && known.iter().min() != max && values[k].as_ref() == max {
                out.push(label.to_string());
            }
        };
        let seconds =
            |i: usize| f(i).modified.and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
        best(&seconds, "Newest", &mut out);
        best(&|i| Some(f(i).size), "Largest", &mut out);
        let pixels = |i: usize| match self.previews.slots.get(&i) {
            Some(Slot::Image { dimensions: Some((w, h)), .. }) => Some(*w as u64 * *h as u64),
            Some(Slot::Video { info, .. }) => Some(info.width as u64 * info.height as u64),
            _ => None,
        };
        best(&pixels, "Most pixels", &mut out);
        best(&|i| self.previews.video(i).map(|v| v.seconds.round() as u64), "Longest", &mut out);
        out
    }
}

/// Next to a single chosen file, or in place of all of them. True when its button is clicked.
pub(super) fn empty_place(ui: &mut Ui, rect: Rect, title: &str) -> bool {
    let c = theme::p();
    let r = rect.shrink(1.0);
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    ui.painter().extend(egui::Shape::dashed_line(&corners, Stroke::new(1.5, c.text_3), 6.0, 5.0));
    let middle = Rect::from_center_size(rect.center(), Vec2::new(rect.width() - 32.0, 110.0));
    let builder = egui::UiBuilder::new().max_rect(middle).layout(egui::Layout::top_down(egui::Align::Center));
    ui.scope_builder(builder, |ui| {
        ui.label(RichText::new(title).font(theme::semibold(16.0)));
        ui.label(RichText::new("You can drop several, from different folders.").color(c.text_2));
        ui.add_space(8.0);
        widgets::primary_button(ui, "Choose files…").clicked()
    })
    .inner
}

/// How far a preview is scrolled.
#[derive(Clone, Copy, Debug)]
pub struct Scroll {
    /// Can be past the end (or before the start) when other previews are longer. The preview
    /// then waits at its end, and is still in step with the others on the way back.
    wanted: Vec2,
    /// As far as it goes.
    max: Vec2,
    /// Height of the part in view.
    page: f32,
}

impl Default for Scroll {
    fn default() -> Self {
        Self { wanted: Vec2::ZERO, max: Vec2::INFINITY, page: 0.0 }
    }
}

impl Scroll {
    fn shown(&self) -> Vec2 {
        self.wanted.clamp(Vec2::ZERO, self.max)
    }
}

/// What a preview reports after it was drawn.
#[derive(Clone, Copy)]
struct Scrolled {
    /// How far the person just scrolled it.
    by: Vec2,
    /// The mouse is on it, or is dragging something, perhaps its scroll bar.
    active: bool,
    max: Vec2,
    page: f32,
}

/// A preview that can be scrolled.
fn scroll_area<R>(
    ui: &mut Ui,
    view: Rect,
    id: (&str, usize),
    at: Scroll,
    content: impl FnOnce(&mut Ui) -> R,
) -> (R, Scrolled) {
    // The cards stand side by side, but what's in them goes from top to bottom.
    let down = egui::Layout::top_down(egui::Align::Min);
    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(view.shrink(4.0)).layout(down));
    ui.set_clip_rect(ui.clip_rect().intersect(view.shrink(4.0)));
    let before = at.shown();
    let out = egui::ScrollArea::both().id_salt(id).auto_shrink(false).scroll_offset(before).show(&mut ui, content);
    let max = (out.content_size - out.inner_rect.size()).max(Vec2::ZERO);
    // When the content or the window changed size, the preview moved by itself.
    let steady = (max - at.max).abs().max_elem() < 0.5;
    let by = if steady { out.state.clamped_offset() - before } else { Vec2::ZERO };
    let active = by != Vec2::ZERO && (ui.rect_contains_pointer(view) || ui.input(|i| i.pointer.any_down()));
    (out.inner, Scrolled { by, active, max, page: out.inner_rect.height() })
}

/// Moves a preview by this much, and the others with it if they scroll together.
fn scroll_by(scrolls: &mut HashMap<usize, Scroll>, files: &[usize], i: usize, by: Vec2, together: bool) {
    let this = scrolls.entry(i).or_default();
    let before = this.shown();
    this.wanted = (before + by).clamp(Vec2::ZERO, this.max);
    let by = this.wanted - before;
    if together {
        for other in files.iter().filter(|o| **o != i) {
            scrolls.entry(*other).or_default().wanted += by;
        }
    }
}

/// Seconds between two frames of a video, so that the longest one has at most 60.
fn frame_step(longest: f64) -> f64 {
    const STEPS: [f64; 11] = [0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0];
    STEPS.into_iter().find(|s| longest / s <= 60.0).unwrap_or(longest / 60.0)
}

/// How many frames are shown. The very end is left out: often nothing can be read there.
fn frame_count(seconds: f64, step: f64) -> usize {
    ((seconds - 0.2).max(0.0) / step).floor() as usize + 1
}

/// "1:02:03", or "0:01.5" with `tenths`.
fn time(seconds: f64, tenths: bool) -> String {
    let n = if tenths { (seconds * 10.0).round() as u64 } else { seconds.round() as u64 * 10 };
    let (s, rest) = (n / 10, n % 10);
    let mut out = if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    };
    if tenths {
        out += &format!(".{rest}");
    }
    out
}

/// "5.2 Mbit/s", for the whole file.
fn bit_rate(bytes: u64, seconds: f64) -> String {
    let rate = bytes as f64 * 8.0 / seconds;
    if rate >= 999_500.0 { format!("{:.1} Mbit/s", rate / 1e6) } else { format!("{:.0} kbit/s", rate / 1e3) }
}

/// The text of a document. Only what is in view is drawn.
fn show_text(ui: &mut Ui, blocks: &[Block], layout: Layout) {
    let c = theme::p();
    ui.spacing_mut().item_spacing.y = if layout == Layout::Prose { 6.0 } else { 0.0 };
    let room = ui.available_width();
    for block in blocks {
        let font = match (block.heading, layout) {
            (true, _) => theme::semibold(13.5),
            (false, Layout::Prose) => FontId::proportional(13.0),
            (false, _) => FontId::monospace(11.5),
        };
        let wrap = if layout == Layout::Table { f32::INFINITY } else { room - 18.0 };
        let galley = ui.painter().layout(block.text.clone(), font, c.text, wrap);
        let above = if block.heading { 8.0 } else { 0.0 };
        let size = Vec2::new(galley.size().x + 18.0, galley.size().y + above);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        if ui.is_rect_visible(rect) {
            ui.painter().galley(rect.min + Vec2::new(8.0, above), galley, c.text);
        }
    }
}

/// A page of a PDF or a frame of a video.
struct Tile {
    /// Height divided by width.
    shape: f32,
    label: Option<String>,
}

/// Pages or frames below one another. Returns the ones in view.
fn show_tiles(
    ui: &mut Ui,
    tiles: &[Tile],
    drawn: &HashMap<usize, Page>,
    background: Color32,
) -> std::ops::Range<usize> {
    let c = theme::p();
    ui.spacing_mut().item_spacing.y = 8.0;
    let width = (ui.available_width() - 12.0).round();
    let gray = Color32::from_gray(130);
    let mut shown: Option<std::ops::Range<usize>> = None;
    for (n, tile) in tiles.iter().enumerate() {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, (width * tile.shape).round()), Sense::hover());
        if !ui.is_rect_visible(rect) {
            continue;
        }
        shown = Some(shown.map_or(n, |s| s.start)..n + 1);
        let p = ui.painter();
        p.rect(rect, 0.0, background, Stroke::new(1.0, c.border), egui::StrokeKind::Outside);
        match drawn.get(&n) {
            Some(Page::Ready(texture)) => {
                let size = texture.resolution_vec2();
                let scale = (rect.width() / size.x).min(rect.height() / size.y);
                let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                p.image(texture.id(), Rect::from_center_size(rect.center(), size * scale), uv, Color32::WHITE);
            }
            Some(Page::Failed) => {
                let text = "This part can't be shown here.";
                p.text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(12.5), gray);
            }
            Some(Page::Loading) | None => {
                let middle = rect.intersect(ui.clip_rect()).center();
                let spinner = egui::Spinner::new().color(gray);
                spinner.paint_at(ui, Rect::from_center_size(middle, Vec2::splat(22.0)));
            }
        }
        if let Some(label) = &tile.label {
            let p = ui.painter();
            let text = p.layout_no_wrap(label.clone(), theme::semibold(12.0), Color32::WHITE);
            let size = text.size() + Vec2::new(12.0, 6.0);
            let spot = Rect::from_min_size(Pos2::new(rect.left() + 6.0, rect.bottom() - size.y - 6.0), size);
            p.rect_filled(spot, 5.0, Color32::from_black_alpha(170));
            p.galley(spot.min + Vec2::new(6.0, 3.0), text, Color32::WHITE);
        }
    }
    shown.unwrap_or(0..0)
}

#[derive(Clone, Copy)]
enum Action {
    Select,
    Tick,
    /// Out of the files chosen by hand.
    TakeOut,
    /// These pages of its PDF are in view (from, up to but not including).
    Pages(usize, usize),
    Scrolled(Scrolled),
}

/// A, B, … Z, then AA, AB, …
fn letter(k: usize) -> String {
    let letter = |n: usize| char::from(b'A' + (n % 26) as u8);
    if k < 26 { letter(k).to_string() } else { format!("{}{}", letter(k / 26 - 1), letter(k)) }
}

/// The tick box of the list and the cards.
pub(super) fn paint_tick(ui: &Ui, rect: Rect, ticked: bool, hovered: bool) {
    let c = theme::p();
    let p = ui.painter();
    if ticked {
        p.rect_filled(rect, CornerRadius::same(4), c.danger);
        let m = rect.center();
        let mark = [Vec2::new(-4.0, 0.2), Vec2::new(-1.2, 3.0), Vec2::new(4.0, -3.2)].map(|v| m + v);
        p.add(egui::Shape::line(mark.to_vec(), Stroke::new(1.8, c.app_bg)));
    } else {
        let color = if hovered { c.text_2 } else { c.text_3 };
        p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.2, color), egui::StrokeKind::Inside);
    }
}

/// A small lock, in place of the tick box of files that are never removed.
pub(super) fn paint_lock(ui: &Ui, center: Pos2) {
    let color = theme::p().text_2;
    let p = ui.painter();
    let body = Rect::from_center_size(center + Vec2::new(0.0, 2.5), Vec2::new(11.0, 8.0));
    p.rect_filled(body, CornerRadius::same(2), color);
    let shackle = [(-3.0, -1.5), (-3.0, -4.5), (-1.6, -6.3), (1.6, -6.3), (3.0, -4.5), (3.0, -1.5)];
    let shackle = shackle.map(|(x, y)| center + Vec2::new(x, y)).to_vec();
    p.add(egui::Shape::line(shackle, Stroke::new(1.5, color)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_frames() {
        assert_eq!(time(3723.4, false), "1:02:03");
        assert_eq!(time(59.96, true), "1:00.0");
        assert_eq!(time(1.5, true), "0:01.5");
        assert_eq!([4.0, 45.0, 600.0, 7200.0, 90000.0].map(frame_step), [0.5, 1.0, 10.0, 120.0, 1500.0]);
        assert_eq!(frame_count(4.0, 0.5), 8);
        assert_eq!(frame_count(0.05, 0.5), 1);
        assert_eq!(bit_rate(1_000_000, 8.0), "1.0 Mbit/s");
        assert_eq!(bit_rate(100_000, 8.0), "100 kbit/s");
    }

    #[test]
    fn previews_scroll_in_step() {
        let long = Scroll { max: Vec2::new(0.0, 1000.0), ..Default::default() };
        let short = Scroll { max: Vec2::new(0.0, 300.0), ..Default::default() };
        let mut s = HashMap::from([(1, long), (2, short), (3, long)]);
        let y = |s: &HashMap<usize, Scroll>| [1, 2, 3].map(|i| s[&i].shown().y);
        let down = |y: f32| Vec2::new(0.0, y);
        // 3 isn't in the group.
        scroll_by(&mut s, &[1, 2], 1, down(200.0), true);
        assert_eq!(y(&s), [200.0, 200.0, 0.0]);
        // The short one waits at its end and is in step again on the way back.
        scroll_by(&mut s, &[1, 2], 1, down(5000.0), true);
        assert_eq!(y(&s), [1000.0, 300.0, 0.0]);
        scroll_by(&mut s, &[1, 2], 1, down(-800.0), true);
        assert_eq!(y(&s), [200.0, 200.0, 0.0]);
        // Lined up by hand, then together again.
        scroll_by(&mut s, &[1, 2], 2, down(50.0), false);
        scroll_by(&mut s, &[1, 2], 1, down(10.0), true);
        assert_eq!(y(&s), [210.0, 260.0, 0.0]);
        scroll_by(&mut s, &[1, 2], 1, down(-500.0), true);
        scroll_by(&mut s, &[1, 2], 1, down(100.0), true);
        assert_eq!(y(&s), [100.0, 150.0, 0.0]);
    }

    #[test]
    fn letters() {
        assert_eq!([0, 1, 25, 26, 27, 51, 52].map(letter), ["A", "B", "Z", "AA", "AB", "AZ", "BA"]);
    }
}
