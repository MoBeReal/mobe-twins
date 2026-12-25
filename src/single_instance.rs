//! Only one copy of the app runs at a time. A second launch (for example from
//! the Start menu while the app sits in the tray) wakes the copy that is already
//! running and exits, so there is one tray icon and one set of results.
//!
//! The copies talk over a local socket (a named pipe on Windows).

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::time::Duration;

pub use interprocess::local_socket::Listener;
use interprocess::local_socket::{GenericNamespaced, ListenerOptions, Stream, prelude::*};
use serde::{Deserialize, Serialize};

/// What a second launch asks the running copy to do.
#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    /// A folder to scan. `None` means "just show the window".
    pub folder: Option<String>,
}

pub enum Start {
    /// This is the only copy; it listens for later launches (if it could).
    First(Option<Listener>),
    /// Another copy got the request; this one should exit.
    Handed,
}

fn socket_name() -> String {
    let user = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default();
    format!("MoBeTwins-{user}.sock")
}

/// Decides whether this launch is the first copy.
pub fn start(folder: Option<&Path>) -> Start {
    start_as(&socket_name(), folder)
}

fn start_as(name: &str, folder: Option<&Path>) -> Start {
    // The folder must travel as text; in the rare case it can't, run on our own.
    let folder = match folder.map(|f| f.to_str()) {
        Some(None) => return Start::First(None),
        Some(Some(folder)) => Some(folder.to_string()),
        None => None,
    };
    let request = Request { folder };
    let Ok(name) = name.to_ns_name::<GenericNamespaced>() else {
        return Start::First(None);
    };

    // Two copies can start at once, so try a few times: hand over, or become the listener.
    for _ in 0..20 {
        if send(&name, &request).is_ok() {
            return Start::Handed;
        }
        match ListenerOptions::new().name(name.clone()).create_sync() {
            Ok(listener) => return Start::First(Some(listener)),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    Start::First(None)
}

/// After an update: waits for the old version to close and takes its place. (Handing over to
/// it, as `start` does, would close the new version instead.)
pub fn take_over() -> Start {
    take_over_as(&socket_name())
}

fn take_over_as(name: &str) -> Start {
    if let Ok(name) = name.to_ns_name::<GenericNamespaced>() {
        for _ in 0..300 {
            match ListenerOptions::new().name(name.clone()).create_sync() {
                Ok(listener) => return Start::First(Some(listener)),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }
    Start::First(None)
}

fn send(name: &interprocess::local_socket::Name<'_>, request: &Request) -> std::io::Result<()> {
    let mut conn = BufReader::new(Stream::connect(name.borrow())?);
    let mut line = serde_json::to_string(request)?;
    line.push('\n');
    conn.get_mut().write_all(line.as_bytes())?;
    // Wait for the answer, so we only exit once the request was received.
    let mut answer = String::new();
    conn.read_line(&mut answer)?;
    if answer.trim() == "ok" { Ok(()) } else { Err(std::io::Error::other("no answer")) }
}

/// Handles later launches on a background thread for as long as the app runs.
pub fn serve(listener: Listener, on_request: impl Fn(Request) + Send + 'static) {
    std::thread::spawn(move || {
        for conn in listener.incoming().filter_map(Result::ok) {
            let mut conn = BufReader::new(conn);
            let mut line = String::new();
            if conn.read_line(&mut line).is_err() {
                continue;
            }
            if let Ok(request) = serde_json::from_str::<Request>(&line) {
                let _ = conn.get_mut().write_all(b"ok\n");
                on_request(request);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_version_waits_until_the_old_one_has_closed() {
        let name = format!("MoBeTwins-test-update-{}.sock", std::process::id());
        let Start::First(Some(old)) = start_as(&name, None) else { panic!("should be the first") };
        let closing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(old);
        });
        let started = std::time::Instant::now();
        assert!(matches!(take_over_as(&name), Start::First(Some(_))));
        assert!(started.elapsed() >= Duration::from_millis(300));
        closing.join().unwrap();
    }

    #[test]
    fn a_second_launch_hands_its_folder_to_the_first() {
        let name = format!("MoBeTwins-test-{}.sock", std::process::id());
        let Start::First(Some(listener)) = start_as(&name, None) else { panic!("should be the first") };
        let (tx, rx) = std::sync::mpsc::channel();
        serve(listener, move |request| tx.send(request.folder).unwrap());
        for folder in [None, Some("C:\\Été \"2026\"\nx")] {
            assert!(matches!(start_as(&name, folder.map(Path::new)), Start::Handed));
            assert_eq!(rx.recv().unwrap().as_deref(), folder);
        }
    }
}
