//! The skip list in the window: a button on the left, and the window behind it.

use super::*;

use crate::skip::{self, Skip};

/// What "Files smaller than" offers, in bytes.
const SIZES: [u64; 6] = [0, 10 << 10, 100 << 10, 1 << 20, 10 << 20, 100 << 20];

impl Settings {
    pub(super) fn skip(&self) -> Skip {
        Skip {
            folders: self.skip_folders.clone(),
            types: skip::parse_types(&self.skip_types),
            smaller_than: self.skip_smaller_than,
        }
    }
}

impl App {
    pub(super) fn skip_button(&mut self, ui: &mut Ui) {
        ui.add_space(4.0);
        let button =
            egui::Button::new("Skip list…").fill(theme::p().app_bg).stroke(Stroke::new(1.0, theme::p().border));
        let hint = "Folders, file types and small files that scans leave out.";
        if ui.add(button).on_hover_text(hint).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.show_skip = true;
        }
        let text = RichText::new(summary(&self.settings.skip())).size(12.0).color(theme::p().text_2);
        ui.add(egui::Label::new(text).wrap());
    }

    /// Puts folders on the skip list.
    pub(super) fn skip_folders(&mut self, folders: Vec<PathBuf>) {
        for folder in folders {
            let folder = std::path::absolute(&folder).unwrap_or(folder);
            let list = &mut self.settings.skip_folders;
            // Settings are saved as text, which a few odd names can't be.
            if folder.to_str().is_some() && !list.iter().any(|f| skip::same_folder(f, &folder)) {
                list.push(folder);
            }
        }
    }

    pub(super) fn skip_window(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if !self.show_skip {
            return;
        }
        let (mut choose, mut take_off, mut close) = (false, None, false);
        let weak = |text: &str| RichText::new(text).size(12.5).color(theme::p().text_2);
        let popup = Frame::popup(&ctx.global_style()).inner_margin(24.0).corner_radius(12.0);
        egui::Modal::new(egui::Id::unique("skip")).frame(popup).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Skip list");
            ui.label(weak("Every scan leaves these out. Nothing happens to the files themselves."));

            ui.add_space(12.0);
            ui.label(RichText::new("Folders").font(theme::semibold(14.0)));
            egui::ScrollArea::vertical().max_height(190.0).show(ui, |ui| {
                for (n, folder) in self.settings.skip_folders.iter().enumerate() {
                    let row = Frame::new().fill(theme::p().field_bg).corner_radius(8.0);
                    row.inner_margin(Margin::symmetric(10, 2)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let cross = RichText::new("×").size(16.0).color(theme::p().text_2);
                                let hint = "Take off the skip list. The folder itself stays.";
                                if ui.add(egui::Button::new(cross).frame(false)).on_hover_text(hint).clicked() {
                                    take_off = Some(n);
                                }
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    let path = folder.display().to_string();
                                    ui.add(egui::Label::new(&path).truncate()).on_hover_text(path);
                                });
                            });
                        });
                        if self.folders.iter().any(|f| scan::is_inside(&f.path, folder)) {
                            let text = "The folders on your list to check are scanned anyway.";
                            ui.label(weak(text).color(theme::p().warning));
                        }
                    });
                }
            });
            ui.horizontal(|ui| {
                choose = widgets::ghost_button(ui, "Add folder…").clicked();
                ui.label(weak("or drop folders here. Their subfolders are skipped too."));
            });

            ui.add_space(12.0);
            ui.label(RichText::new("File types").font(theme::semibold(14.0)));
            widgets::text_field(ui, &mut self.settings.skip_types, "For example: tmp, log, iso", ui.available_width());
            let types = skip::parse_types(&self.settings.skip_types);
            if !types.is_empty() {
                ui.add(egui::Label::new(weak(&format!("Skips {}", dotted(&types)))).wrap());
            }

            ui.add_space(12.0);
            ui.label(RichText::new("Small files").font(theme::semibold(14.0)));
            let label = |bytes: u64| match bytes {
                0 => "Don't skip small files".to_string(),
                _ => format!("Skip files under {}", round_size(bytes)),
            };
            let current = self.settings.skip_smaller_than;
            egui::ComboBox::from_id_salt("skip size").width(220.0).selected_text(label(current)).show_ui(ui, |ui| {
                for bytes in SIZES {
                    ui.selectable_value(&mut self.settings.skip_smaller_than, bytes, label(bytes));
                }
            });

            ui.add_space(18.0);
            close = widgets::primary_button(ui, "Done").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
        });
        if let Some(n) = take_off {
            self.settings.skip_folders.remove(n);
        }
        if choose {
            let dialog = rfd::FileDialog::new().set_title("Choose one or more folders to skip").set_parent(frame);
            let start = self.settings.skip_folders.last().and_then(|f| f.parent());
            let start = start.or(self.folders.last().map(|f| f.path.as_path()));
            let dialog = if let Some(start) = start { dialog.set_directory(start) } else { dialog };
            self.skip_folders(dialog.pick_folders().unwrap_or_default());
        }
        self.show_skip = !close;
    }
}

