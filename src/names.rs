//! Method 2: files whose names look alike.
//!
//! 1. Each name is cleaned up: no extension, accents, capitals or punctuation, and no
//!    copy marks such as "(1)", " - Copy", "Copie de" or "_DUPLICATE".
//! 2. Numbers, months, Roman numerals and a last single letter are set aside. They
//!    usually tell *different* files apart (IMG_0001 / IMG_0002, June / July,
//!    Part II / Part III, Annex A / Annex B), so by default they must be the same.
//! 3. The rest is scored by how few letters have to be typed, removed, replaced or
//!    swapped to turn one name into the other, with the words in their own order and
//!    in alphabetical order. The better score counts.
//! 4. A group only holds files that are *all* similar enough to one another.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rapidfuzz::distance::osa;
use rayon::prelude::*;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

use crate::Progress;
use crate::scan::FileEntry;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NameOptions {
    /// How alike two names must be, from 0.0 to 1.0.
    pub min_score: f64,
    /// Numbers, months and the like must be the same.
    pub same_numbers: bool,
    /// Which files may be compared, by their type.
    pub types: TypeMatch,
}

/// Which file types are compared with one another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TypeMatch {
    /// Pictures with pictures, videos with videos, documents with documents, and so on.
    /// A type that belongs to no kind is only compared with itself.
    #[default]
    SameKind,
    /// Only the same type (.jpg and .jpeg count as the same).
    SameType,
    /// Any file with any file.
    Any,
}

impl TypeMatch {
    pub const ALL: [TypeMatch; 3] = [TypeMatch::SameKind, TypeMatch::SameType, TypeMatch::Any];

    pub fn label(self) -> &'static str {
        match self {
            TypeMatch::SameKind => "Same kind of file",
            TypeMatch::SameType => "Same file type only",
            TypeMatch::Any => "Any file type",
        }
    }
}

/// The kinds of files, for [`TypeMatch::SameKind`]. Extensions in lower case.
pub const KINDS: [(&str, &[&str]); 9] = [
    (
        "Pictures",
        &[
            "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "tif", "tiff", "webp", "heic", "heif", "avif", "ico",
            "svg", "psd", "raw", "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2", "raf",
        ],
    ),
    (
        "Videos",
        &["mp4", "m4v", "mov", "avi", "mkv", "wmv", "webm", "mpg", "mpeg", "mts", "m2ts", "ts", "3gp", "flv", "vob"],
    ),
    (
        "Music and sound",
        &["mp3", "m4a", "aac", "wav", "flac", "ogg", "oga", "opus", "wma", "aif", "aiff", "mid", "midi"],
    ),
    (
        "Documents",
        &[
            "doc", "docx", "docm", "dot", "dotx", "odt", "rtf", "txt", "text", "md", "markdown", "wpd", "pages", "pdf",
            "xps", "htm", "html", "mht", "mhtml",
        ],
    ),
    ("Spreadsheets", &["xls", "xlsx", "xlsm", "xlsb", "xlt", "xltx", "ods", "csv", "tsv", "numbers"]),
    ("Presentations", &["ppt", "pptx", "pptm", "pps", "ppsx", "pot", "potx", "odp", "key"]),
    ("E-books", &["epub", "mobi", "azw", "azw3", "fb2", "djvu", "cbz", "cbr"]),
    ("Emails", &["msg", "eml", "emlx", "oft"]),
    ("Archives", &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "cab", "iso"]),
];

/// The kind a type belongs to, if any. `extension` is in lower case.
pub fn kind_of(extension: &str) -> Option<&'static str> {
    KINDS.iter().find(|(_, types)| types.contains(&extension)).map(|(kind, _)| *kind)
}

#[derive(Clone, Debug, PartialEq)]
pub struct SimilarGroup {
    /// Positions in the file list.
    pub files: Vec<usize>,
    /// Score of the two least similar names in the group.
    pub score: f64,
}

#[derive(Default, Debug)]
pub struct NameResult {
    pub groups: Vec<SimilarGroup>,
    /// There were too many similar names to compare them all.
    pub cut_short: bool,
}

/// Shorter names than this must be the same: one letter changes everything in them.
const SHORT: usize = 4;
/// Keeps memory in check when nearly everything looks alike.
pub(crate) const MAX_PAIRS: usize = 5_000_000;

/// A cleaned-up name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    /// All the words, joined.
    text: String,
    /// The same words in alphabetical order, joined.
    sorted: String,
    /// Numbers, months, Roman numerals, last single letter; in order.
    ids: Vec<String>,
}

