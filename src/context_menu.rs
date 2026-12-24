//! Adds "Find duplicates with MoBe Twins" to Explorer's right-click menu for folders, the
//! same way as in MoBe Siphon. Written under HKEY_CURRENT_USER, so no administrator rights
//! are needed. On Windows 11 it appears under "Show more options".

use std::io;

use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

/// (registry key, label, folder argument): right-click on a folder, and right-click on the
/// empty space inside a folder.
const ENTRIES: [(&str, &str, &str); 2] = [
    (r"Software\Classes\Directory\shell\MoBeTwins", "Find duplicates with MoBe Twins", "%1"),
    (r"Software\Classes\Directory\Background\shell\MoBeTwins", "Find duplicates in this folder (MoBe Twins)", "%V"),
];

fn command(arg: &str) -> io::Result<String> {
    Ok(format!("\"{}\" \"{arg}\"", std::env::current_exe()?.display()))
}

/// Whether the menu is there and starts this .exe. If the .exe was moved it isn't, and
/// turning the option on again points the menu at the new place.
pub fn is_registered() -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    ENTRIES.iter().all(|(path, _, arg)| {
        let registered = hkcu.open_subkey(format!(r"{path}\command")).and_then(|key| key.get_value::<String, _>(""));
        matches!((registered, command(arg)), (Ok(a), Ok(b)) if a == b)
    })
}

/// Registers the menu for the .exe that is running now.
pub fn register() -> io::Result<()> {
    let icon = format!("{},0", std::env::current_exe()?.display());
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for (path, label, arg) in ENTRIES {
        let (key, _) = hkcu.create_subkey(path)?;
        key.set_value("", &label)?;
        key.set_value("Icon", &icon)?;
        let (command_key, _) = key.create_subkey("command")?;
        command_key.set_value("", &command(arg)?)?;
    }
    Ok(())
}

pub fn unregister() -> io::Result<()> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for (path, _, _) in ENTRIES {
        match hkcu.delete_subkey_all(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}
