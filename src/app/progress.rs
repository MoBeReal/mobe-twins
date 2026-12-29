//! How far the background work is: the steps of a scan with what they found, counts, the
//! time that is left and the file being read.

use super::*;

use std::collections::VecDeque;

/// The time left is worked out from the speed of this last stretch.
const STRETCH: Duration = Duration::from_secs(60);
/// Sooner than this it would only be a guess.
const FIRST_GUESS: Duration = Duration::from_secs(4);

/// The last report of the background work, and how fast it goes.
#[derive(Default)]
pub(super) struct Tracker {
    now: Progress,
    /// When how much was done, at most once a second.
    past: VecDeque<(Instant, u64)>,
}

impl Tracker {
    pub(super) fn update(&mut self, new: Progress, at: Instant) {
        if new.stage == self.now.stage {
            // Reports of several threads can come in the wrong order.
            let done = self.now.done.max(new.done);
            let file = new.file.or(self.now.file.take());
            self.now = Progress { done, file, ..new };
        } else {
            self.now = new;
            self.past.clear();
        }
        if self.past.back().is_none_or(|(t, _)| at.duration_since(*t) >= Duration::from_secs(1)) {
            self.past.push_back((at, self.now.done));
        }
        while self.past.len() > 2 && at.duration_since(self.past[0].0) > STRETCH {
            self.past.pop_front();
        }
    }

    /// How long this stage still takes, if that can be told.
    fn left(&self, at: Instant) -> Option<Duration> {
        let (since, before) = *self.past.front()?;
        let took = at.duration_since(since);
        let done = self.now.done.checked_sub(before).filter(|n| *n > 0)?;
        let to_do = self.now.total.checked_sub(self.now.done).filter(|n| *n > 0)?;
        (took >= FIRST_GUESS).then(|| took.mul_f64(to_do as f64 / done as f64))
    }

    /// How far along (if known), and in words.
    fn describe(&self) -> (Option<f32>, String) {
        let p = &self.now;
        if p.total == 0 {
            let text = if p.done > 0 { format!("{} so far", count(p.done as usize, "file")) } else { String::new() };
            return (None, text);
        }
        let mut text = if p.bytes {
            format!("{} of {}", size(p.done), size(p.total))
        } else {
            format!("{} of {}", number(p.done as usize), number(p.total as usize))
        };
        if p.remembered > 0 {
            text += &format!(" (and {} known from before)", number(p.remembered as usize));
        }
        (Some((p.done as f32 / p.total as f32).min(1.0)), text)
    }

    /// The file being read, with its folder.
    fn file(&self) -> Option<String> {
        let path = self.now.file.as_ref()?;
        let name = path.file_name().map(Path::new);
        let folder = path.parent().and_then(Path::file_name);
        Some(match (folder, name) {
            (Some(folder), Some(name)) => Path::new(folder).join(name).display().to_string(),
            _ => path.display().to_string(),
        })
    }
}

/// The steps of a scan: their names and, once they are done, what came out.
#[derive(Default)]
pub(super) struct Steps(Vec<(&'static str, Option<String>)>);

impl Steps {
    pub(super) fn of_scan(settings: &Settings) -> Self {
        let on = |tab: &Tab| match tab {
            Tab::Exact => settings.exact,
            Tab::Names => settings.names,
            _ => settings.look_percent(*tab).is_some(),
        };
        let tabs = Tab::ALL.into_iter().filter(on).map(|t| t.label());
        Self(std::iter::once("List the files").chain(tabs).map(|label| (label, None)).collect())
    }

    /// The step that was running is done.
    pub(super) fn finish(&mut self, result: String) {
        if let Some(step) = self.0.iter_mut().find(|s| s.1.is_none()) {
            step.1 = Some(result);
        }
    }

    /// Position of the step that is running.
    fn current(&self) -> usize {
        self.0.iter().take_while(|s| s.1.is_some()).count()
    }
}

impl Job {
    /// One line for the bottom of the window.
    pub(super) fn line(&self) -> String {
        let (steps, tracker) = (self.steps.lock().unwrap(), self.progress.lock().unwrap());
        let mut text = String::new();
        if steps.current() < steps.0.len() {
            text += &format!("Step {} of {}: ", steps.current() + 1, steps.0.len());
        }
        text += &format!("{}… {}", tracker.now.stage, tracker.describe().1);
        if let Some(left) = tracker.left(Instant::now()) {
            text += &format!(", {}", time_left(left));
        }
        if let Some(file) = tracker.file() {
            text += &format!("   {file}");
        }
        text
    }

    /// The height of `view`, more or less.
    pub(super) fn view_height(&self) -> f32 {
        200.0 + 28.0 * self.steps.lock().unwrap().0.len() as f32
    }

    /// The steps of a scan, with the details of the one that is running.
    pub(super) fn view(&self, ui: &mut Ui) {
        let (steps, tracker) = (self.steps.lock().unwrap(), self.progress.lock().unwrap());
        let c = theme::p();
        let weak = |text: String| egui::Label::new(RichText::new(text).size(13.0).color(c.text_2)).truncate();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Scanning…").font(theme::semibold(18.0)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(weak(clock(self.started.elapsed()))).on_hover_text("Time since the scan started");
            });
        });
        ui.add_space(10.0);
        let current = steps.current();
        for (n, (label, result)) in steps.0.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.set_height(20.0);
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                let (middle, p) = (rect.center(), ui.painter());
                if n < current {
                    p.circle_filled(middle, 8.0, c.success);
                    let line = [(-3.5, 0.0), (-1.0, 2.5), (3.5, -2.5)].map(|(x, y)| middle + Vec2::new(x, y));
                    p.line(line.to_vec(), Stroke::new(1.8, c.app_bg));
                } else if n == current {
                    egui::Spinner::new().size(16.0).color(c.accent).paint_at(ui, rect);
                } else {
                    p.circle_stroke(middle, 7.0, Stroke::new(1.5, c.border));
                }
                let text = RichText::new(*label);
                ui.label(match n.cmp(&current) {
                    std::cmp::Ordering::Equal => text.font(theme::semibold(14.0)),
                    std::cmp::Ordering::Less => text,
                    std::cmp::Ordering::Greater => text.color(c.text_3),
                });
                let left = || tracker.left(Instant::now()).filter(|_| n == current).map(time_left);
                if let Some(result) = result.clone().or_else(left) {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(weak(result));
                    });
                }
            });
            if n == current {
                Frame::new().inner_margin(Margin { left: 26, top: 0, right: 0, bottom: 8 }).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 5.0;
                    let (part, text) = tracker.describe();
                    ui.add(egui::ProgressBar::new(part.unwrap_or(0.0)).desired_height(8.0).fill(c.accent));
                    let stage = if tracker.now.stage.is_empty() { "Starting" } else { tracker.now.stage };
                    ui.add(weak(if text.is_empty() { format!("{stage}…") } else { format!("{stage}: {text}") }));
                    // An empty line keeps the steps below in their place.
                    ui.add(weak(tracker.file().unwrap_or(" ".into())));
                });
            }
        }
    }
}