/// Finds the files with similar names.
pub fn find(
    files: &[FileEntry],
    options: NameOptions,
    cancel: &AtomicBool,
    progress: &(dyn Fn(Progress) + Sync),
) -> NameResult {
    // Files whose cleaned-up names are the same share one key, and only keys are compared.
    // Keys that can never match (other type, other numbers) go in separate blocks.
    type BlockId = (String, Vec<String>);
    let mut blocks: HashMap<BlockId, HashMap<Key, Vec<usize>>> = HashMap::new();
    // Files removed since the scan have an empty name.
    for (i, f) in files.iter().enumerate().filter(|(_, f)| !f.name.is_empty()) {
        let (stem, extension) = split_name(&f.name);
        let key = clean(stem);
        let kind = match options.types {
            TypeMatch::SameKind => kind_of(&extension).map_or(extension, str::to_string),
            TypeMatch::SameType => extension,
            TypeMatch::Any => String::new(),
        };
        let ids = if options.same_numbers { key.ids.clone() } else { Vec::new() };
        blocks.entry((kind, ids)).or_default().entry(key).or_default().push(i);
    }

    let total: u64 = blocks.values().map(|b| b.len() as u64).sum();
    let done = AtomicUsize::new(0);
    let pairs_found = AtomicUsize::new(0);
    let step = |n: usize| {
        let done = (done.fetch_add(n, Ordering::Relaxed) + n) as u64;
        progress(Progress { stage: "Comparing names", done, total, ..Default::default() });
    };

    let mut groups: Vec<SimilarGroup> = blocks
        .into_par_iter()
        .flat_map_iter(|(_, block)| {
            let mut keys: Vec<(Prepared, Vec<usize>)> =
                block.into_iter().map(|(key, files)| (Prepared::new(&key), files)).collect();
            keys.sort_by(|a, b| (a.0.text.len(), &a.0.text, &a.1).cmp(&(b.0.text.len(), &b.0.text, &b.1)));
            let pairs = similar_pairs(&keys, options.min_score, cancel, &pairs_found, &step);
            let files: Vec<Vec<usize>> = keys.into_iter().map(|(_, files)| files).collect();
            cluster(&files, pairs)
        })
        .collect();

    if cancel.load(Ordering::Relaxed) {
        return NameResult::default();
    }
    groups.sort_by(|a, b| a.files.cmp(&b.files));
    NameResult { groups, cut_short: pairs_found.into_inner() >= MAX_PAIRS }
}

/// The file's type in lower case, with equal types merged (jpeg = jpg). Empty if it has none.
pub fn file_type(name: &str) -> String {
    split_name(name).1
}

/// Splits off the extension, in lower case and with equal types merged (jpeg = jpg).
fn split_name(name: &str) -> (&str, String) {
    let path = Path::new(name);
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    // "Report v1.2 final" has no extension: real ones are short and have no spaces.
    if extension.len() > 10 || extension.contains(' ') {
        return (name, String::new());
    }
    let extension = extension.to_lowercase();
    let merged = match extension.as_str() {
        "jpeg" | "jpe" => "jpg",
        "tiff" => "tif",
        "htm" => "html",
        "mpeg" => "mpg",
        "yml" => "yaml",
        "markdown" => "md",
        other => other,
    };
    (stem, merged.to_string())
}

/// Lower case, no accents, "œ" as "oe".
fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.nfkd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase) {
        match c {
            'œ' => out.push_str("oe"),
            'æ' => out.push_str("ae"),
            'ß' => out.push_str("ss"),
            'ø' => out.push('o'),
            c => out.push(c),
        }
    }
    out
}

fn clean(stem: &str) -> Key {
    let folded = fold(stem);
    let words = words(strip_copy_marks(&folded));
    if words.is_empty() {
        // Nothing but symbols: compare as is.
        return Key { text: folded.clone(), sorted: folded, ids: Vec::new() };
    }
    let last = words.len() - 1;
    let ids = words.iter().enumerate().filter_map(|(i, w)| identifier(w, i == last)).collect();
    let text = words.concat();
    let mut sorted = words;
    sorted.sort_unstable();
    Key { text, sorted: sorted.concat(), ids }
}

