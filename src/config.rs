//! User configuration: `%APPDATA%\SnowShot\config.json`.
//! A missing or malformed file falls back to defaults (and is rewritten).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Config {
    /// Global capture hotkey: "F1".."F24", single letter "A".."Z", or "PrintScreen".
    pub hotkey: String,
    /// Where PNG files are written. Empty = `%USERPROFILE%\Pictures\SnowShot`.
    pub save_dir: String,
    /// Put the finished image on the clipboard.
    pub copy_to_clipboard: bool,
    /// Write a PNG file on finish.
    pub save_to_file: bool,
    /// Font height (physical pixels) of the text tool.
    pub text_size_px: f32,
    /// How many recent captures to remember in the tray history (0 disables).
    pub history_limit: usize,
    /// Screen recorder encoder: "auto" (default, allow a hardware encoder when
    /// one is available) or "software" (force the Microsoft software encoder).
    pub record_encoder: String,
    /// Screen recorder constant QP (1-51, default 10); 0 disables constant QP
    /// and falls back to plain bitrate-based rate control.
    pub record_qp: u32,
    /// Screen recorder container: "mp4" (default) or "gif".
    pub record_format: String,
    /// Frame rate used for GIF recordings (5-30, default 10).
    pub record_gif_fps: u32,
    /// Alignment guides + magnifier visibility while capturing: "alt"
    /// (default, hold Alt), "always", or "off".
    pub guides: String,
    /// Magnifier zoom factor, screen pixels per sampled pixel (4-20, default 11).
    pub magnifier_zoom: u32,
    /// Show the rule-of-thirds grid inside the selection while guides are on.
    pub guides_thirds: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: "F1".to_string(),
            save_dir: String::new(),
            copy_to_clipboard: true,
            save_to_file: true,
            text_size_px: 22.0,
            history_limit: 30,
            record_encoder: "auto".to_string(),
            record_qp: 10,
            record_format: "mp4".to_string(),
            record_gif_fps: 10,
            guides: "alt".to_string(),
            magnifier_zoom: 11,
            guides_thirds: false,
        }
    }
}

/// Parse configuration text; never fails (bad JSON / missing fields → defaults).
pub fn parse(text: &str) -> Config {
    serde_json::from_str::<Config>(text)
        .map(|mut c| {
            if c.text_size_px < 8.0 || c.text_size_px > 200.0 {
                c.text_size_px = 22.0;
            }
            if c.history_limit > 200 {
                c.history_limit = 200;
            }
            c.record_encoder = match c.record_encoder.trim().to_ascii_lowercase().as_str() {
                "software" | "sw" => "software".to_string(),
                _ => "auto".to_string(),
            };
            if c.record_qp > 51 {
                c.record_qp = 10;
            }
            c.record_format = match c.record_format.trim().to_ascii_lowercase().as_str() {
                "gif" | "animation" => "gif".to_string(),
                _ => "mp4".to_string(),
            };
            if !(5..=30).contains(&c.record_gif_fps) {
                c.record_gif_fps = 10;
            }
            c.guides = match c.guides.trim().to_ascii_lowercase().as_str() {
                "always" | "on" => "always".to_string(),
                "off" | "none" | "never" => "off".to_string(),
                _ => "alt".to_string(),
            };
            if !(4..=20).contains(&c.magnifier_zoom) {
                c.magnifier_zoom = 11;
            }
            c
        })
        .unwrap_or_default()
}

pub fn config_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join("SnowShot");
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

pub fn load() -> Config {
    let path = config_path();
    match fs::read_to_string(&path) {
        Ok(text) => {
            let cfg = parse(&text);
            if serde_json::from_str::<Config>(&text).is_err() {
                // Malformed file: keep a backup, then rewrite defaults.
                let _ = fs::write(path.with_extension("json.bak"), &text);
                let _ = save(&cfg);
            }
            cfg
        }
        Err(_) => {
            let cfg = Config::default();
            let _ = save(&cfg);
            cfg
        }
    }
}

pub fn save(cfg: &Config) -> std::io::Result<()> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(cfg).unwrap_or_else(|_| "{}".to_string());
    fs::write(path, text)
}

impl Config {
    pub fn resolve_save_dir(&self) -> PathBuf {
        let raw = self.save_dir.trim();
        if !raw.is_empty() {
            return PathBuf::from(raw);
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.is_empty() {
                return Path::new(&profile).join("Pictures").join("SnowShot");
            }
        }
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("shots")
    }

    /// Virtual-key code for the configured hotkey (falls back to F1 = 0x70).
    pub fn hotkey_vk(&self) -> u32 {
        parse_hotkey(&self.hotkey).unwrap_or(0x70)
    }
}

