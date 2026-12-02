//! "Start at login": an XDG autostart entry in `~/.config/autostart` (no root needed).

use std::path::PathBuf;

const FILE_NAME: &str = "dexns-viewer.desktop";

fn entry_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("autostart").join(FILE_NAME)
}

pub fn is_enabled() -> bool {
    std::fs::read_to_string(entry_path())
        .map(|t| !t.lines().any(|l| l.trim().eq_ignore_ascii_case("Hidden=true") || l.trim().eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")))
        .unwrap_or(false)
}

pub fn set(enabled: bool) -> bool {
    let path = entry_path();
    if !enabled {
        return match std::fs::remove_file(&path) {
            Ok(()) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        };
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = exe.display().to_string();
    // Quote per the Desktop Entry spec: wrap in double quotes and escape \ " ` $.
    let quoted: String = exe.chars().flat_map(|c| if matches!(c, '\\' | '"' | '`' | '$') { vec!['\\', c] } else { vec![c] }).collect();
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Dexcom / Nightscout Viewer\nComment=Glucose widget for Dexcom Share and Nightscout\nExec=\"{quoted}\"\nIcon=dexns-viewer\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    );
    if let Some(dir) = path.parent() {
        if std::fs::create_dir_all(dir).is_err() {
            return false;
        }
    }
    std::fs::write(path, text).is_ok()
}

/// If the program was moved or reinstalled elsewhere, keep the start-up entry pointing at the current location.
pub fn refresh_path() {
    if is_enabled() {
        set(true);
    }
}