/// Removes what Windows, macOS, browsers and people add to the name of a copy, in
/// English and French.
fn strip_copy_marks(name: &str) -> &str {
    let edge = |c: char| c.is_whitespace() || matches!(c, '_' | '-' | '–' | '.');
    let mut s = name.trim_matches(edge);
    for prefix in ["copy of ", "copie de ", "copie d'", "copie d’"] {
        while let Some(rest) = s.strip_prefix(prefix).map(|r| r.trim_start_matches(edge)).filter(|r| !r.is_empty()) {
            s = rest;
        }
    }
    while let Some(rest) = strip_one_mark(s).map(|r| r.trim_end_matches(edge)).filter(|r| !r.is_empty()) {
        s = rest;
    }
    s
}

fn strip_one_mark(s: &str) -> Option<&str> {
    const MARKS: [&str; 4] = ["copy", "copie", "duplicate", "duplicata"];
    // "(1)", "(copy)". Four digits are more likely a year.
    if let Some(open) = s.strip_suffix(')').and_then(|r| r.rfind('(')) {
        let inside = s[open + 1..s.len() - 1].trim();
        let number = (1..=3).contains(&inside.len()) && inside.bytes().all(|b| b.is_ascii_digit());
        return (number || MARKS.contains(&inside)).then_some(&s[..open]);
    }
    // "copy", "copy 2" as separate words at the end.
    let without_number = s.trim_end_matches(|c: char| c.is_ascii_digit());
    let digits = s.len() - without_number.len();
    let mut candidates = vec![s];
    if (1..=3).contains(&digits) {
        candidates.push(without_number.trim_end_matches([' ', '_', '-']));
    }
    candidates.into_iter().find_map(|c| {
        let rest = MARKS.iter().find_map(|m| c.strip_suffix(m))?;
        rest.ends_with(|c: char| !c.is_alphanumeric()).then_some(rest)
    })
}

/// Splits into words; digits and letters are separate words ("img0042" → "img", "42").
fn words(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut previous = None; // whether the last character was a digit
    for c in s.chars() {
        if !c.is_alphanumeric() {
            // The apostrophe in "l'été" separates too.
            previous = None;
            continue;
        }
        let digit = c.is_numeric();
        match out.last_mut() {
            Some(word) if previous == Some(digit) => word.push(c),
            _ => out.push(c.to_string()),
        }
        previous = Some(digit);
    }
    for word in &mut out {
        if word.starts_with('0') {
            let trimmed = word.trim_start_matches('0');
            *word = if trimmed.is_empty() { "0".into() } else { trimmed.into() };
        }
    }
    out
}

/// What this word stands for if it is the kind that tells files apart.
fn identifier(word: &str, last: bool) -> Option<String> {
    if word.starts_with(char::is_numeric) {
        return Some(word.to_string());
    }
    if let Some(month) = month(word) {
        return Some(format!("month {month}"));
    }
    let roman = matches!(
        word,
        "ii" | "iii"
            | "iv"
            | "vi"
            | "vii"
            | "viii"
            | "ix"
            | "xi"
            | "xii"
            | "xiii"
            | "xiv"
            | "xv"
            | "xvi"
            | "xvii"
            | "xviii"
            | "xix"
            | "xx"
    );
    (roman || (last && word.chars().count() == 1)).then(|| word.to_string())
}

/// English and French month names, without accents.
fn month(word: &str) -> Option<u8> {
    Some(match word {
        "january" | "jan" | "janvier" | "janv" => 1,
        "february" | "feb" | "fevrier" | "fevr" | "fev" => 2,
        "march" | "mar" | "mars" => 3,
        "april" | "apr" | "avril" | "avr" => 4,
        "may" | "mai" => 5,
        "june" | "jun" | "juin" => 6,
        "july" | "jul" | "juillet" | "juil" => 7,
        "august" | "aug" | "aout" => 8,
        "september" | "sep" | "sept" | "septembre" => 9,
        "october" | "oct" | "octobre" => 10,
        "november" | "nov" | "novembre" => 11,
        "december" | "dec" | "decembre" => 12,
        _ => return None,
    })
}

/// A key made ready for fast comparing.
struct Prepared {
    text: Vec<char>,
    /// Only when it differs from `text`.
    sorted: Option<Vec<char>>,
    /// How often each letter occurs. Two names can't be closer than these are.
    letters: [u8; 40],
}