pub fn parse_hotkey(name: &str) -> Option<u32> {
    let s = name.trim().to_ascii_uppercase();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('F') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x70 + (n - 1));
            }
            return None;
        }
    }
    if s == "PRINTSCREEN" || s == "PRTSC" || s == "SNAPSHOT" {
        return Some(0x2C);
    }
    let bytes = s.as_bytes();
    if bytes.len() == 1 {
        let c = bytes[0];
        if c.is_ascii_uppercase() {
            return Some(c as u32);
        }
        if c.is_ascii_digit() {
            return Some(c as u32);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_values() {
        let c = Config::default();
        assert_eq!(c.hotkey, "F1");
        assert!(c.copy_to_clipboard);
        assert!(c.save_to_file);
        assert_eq!(c.hotkey_vk(), 0x70);
        assert_eq!(c.history_limit, 30);
    }

    #[test]
    fn record_encoder_is_normalised() {
        assert_eq!(parse("{}").record_encoder, "auto");
        assert_eq!(parse(r#"{ "record_encoder": "hardware" }"#).record_encoder, "auto");
        assert_eq!(parse(r#"{ "record_encoder": "software" }"#).record_encoder, "software");
        assert_eq!(parse(r#"{ "record_encoder": "SW" }"#).record_encoder, "software");
        assert_eq!(parse(r#"{ "record_encoder": "bogus" }"#).record_encoder, "auto");
    }

    #[test]
    fn record_qp_is_sane() {
        assert_eq!(parse("{}").record_qp, 10);
        assert_eq!(parse(r#"{ "record_qp": 0 }"#).record_qp, 0);
        assert_eq!(parse(r#"{ "record_qp": 22 }"#).record_qp, 22);
        assert_eq!(parse(r#"{ "record_qp": 51 }"#).record_qp, 51);
        assert_eq!(parse(r#"{ "record_qp": 52 }"#).record_qp, 10);
    }

    #[test]
    fn record_format_and_gif_fps_are_normalised() {
        assert_eq!(parse("{}").record_format, "mp4");
        assert_eq!(parse("{}").record_gif_fps, 10);
        assert_eq!(parse(r#"{ "record_format": "GIF" }"#).record_format, "gif");
        assert_eq!(parse(r#"{ "record_format": "mp4" }"#).record_format, "mp4");
        assert_eq!(parse(r#"{ "record_format": "webp" }"#).record_format, "mp4");
        assert_eq!(parse(r#"{ "record_gif_fps": 15 }"#).record_gif_fps, 15);
        assert_eq!(parse(r#"{ "record_gif_fps": 30 }"#).record_gif_fps, 30);
        assert_eq!(parse(r#"{ "record_gif_fps": 31 }"#).record_gif_fps, 10);
        assert_eq!(parse(r#"{ "record_gif_fps": 4 }"#).record_gif_fps, 10);
        assert_eq!(parse(r#"{ "record_gif_fps": 0 }"#).record_gif_fps, 10);
    }

    #[test]
    fn guides_and_magnifier_are_normalised() {
        let d = Config::default();
        assert_eq!(d.guides, "alt");
        assert_eq!(d.magnifier_zoom, 11);
        assert!(!d.guides_thirds);
        assert_eq!(parse("{}").guides, "alt");
        assert_eq!(parse(r#"{ "guides": "ALWAYS" }"#).guides, "always");
        assert_eq!(parse(r#"{ "guides": "on" }"#).guides, "always");
        assert_eq!(parse(r#"{ "guides": "off" }"#).guides, "off");
        assert_eq!(parse(r#"{ "guides": "nonsense" }"#).guides, "alt");
        assert_eq!(parse(r#"{ "magnifier_zoom": 4 }"#).magnifier_zoom, 4);
        assert_eq!(parse(r#"{ "magnifier_zoom": 20 }"#).magnifier_zoom, 20);
        assert_eq!(parse(r#"{ "magnifier_zoom": 3 }"#).magnifier_zoom, 11);
        assert_eq!(parse(r#"{ "magnifier_zoom": 21 }"#).magnifier_zoom, 11);
        assert!(parse(r#"{ "guides_thirds": true }"#).guides_thirds);
    }

    #[test]
    fn history_limit_is_clamped() {
        assert_eq!(parse(r#"{ "history_limit": 0 }"#).history_limit, 0);
        assert_eq!(parse(r#"{ "history_limit": 5 }"#).history_limit, 5);
        assert_eq!(parse(r#"{ "history_limit": 9999 }"#).history_limit, 200);
    }

    #[test]
    fn parse_empty_and_garbage_fall_back() {
        assert_eq!(parse(""), Config::default());
        assert_eq!(parse("{not json"), Config::default());
        assert_eq!(parse("[1,2,3]"), Config::default());
    }

    #[test]
    fn parse_partial_keeps_defaults() {
        let c = parse(r#"{ "hotkey": "F4", "save_to_file": false }"#);
        assert_eq!(c.hotkey, "F4");
        assert!(!c.save_to_file);
        assert!(c.copy_to_clipboard);
        assert_eq!(c.save_dir, "");
    }

    #[test]
    fn text_size_is_sanitised() {
        assert_eq!(parse(r#"{ "text_size_px": 1 }"#).text_size_px, 22.0);
        assert_eq!(parse(r#"{ "text_size_px": 30.0 }"#).text_size_px, 30.0);
    }

    #[test]
    fn hotkey_parsing() {
        assert_eq!(parse_hotkey("F1"), Some(0x70));
        assert_eq!(parse_hotkey(" f12 "), Some(0x7B));
        assert_eq!(parse_hotkey("F24"), Some(0x87));
        assert_eq!(parse_hotkey("F25"), None);
        assert_eq!(parse_hotkey("a"), Some(0x41));
        assert_eq!(parse_hotkey("PrintScreen"), Some(0x2C));
        assert_eq!(parse_hotkey(""), None);
        assert_eq!(parse_hotkey("F0"), None);
        assert_eq!(parse_hotkey("Ctrl+F1"), None);
    }
}
