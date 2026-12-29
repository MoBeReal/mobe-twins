//! Saves the results as a CSV file that Excel opens directly.

use std::fmt::Write as _;
use std::path::Path;

use crate::content::ExactGroup;
use crate::names::SimilarGroup;
use crate::scan::FileEntry;

/// `;` where the decimal sign is a comma would suit French Excel, but `sep=,` on the
/// first line makes Excel read commas everywhere. `similar` has the name of each other method.
pub fn csv(files: &[FileEntry], exact: &[ExactGroup], similar: &[(&str, Vec<SimilarGroup>)]) -> String {
    let mut out =
        String::from("\u{feff}sep=,\r\nMethod,Group,Match,File name,Folder,Size (bytes),Modified,BLAKE3 hash\r\n");
    let mut row = |method: &str, group: usize, score: &str, i: usize, hash: &str| {
        let f = &files[i];
        let folder = f.path.parent().unwrap_or(Path::new("")).display().to_string();
        let _ = write!(
            out,
            "{method},{group},{score},{},{},{},{},{hash}\r\n",
            quote(&f.name),
            quote(&folder),
            f.size,
            date(f)
        );
    };
    for (n, g) in exact.iter().enumerate() {
        let hash = g.hash.to_hex();
        for &i in &g.files {
            row("Exact copies", n + 1, "100%", i, hash.as_str());
        }
    }
    for (method, groups) in similar {
        for (n, g) in groups.iter().enumerate() {
            for &i in &g.files {
                row(method, n + 1, &percent(g.score), i, "");
            }
        }
    }
    out
}

pub fn date(file: &FileEntry) -> String {
    file.modified
        .map(|m| chrono::DateTime::<chrono::Local>::from(m).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// Rounded down, so that 99.9% doesn't show as 100%.
pub fn percent(score: f64) -> String {
    format!("{}%", (score * 100.0 + 1e-4).floor())
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_quoted_rows() {
        let file = |p: &str| FileEntry {
            path: p.into(),
            name: p.rsplit('/').next().unwrap().into(),
            size: 5,
            modified: None,
            online_only: false,
        };
        let files = [file("/x/a, \"b\".txt"), file("/x/été.txt")];
        let exact = [ExactGroup { files: vec![0, 1], size: 5, hash: blake3::hash(b"hello") }];
        let text = csv(&files, &exact, &[("Similar names", vec![SimilarGroup { files: vec![0, 1], score: 0.999 }])]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 6);
        assert!(lines[2].starts_with("Exact copies,1,100%,\"a, \"\"b\"\".txt\",\"/x\",5,,ea8f"));
        assert_eq!(lines[5], "Similar names,1,99%,\"été.txt\",\"/x\",5,,");
    }
}