impl Prepared {
    fn new(key: &Key) -> Self {
        let text: Vec<char> = key.text.chars().collect();
        let mut letters = [0u8; 40];
        for &c in &text {
            let slot = match c {
                'a'..='z' => c as usize - 'a' as usize,
                '0'..='9' => 26 + c as usize - '0' as usize,
                c => 36 + c as usize % 4,
            };
            letters[slot] = letters[slot].saturating_add(1);
        }
        Self { sorted: (key.sorted != key.text).then(|| key.sorted.chars().collect()), text, letters }
    }

    /// The fewest changes that could turn one into the other, judging by the letters alone.
    fn least_changes(&self, other: &Self) -> usize {
        let (mut more, mut fewer) = (0usize, 0usize);
        for (&a, &b) in self.letters.iter().zip(&other.letters) {
            more += a.saturating_sub(b) as usize;
            fewer += b.saturating_sub(a) as usize;
        }
        more.max(fewer)
    }
}

/// Two keys that are similar enough.
pub(crate) struct Pair {
    pub a: u32,
    pub b: u32,
    pub score: f32,
}

/// All pairs of keys that score at least `min_score`. `keys` is sorted by length.
fn similar_pairs(
    keys: &[(Prepared, Vec<usize>)],
    min_score: f64,
    cancel: &AtomicBool,
    found: &AtomicUsize,
    step: &(dyn Fn(usize) + Sync),
) -> Vec<Pair> {
    (0..keys.len())
        .into_par_iter()
        .with_min_len(16)
        .flat_map_iter(|i| {
            let a = &keys[i].0;
            let mut out = Vec::new();
            if keys.len() > 1 && !cancel.load(Ordering::Relaxed) && found.load(Ordering::Relaxed) < MAX_PAIRS {
                let compare = osa::BatchComparator::new(a.text.iter().copied());
                let compare_sorted = osa::BatchComparator::new(a.sorted.as_ref().unwrap_or(&a.text).iter().copied());
                let cutoff = osa::Args::default().score_cutoff(min_score);
                for (j, (b, _)) in keys.iter().enumerate().skip(i + 1) {
                    // The longer name decides how many changes are allowed.
                    let longest = b.text.len();
                    let allowed = ((1.0 - min_score) * longest as f64 + 1e-9).floor() as usize;
                    if longest - a.text.len() > allowed {
                        break; // and all the following names are longer still
                    }
                    let score = if a.text == b.text {
                        1.0
                    } else if a.text.len() < SHORT || a.least_changes(b) > allowed {
                        continue;
                    } else {
                        let plain = compare.normalized_similarity_with_args(b.text.iter().copied(), &cutoff);
                        let sorted = if a.sorted.is_some() || b.sorted.is_some() {
                            let b = b.sorted.as_ref().unwrap_or(&b.text);
                            compare_sorted.normalized_similarity_with_args(b.iter().copied(), &cutoff)
                        } else {
                            None
                        };
                        match plain.into_iter().chain(sorted).reduce(f64::max) {
                            Some(score) => score,
                            None => continue,
                        }
                    };
                    out.push(Pair { a: i as u32, b: j as u32, score: score as f32 });
                }
                found.fetch_add(out.len(), Ordering::Relaxed);
            }
            step(1);
            out
        })
        .collect()
}

