//! The skip list: folders, file types and small files that scans leave out.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::names;
use crate::scan::{comparable, real_path};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Skip {
    /// Left out with everything in them.
    pub folders: Vec<PathBuf>,
    /// File types in lower case, without the dot.
    pub types: Vec<String>,
    /// Files with fewer bytes than this are left out.
    pub smaller_than: u64,
}

impl Skip {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Goes by type and size only.
    pub fn skips_file(&self, name: &str, size: u64) -> bool {
        if size < self.smaller_than {
            return true;
        }
        if self.types.is_empty() {
            return false;
        }
        let lower = name.to_lowercase();
        let file_type = names::file_type(name);
        self.types.iter().any(|t| {
            if t.contains('.') {
                // Such as tar.gz, which is more than the last part.
                return lower.strip_suffix(t.as_str()).is_some_and(|rest| rest.ends_with('.'));
            }
            !file_type.is_empty() && file_type == names::file_type(&format!("x.{t}"))
        })
    }

    /// The folders, written so that they can be compared with others.
    pub(crate) fn comparable_folders(&self) -> HashSet<PathBuf> {
        self.folders.iter().map(|f| comparable(&real_path(f))).collect()
    }
}

/// Reads file types the way people write them: "tmp, .log *.iso".
pub fn parse_types(text: &str) -> Vec<String> {
    let mut types: Vec<String> = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';')) {
        let word = word.trim_start_matches(['*', '.']).to_lowercase();
        if !word.is_empty() && !types.contains(&word) {
            types.push(word);
        }
    }
    types
}

/// Whether both are ways to write the same folder.
pub fn same_folder(a: &Path, b: &Path) -> bool {
    comparable(&real_path(a)) == comparable(&real_path(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_as_people_write_them() {
        assert_eq!(parse_types("tmp, .LOG;*.iso  tar.gz,,tmp"), ["tmp", "log", "iso", "tar.gz"]);
        assert!(parse_types(" , *. ; . ").is_empty(), "never everything");
    }

    #[test]
    fn skips_by_type() {
        let skip = Skip { types: parse_types("tmp jpg tar.gz"), ..Default::default() };
        for name in ["a.tmp", "A.TMP", "photo.JPEG", "photo.jpg", "backup.tar.gz"] {
            assert!(skip.skips_file(name, 5), "{name}");
        }
        for name in ["tmp", "a.tmp.txt", "atmp", "photo.png", "backup.gz", "no type"] {
            assert!(!skip.skips_file(name, 5), "{name}");
        }
    }

    #[test]
    fn skips_by_size() {
        let skip = Skip { smaller_than: 1024, ..Default::default() };
        assert!(skip.skips_file("a.txt", 1023) && !skip.skips_file("a.txt", 1024));
        assert!(!Skip::default().skips_file("a.txt", 0) && Skip::default().is_empty());
    }
}
