//! Opens files and folders with the system's own programs.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Opens a file with its usual program, or a folder in Explorer.
pub fn open(path: &Path) {
    if cfg!(test) {
        return; // tests press Enter and double-click
    }
    #[cfg(windows)]
    let _ = Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(path).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(path).spawn();
}

/// Opens the Recycle Bin in Explorer.
#[cfg(windows)]
pub fn open_recycle_bin() {
    if !cfg!(test) {
        let _ = Command::new("explorer").arg("shell:RecycleBinFolder").spawn();
    }
}

/// Opens a page of the project on GitHub in the browser. Other addresses are ignored.
pub fn open_web_page(url: &str) {
    if cfg!(test) || !crate::update::is_github_url(url) {
        return;
    }
    #[cfg(windows)]
    let _ = Command::new("explorer").arg(url).spawn();
    #[cfg(not(windows))]
    open(Path::new(url));
}

/// Opens the file's folder with the file selected.
pub fn show_in_folder(path: &Path) {
    if cfg!(test) {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer wants the quotes around the path only, not around the whole argument.
        let mut select = std::ffi::OsString::from("/select,\"");
        select.push(path);
        select.push("\"");
        let _ = Command::new("explorer").raw_arg(select).spawn();
    }
    #[cfg(not(windows))]
    open(path.parent().unwrap_or(path));
}

/// The folder given on the command line. For the root of a drive, Explorer's menu passes
/// `"D:\"`, where the backslash turns the closing quote into part of the text: `D:"`.
pub fn folder_argument(arg: OsString) -> PathBuf {
    match arg.to_str().and_then(|s| s.strip_suffix('"')) {
        Some(drive) => format!("{drive}\\").into(),
        None => arg.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_roots_from_explorer() {
        for (arg, folder) in [("D:\"", "D:\\"), ("D:\\", "D:\\"), ("C:\\Été 2026", "C:\\Été 2026")] {
            assert_eq!(folder_argument(arg.into()), PathBuf::from(folder));
        }
    }
}
