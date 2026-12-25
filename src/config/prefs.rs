//! `prefs.toml` — persisted user preferences.
//!
//! Schema:
//! ```toml
//! [view]
//! mode = "detailed"            # "icons" | "detailed"
//! show_hidden = false
//! folders_first = true
//! sort_by = "name"             # "name" | "size" | "type" | "modified"
//! ascending = true
//! zoom = 1.0                   # 0.6 ..= 2.0
//! sidebar_visible = true
//! statusbar_visible = true
//!
//! [behavior]
//! confirm_delete = true
//!
//! [terminal]
//! command = "auto"             # "auto" = try the built-in emulator chain
//! ```
//!
//! Like the other config files this is fail-soft: missing or malformed
//! falls back to defaults and the app still launches.

use serde::{Deserialize, Serialize};
use std::path::Path;

use super::bookmarks::atomic_write;

/// Which grid layout the file pane uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    Icons,
    #[default]
    Detailed,
}

impl ViewMode {
    pub fn label(self) -> &'static str {
        match self {
            ViewMode::Icons => "Icons",
            ViewMode::Detailed => "Detailed List",
        }
    }
}

/// Sort key for the entry list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortBy {
    #[default]
    Name,
    Size,
    Type,
    Modified,
}

impl SortBy {
    pub fn label(self) -> &'static str {
        match self {
            SortBy::Name => "Name",
            SortBy::Size => "Size",
            SortBy::Type => "Type",
            SortBy::Modified => "Modified",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewPrefs {
    pub mode: ViewMode,
    pub show_hidden: bool,
    pub folders_first: bool,
    pub sort_by: SortBy,
    pub ascending: bool,
    pub zoom: f32,
    pub sidebar_visible: bool,
    pub statusbar_visible: bool,
}

impl Default for ViewPrefs {
    fn default() -> Self {
        Self {
            mode: ViewMode::Detailed,
            show_hidden: false,
            folders_first: true,
            sort_by: SortBy::Name,
            ascending: true,
            zoom: 1.0,
            sidebar_visible: true,
            statusbar_visible: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BehaviorPrefs {
    /// Ask before Move-to-Trash / permanent delete. (Permanent delete
    /// always confirms; this governs the trash path and can be disabled
    /// by users who find it noisy, matching Thunar's option.)
    pub confirm_delete: bool,
}

impl Default for BehaviorPrefs {
    fn default() -> Self {
        Self { confirm_delete: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalPrefs {
    /// Command used by "Open in Terminal". `"auto"` (default) uses
    /// `$TERMINAL` if set, else the built-in chain: rs-mrxvt, mrxvt,
    /// urxvt, ghostty, alacritty, tabby, guake. Otherwise the exact
    /// command is split on whitespace and spawned in the target
    /// directory.
    pub command: String,
}

impl Default for TerminalPrefs {
    fn default() -> Self {
        Self {
            command: "auto".into(),
        }
    }
}

/// All persisted preferences.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Prefs {
    #[serde(default)]
    pub view: ViewPrefs,
    #[serde(default)]
    pub behavior: BehaviorPrefs,
    #[serde(default)]
    pub terminal: TerminalPrefs,
}

/// Clamp helper — zoom is user-editable via keyboard, keep it in a
/// sane range even if the TOML was hand-edited.
pub fn clamp_zoom(z: f32) -> f32 {
    z.clamp(0.6, 2.0)
}

impl Prefs {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("prefs.toml");
        match std::fs::read_to_string(&path) {
            Ok(s) => match toml::from_str::<Prefs>(&s) {
                Ok(mut p) => {
                    p.view.zoom = clamp_zoom(p.view.zoom);
                    p
                }
                Err(e) => {
                    log::warn!("malformed {}: {e}", path.display());
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let s = toml::to_string_pretty(self).unwrap_or_default();
        atomic_write(dir.join("prefs.toml"), s.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_prefs() {
        let tmp = std::env::temp_dir().join(format!(
            "runar-fm-prefs-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let mut p = Prefs::default();
        p.view.mode = ViewMode::Icons;
        p.view.sort_by = SortBy::Modified;
        p.view.ascending = false;
        p.view.zoom = 1.4;
        p.view.sidebar_visible = false;
        p.behavior.confirm_delete = false;
        p.terminal.command = "kitty".into();
        p.save(&tmp).unwrap();

        let loaded = Prefs::load(&tmp);
        assert_eq!(loaded.view.mode, ViewMode::Icons);
        assert_eq!(loaded.view.sort_by, SortBy::Modified);
        assert!(!loaded.view.ascending);
        assert!((loaded.view.zoom - 1.4).abs() < f32::EPSILON);
        assert!(!loaded.view.sidebar_visible);
        assert!(!loaded.behavior.confirm_delete);
        assert_eq!(loaded.terminal.command, "kitty");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn missing_file_loads_defaults() {
        let p = Prefs::load(Path::new("/nonexistent/runar-prefs-dir"));
        assert_eq!(p.view.mode, ViewMode::Detailed);
        assert!(p.view.folders_first);
        assert!(p.behavior.confirm_delete);
        assert_eq!(p.terminal.command, "auto");
    }

    #[test]
    fn malformed_file_loads_defaults() {
        let tmp = std::env::temp_dir().join(format!(
            "runar-fm-prefs-bad-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("prefs.toml"), "not [ valid toml").unwrap();
        let p = Prefs::load(&tmp);
        assert_eq!(p.view.mode, ViewMode::Detailed);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn partial_file_uses_section_defaults() {
        let tmp = std::env::temp_dir().join(format!(
            "runar-fm-prefs-part-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(
            tmp.join("prefs.toml"),
            "[behavior]\nconfirm_delete = false\n",
        )
        .unwrap();
        let p = Prefs::load(&tmp);
        assert!(!p.behavior.confirm_delete);
        assert_eq!(p.view.sort_by, SortBy::Name); // untouched section default
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn zoom_clamped() {
        assert!((clamp_zoom(9.0) - 2.0).abs() < f32::EPSILON);
        assert!((clamp_zoom(0.01) - 0.6).abs() < f32::EPSILON);
        assert!((clamp_zoom(1.0) - 1.0).abs() < f32::EPSILON);
    }
}