/// "2:05" or "1:02:05"
pub(super) fn clock(time: Duration) -> String {
    let s = time.as_secs();
    if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }
}

fn time_left(time: Duration) -> String {
    let minutes = (time.as_secs_f64() / 60.0).round() as u64;
    match minutes {
        _ if time.as_secs() < 50 => "less than a minute left".into(),
        0..60 => format!("about {} min left", minutes.max(1)),
        _ => format!("about {} h {} min left", minutes / 60, minutes % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(stage: &'static str, done: u64) -> Progress {
        Progress { stage, done, total: 100, ..Default::default() }
    }

    #[test]
    fn says_how_long_it_still_takes() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut t = Tracker::default();
        t.update(report("a", 0), at(0));
        t.update(report("a", 1), at(2));
        assert_eq!(t.left(at(2)), None, "too soon to tell");
        for s in 3..=20 {
            t.update(report("a", s / 2), at(s));
        }
        assert_eq!(t.describe(), (Some(0.1), "10 of 100".into()));
        assert_eq!(t.left(at(20)).map(time_left), Some("about 3 min left".into()));
        // Slower from here on: only the last minute counts.
        for s in 21..=140 {
            t.update(report("a", 10 + (s - 20) / 10), at(s));
        }
        assert_eq!(t.left(at(140)).map(|d| d.as_secs() / 60), Some(13));
        // A late report of another thread doesn't turn it back, and a new stage starts afresh.
        t.update(report("a", 3), at(141));
        assert_eq!(t.now.done, 22);
        t.update(report("b", 1), at(150));
        assert_eq!((t.now.done, t.left(at(150))), (1, None));
        assert_eq!(time_left(Duration::from_secs(20)), "less than a minute left");
        assert_eq!(time_left(Duration::from_secs(55)), "about 1 min left");
        assert_eq!(time_left(Duration::from_secs(3900)), "about 1 h 5 min left");
        assert_eq!(
            (clock(Duration::from_secs(65)), clock(Duration::from_secs(3725))),
            ("1:05".into(), "1:02:05".into())
        );
    }

    #[test]
    fn names_the_file_until_another_one_starts() {
        let mut t = Tracker::default();
        t.update(Progress { file: Some("/x/Holiday/a.mp4".into()), ..report("a", 0) }, Instant::now());
        t.update(Progress { remembered: 1200, ..report("a", 1) }, Instant::now());
        assert_eq!(t.file().map(|f| f.replace('\\', "/")), Some("Holiday/a.mp4".into()));
        assert_eq!(t.describe().1, "1 of 100 (and 1,200 known from before)");
        t.update(report("b", 0), Instant::now());
        assert_eq!(t.file(), None);
    }

    #[test]
    fn steps_follow_the_settings() {
        let settings = Settings { names: false, videos: true, ..Default::default() };
        let mut steps = Steps::of_scan(&settings);
        let labels: Vec<&str> = steps.0.iter().map(|s| s.0).collect();
        assert_eq!(labels, ["List the files", "Exact copies", "Similar videos"]);
        steps.finish("3 files".into());
        assert_eq!((steps.current(), steps.0[0].1.as_deref()), (1, Some("3 files")));
    }
}