/// ".tmp, .log"
fn dotted(types: &[String]) -> String {
    types.iter().map(|t| format!(".{t}")).collect::<Vec<_>>().join(", ")
}

/// "100 KB", for the sizes in the list.
fn round_size(bytes: u64) -> String {
    size(bytes).replace(".0 ", " ")
}

/// The skip list in a few words.
fn summary(skip: &Skip) -> String {
    let mut parts = Vec::new();
    if !skip.folders.is_empty() {
        parts.push(count(skip.folders.len(), "folder"));
    }
    match skip.types.len() {
        0 => {}
        1..=3 => parts.push(dotted(&skip.types)),
        n => parts.push(count(n, "file type")),
    }
    if skip.smaller_than > 0 {
        parts.push(format!("files under {}", round_size(skip.smaller_than)));
    }
    if parts.is_empty() { "Nothing is skipped".into() } else { format!("Skips {}", parts.join(", ")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_skipped() {
        let mut skip = Skip::default();
        assert_eq!(summary(&skip), "Nothing is skipped");
        skip.folders.push("/x".into());
        skip.types = skip::parse_types("tmp log");
        skip.smaller_than = 100 << 10;
        assert_eq!(summary(&skip), "Skips 1 folder, .tmp, .log, files under 100 KB");
        assert_eq!(SIZES.map(round_size)[1..], ["10 KB", "100 KB", "1 MB", "10 MB", "100 MB"]);
    }

    /// The whole way with real files: from the settings to the results.
    #[test]
    fn a_scan_follows_the_skip_list() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.txt", "a.tmp", "b.tmp", "cache/a.txt"] {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "same").unwrap();
        }
        let ctx = egui::Context::default();
        let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None, None);
        app.settings.skip_types = "*.tmp".into();
        app.skip_folders(vec![dir.path().join("cache"), dir.path().join("cache")]);
        assert_eq!(app.settings.skip_folders.len(), 1, "only once");
        app.add_folders(&ctx, vec![dir.path().to_path_buf()]);
        for _ in 0..500 {
            app.poll(&ctx);
            if app.results.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let r = app.results.as_ref().expect("the scan finished");
        assert_eq!((r.files.len(), r.exact.len(), r.exact[0].files.len()), (2, 1, 2));
        assert_eq!(r.skipped, (2, 1));
        assert!(!app.options_changed());
        app.settings.skip_types = "tmp ".into();
        assert!(!app.options_changed(), "the same, written in another way");
        app.settings.skip_types.clear();
        assert!(app.options_changed());
    }

    #[test]
    fn the_settings_are_kept() {
        // Settings from before there was a skip list.
        let mut old = serde_json::to_value(Settings::default()).unwrap();
        old.as_object_mut().unwrap().retain(|k, _| !k.starts_with("skip_") || k == "skip_hidden");
        let mut settings: Settings = serde_json::from_value(old).unwrap();
        assert!(settings.skip().is_empty());
        settings.skip_folders.push("/x".into());
        settings.skip_types = "tmp".into();
        settings.skip_smaller_than = SIZES[2];
        let text = serde_json::to_string(&settings).unwrap();
        assert_eq!(serde_json::from_str::<Settings>(&text).unwrap().skip(), settings.skip());
    }
}
