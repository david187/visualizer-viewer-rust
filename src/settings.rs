//! Persistent settings: snapshot folder and control auto-refresh.
//!
//! Stored as a small JSON file in the default snapshot folder
//! (`Documents/visualizer_viewer/settings.json`) so the location is
//! stable even when the snapshot folder itself is changed.

use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Settings {
    pub snapshot_dir: String,
    /// Poll camera control values so external changes (device buttons,
    /// another app) show up in the UI — the closest equivalent of a
    /// parameter-change callback on standard UVC/DirectShow, which
    /// has no push notification for control changes.
    pub auto_refresh_controls: bool,
    /// YouTube Live stream key (secret; never logged).
    pub youtube_stream_key: String,
    /// WHIP endpoint URL, e.g. http://192.168.1.10:8889/cam/whip
    pub whip_url: String,
    /// Optional WHIP Bearer token (secret; never logged).
    pub whip_token: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            snapshot_dir: default_snapshot_dir().to_string_lossy().into_owned(),
            auto_refresh_controls: true,
            youtube_stream_key: String::new(),
            whip_url: String::new(),
            whip_token: String::new(),
        }
    }
}

/// `Documents/visualizer_viewer` under the user's home directory.
pub fn default_snapshot_dir() -> PathBuf {
    let home = if cfg!(windows) {
        std::env::var_os("USERPROFILE")
    } else {
        std::env::var_os("HOME")
    };
    match home {
        Some(h) => PathBuf::from(h).join("Documents").join("visualizer_viewer"),
        None => PathBuf::from("visualizer_viewer"),
    }
}

fn settings_path() -> PathBuf {
    default_snapshot_dir().join("settings.json")
}

impl Settings {
    pub fn load() -> Self {
        let mut settings = Self::default();
        if let Ok(text) = std::fs::read_to_string(settings_path()) {
            if let Some(dir) = json_string(&text, "snapshot_dir") {
                if !dir.trim().is_empty() {
                    settings.snapshot_dir = dir;
                }
            }
            if let Some(v) = json_bool(&text, "auto_refresh_controls") {
                settings.auto_refresh_controls = v;
            }
            if let Some(v) = json_string(&text, "youtube_stream_key") {
                settings.youtube_stream_key = v;
            }
            if let Some(v) = json_string(&text, "whip_url") {
                settings.whip_url = v;
            }
            if let Some(v) = json_string(&text, "whip_token") {
                settings.whip_token = v;
            }
        }
        settings
    }

    pub fn save(&self) -> std::io::Result<()> {
        let dir = default_snapshot_dir();
        std::fs::create_dir_all(&dir)?;
        let text = format!(
            "{{\n  \"snapshot_dir\": \"{}\",\n  \"auto_refresh_controls\": {},\n  \"youtube_stream_key\": \"{}\",\n  \"whip_url\": \"{}\",\n  \"whip_token\": \"{}\"\n}}\n",
            escape_json(&self.snapshot_dir),
            self.auto_refresh_controls,
            escape_json(&self.youtube_stream_key),
            escape_json(&self.whip_url),
            escape_json(&self.whip_token)
        );
        std::fs::write(settings_path(), text)
    }
}

fn escape_json(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Minimal `"key": "value"` extractor; enough for our own settings file.
fn json_string(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let after_key = &text[text.find(&needle)? + needle.len()..];
    let after_colon = &after_key[after_key.find(':')? + 1..];
    let start = after_colon.find('"')? + 1;
    let rest = &after_colon[start..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            _ => out.push(c),
        }
    }
    None
}

fn json_bool(text: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\"");
    let after_key = &text[text.find(&needle)? + needle.len()..];
    let after_colon = after_key[after_key.find(':')? + 1..].trim_start();
    if after_colon.starts_with("true") {
        Some(true)
    } else if after_colon.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_json_round_trip() {
        let text = "{\n  \"snapshot_dir\": \"C:\\\\Users\\\\david\\\\Documents\\\\visualizer_viewer\",\n  \"auto_refresh_controls\": false\n}\n";
        assert_eq!(
            json_string(text, "snapshot_dir").unwrap(),
            "C:\\Users\\david\\Documents\\visualizer_viewer"
        );
        assert_eq!(json_bool(text, "auto_refresh_controls"), Some(false));
        assert_eq!(json_string(text, "missing"), None);
        let text2 = "{\"youtube_stream_key\": \"abcd-1234\", \"whip_url\": \"http://192.168.1.10:8889/cam/whip\", \"whip_token\": \"tok\" }";
        assert_eq!(json_string(text2, "youtube_stream_key").unwrap(), "abcd-1234");
        assert_eq!(
            json_string(text2, "whip_url").unwrap(),
            "http://192.168.1.10:8889/cam/whip"
        );
        assert_eq!(json_string(text2, "whip_token").unwrap(), "tok");
    }

    #[test]
    fn default_dir_ends_with_visualizer_viewer() {
        assert!(default_snapshot_dir().ends_with("visualizer_viewer"));
    }
}