/// Joins the best pairs first, and only when everything in both groups is similar enough.
/// Otherwise A≈B, B≈C, C≈D would put A and D together even if they look nothing alike.
///
/// `files` has the files of each key; `pairs` has the similar keys, the lower number first.
pub(crate) fn cluster(files: &[Vec<usize>], mut pairs: Vec<Pair>) -> Vec<SimilarGroup> {
    pairs.sort_by(|x, y| y.score.total_cmp(&x.score).then((x.a, x.b).cmp(&(y.a, y.b))));
    let scores: HashMap<(u32, u32), f32> = pairs.iter().map(|p| ((p.a, p.b), p.score)).collect();

    let mut group_of: Vec<usize> = (0..files.len()).collect();
    let mut groups: Vec<(Vec<u32>, f32)> = (0..files.len() as u32).map(|i| (vec![i], 1.0)).collect();
    for p in &pairs {
        let (g, h) = (group_of[p.a as usize], group_of[p.b as usize]);
        if g == h {
            continue;
        }
        let mut lowest = groups[g].1.min(groups[h].1);
        let all_similar = groups[g].0.iter().all(|&x| {
            groups[h].0.iter().all(|&y| match scores.get(&(x.min(y), x.max(y))) {
                Some(&score) => {
                    lowest = lowest.min(score);
                    true
                }
                None => false,
            })
        });
        if all_similar {
            // Move the smaller group into the larger one.
            let (into, from) = if groups[g].0.len() >= groups[h].0.len() { (g, h) } else { (h, g) };
            let moved = std::mem::take(&mut groups[from].0);
            for &k in &moved {
                group_of[k as usize] = into;
            }
            groups[into].0.extend(moved);
            groups[into].1 = lowest;
        }
    }

    groups
        .into_iter()
        .map(|(members, score)| {
            let mut group: Vec<usize> = members.iter().flat_map(|&k| files[k as usize].iter().copied()).collect();
            group.sort_unstable();
            SimilarGroup { files: group, score: score as f64 }
        })
        .filter(|g| g.files.len() > 1)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const DEFAULT: NameOptions = NameOptions { min_score: 0.85, same_numbers: true, types: TypeMatch::SameKind };

    fn groups(names: &[&str], options: NameOptions) -> Vec<Vec<String>> {
        let files: Vec<FileEntry> = names
            .iter()
            .map(|n| FileEntry {
                path: n.into(),
                name: n.rsplit('/').next().unwrap().into(),
                size: 1,
                modified: None,
                online_only: false,
            })
            .collect();
        let result = find(&files, options, &AtomicBool::new(false), &|_| {});
        result.groups.iter().map(|g| g.files.iter().map(|&i| names[i].to_string()).collect()).collect()
    }

    fn matches(a: &str, b: &str) -> bool {
        !groups(&[a, b], DEFAULT).is_empty()
    }

    #[test]
    fn copy_marks_are_ignored() {
        let name = "Budget report.xlsx";
        for copy in [
            "Budget report (1).xlsx",
            "Budget report(12).xlsx",
            "Budget report - Copy.xlsx",
            "Budget report - Copy (2).xlsx",
            "Budget report - Copy - Copy.xlsx",
            "Budget report copy 3.xlsx",
            "Copy of Budget report.xlsx",
            "Copie de Budget report.xlsx",
            "Budget report - Copie.xlsx",
            "Budget report_DUPLICATE.xlsx",
            "Budget report_DUPLICATE (1).xlsx",
            "budget_report.XLSX",
            "BudgetReport.xlsx",
        ] {
            assert_eq!(clean(split_name(copy).0), Key { ..clean("budget report") }, "{copy}");
            assert!(matches(name, copy), "{copy}");
        }
        // A name that is nothing but a mark stays, and years are not marks.
        assert_eq!(clean("copy").text, "copy");
        assert_eq!(clean("(1)").text, "1");
        assert_eq!(clean("Photocopy").text, "photocopy");
        assert_eq!(clean("Budget (2024)").ids, ["2024"]);
    }

    #[test]
    fn typos_accents_and_word_order() {
        assert!(matches("Quarterly results.docx", "Quaterly results.docx"));
        assert!(matches("Quarterly results.docx", "Quartelry results.docx"));
        assert!(matches("Été à Montréal.jpg", "ete a montreal.jpeg"));
        assert!(matches("Pink Floyd - Time.mp3", "Time - Pink Floyd.mp3"));
        assert!(matches("2024-06-01 minutes.docx", "minutes 2024-06-01.docx"));
        assert!(!matches("Holiday plans.docx", "Budget report.docx"));
        assert!(!matches("cat.jpg", "car.jpg"));
    }

    #[test]
    fn numbers_and_the_like_tell_files_apart() {
        for (a, b) in [
            ("IMG_0001.jpg", "IMG_0002.jpg"),
            ("Report 2023.docx", "Report 2024.docx"),
            ("Presentation v1.pptx", "Presentation v2.pptx"),
            ("Monthly summary January.docx", "Monthly summary June.docx"),
            ("Report-Jan.docx", "Report-Jun.docx"),
            ("Sommaire mensuel juin.docx", "Sommaire mensuel juillet.docx"),
            ("Final report part II.docx", "Final report part III.docx"),
            ("Supporting annex A.docx", "Supporting annex B.docx"),
        ] {
            assert!(!matches(a, b), "{a} / {b}");
            assert!(
                !groups(&[a, b], NameOptions { same_numbers: false, min_score: 0.7, ..DEFAULT }).is_empty(),
                "{a} / {b}"
            );
        }
        assert!(matches("Episode 007.mp3", "episode_7.mp3"));
        assert!(matches("IMG_0001.jpg", "IMG_0001 (1).jpg"));
    }

    #[test]
    fn file_types() {
        let with = |types, a: &str, b: &str| !groups(&[a, b], NameOptions { types, ..DEFAULT }).is_empty();
        // Same kind: alike within a kind, never across kinds.
        for (a, b) in [
            ("Beach day.jpg", "Beach day.PNG"),
            ("Beach day.heic", "beach day (1).jpeg"),
            ("Wedding.mov", "Wedding.mp4"),
            ("Letter to Anne.docx", "Letter to Anne.txt"),
            ("Letter to Anne.docx", "Letter to Anne.pdf"),
            ("Budget 2026.xlsx", "Budget 2026.csv"),
            ("Kickoff deck.pptx", "Kickoff deck.ppt"),
            ("Song for June.mp3", "Song for June.flac"),
        ] {
            assert!(with(TypeMatch::SameKind, a, b), "{a} / {b}");
            assert!(!with(TypeMatch::SameType, a, b), "{a} / {b}");
        }
        for (a, b) in [
            ("Beach day.jpg", "Beach day.mp4"),
            ("Budget 2026.xlsx", "Budget 2026.docx"),
            ("Kickoff deck.pptx", "Kickoff deck.pdf"),
            ("main.rs", "main.py"),                // types of no kind stay apart
            ("Report final", "Report final.docx"), // no type at all
        ] {
            assert!(!with(TypeMatch::SameKind, a, b), "{a} / {b}");
            assert!(with(TypeMatch::Any, a, b), "{a} / {b}");
        }
        assert!(with(TypeMatch::SameType, "Beach day.jpg", "Beach day.JPEG"));
        assert!(!with(TypeMatch::SameType, "Beach day.jpg", "Beach day.png"));
        assert!(with(TypeMatch::SameKind, "main.rs", "main (1).rs"));
        // No type is in two kinds.
        let all: Vec<&str> = KINDS.iter().flat_map(|(_, t)| t.iter().copied()).collect();
        assert_eq!(all.len(), all.iter().collect::<HashSet<_>>().len());
        assert_eq!(split_name("Report v1.2 final"), ("Report v1.2 final", String::new()));
        assert_eq!(split_name("README"), ("README", String::new()));
        assert_eq!(split_name("a.tar.JPEG"), ("a.tar", "jpg".into()));
    }

    #[test]
    fn a_chain_of_small_changes_is_not_one_group() {
        // Each name is one letter away from the next, the ends are four away.
        let names = ["aaaaaaaaaa.txt", "aaaaaaaaab.txt", "aaaaaaaabb.txt", "aaaaaaabbb.txt", "aaaaaabbbb.txt"];
        for g in groups(&names, DEFAULT) {
            assert_eq!(g.len(), 2, "{g:?}");
        }
    }

    #[test]
    fn symbols_and_other_alphabets() {
        assert!(!matches("---.txt", "+++.txt"));
        assert!(matches("Отчет за квартал.docx", "отчет_за_квартал (1).docx"));
        assert!(matches("a/---.txt", "b/---.txt"));
    }

    /// The shortcuts must not change the outcome: compare with checking every pair in full.
    #[test]
    fn shortcuts_find_the_same_pairs() {
        let parts = ["report", "budget", "bugdet", "final", "fnal", "summary", "sumary", "plan", "plans"];
        let mut keys: Vec<(Prepared, Vec<usize>)> = Vec::new();
        for (i, a) in parts.iter().enumerate() {
            for b in parts {
                keys.push((Prepared::new(&clean(&format!("{a} {b}"))), vec![i]));
            }
        }
        keys.sort_by_key(|k| k.0.text.len());
        for min_score in [0.6, 0.75, 0.85, 0.95] {
            let fast = similar_pairs(&keys, min_score, &AtomicBool::new(false), &AtomicUsize::new(0), &|_| {});
            let mut slow = 0;
            for i in 0..keys.len() {
                for j in i + 1..keys.len() {
                    let (a, b) = (&keys[i].0, &keys[j].0);
                    let s = |x: &[char], y: &[char]| osa::normalized_similarity(x.iter().copied(), y.iter().copied());
                    let sorted = s(a.sorted.as_ref().unwrap_or(&a.text), b.sorted.as_ref().unwrap_or(&b.text));
                    slow += (s(&a.text, &b.text).max(sorted) >= min_score) as usize;
                }
            }
            assert_eq!(fast.len(), slow, "at {min_score}");
        }
    }
}
