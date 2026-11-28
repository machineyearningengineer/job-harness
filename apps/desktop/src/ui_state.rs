//! Device-local interface preferences (layout toggles, reduce motion, chosen agent
//! and model). Career facts and board data always come from the ledger; this file
//! only remembers how the window was arranged so it reopens the same way.
use crate::chat_bridge::AgentOptions;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiState {
    pub reduce_motion: bool,
    #[serde(default = "default_true")]
    pub desktop_notifications: bool,
    pub show_archive: bool,
    pub only_attention: bool,
    pub interviews_expanded: bool,
    pub collapsed_cols: Vec<String>,
    pub chat_open: bool,
    pub chat_width: Option<u32>,
    pub drawer_width: Option<u32>,
    pub agent_kind: Option<String>,
    pub agent: AgentOptions,
    /// Fast mode by workspace (`WorkspaceTarget::key`), so each window keeps its own.
    pub fast_mode: BTreeMap<String, bool>,
    /// The server's own name for each remote workspace, so the next launch shows it
    /// from the first frame instead of the tunnel's.
    pub remote_labels: BTreeMap<String, String>,
    pub last_seen_activity_at: Option<String>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            reduce_motion: false,
            desktop_notifications: true,
            show_archive: false,
            only_attention: false,
            interviews_expanded: false,
            collapsed_cols: Vec::new(),
            chat_open: false,
            chat_width: None,
            drawer_width: None,
            agent_kind: None,
            agent: AgentOptions::default(),
            fast_mode: BTreeMap::new(),
            remote_labels: BTreeMap::new(),
            last_seen_activity_at: None,
        }
    }
}

impl UiState {
    pub fn path() -> Option<PathBuf> {
        if let Ok(custom) = std::env::var("JOB_HARNESS_UI_STATE_PATH")
            && !custom.trim().is_empty()
        {
            return Some(PathBuf::from(custom));
        }
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        let dir = if cfg!(target_os = "macos") {
            home.join("Library/Application Support/Job Harness")
        } else if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            PathBuf::from(xdg).join("job-harness")
        } else {
            home.join(".config/job-harness")
        };
        Some(dir.join("ui-state.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Other workspaces' entries, as saved by their windows, survive this window's save.
    fn keep_other_workspaces_of(mut self, on_disk: Self) -> Self {
        let mut all = on_disk.fast_mode;
        all.append(&mut self.fast_mode);
        self.fast_mode = all;
        let mut labels = on_disk.remote_labels;
        labels.append(&mut self.remote_labels);
        self.remote_labels = labels;
        self
    }

    /// Atomic write (temp file + rename) so a crash never leaves a half-written file.
    pub fn save(&self) -> Result<()> {
        let path = Self::path().context("No home directory")?;
        let state = self.clone().keep_other_workspaces_of(Self::load());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&state)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::UiState;

    #[test]
    fn unknown_or_missing_fields_fall_back_to_defaults() {
        let s: UiState = serde_json::from_str(r#"{"reduce_motion":true,"future":1}"#).unwrap();
        assert!(s.reduce_motion);
        assert!(!s.chat_open);
        assert!(s.agent.model.is_none());
    }

    #[test]
    fn fast_mode_is_kept_per_workspace() {
        // A file from before fast mode was per workspace: its global flag is not inherited.
        let old: UiState = serde_json::from_str(r#"{"agent":{"fast_mode":true}}"#).unwrap();
        assert!(!old.agent.fast_mode && old.fast_mode.is_empty());

        let on = |key: &str, fast| UiState {
            fast_mode: [(key.to_owned(), fast)].into(),
            ..UiState::default()
        };
        let disk = on("Remote (a)", true).keep_other_workspaces_of(UiState::default());
        let disk = on("Remote (b)", false).keep_other_workspaces_of(disk);
        assert_eq!(disk.fast_mode.get("Remote (a)"), Some(&true));
        assert_eq!(disk.fast_mode.get("Remote (b)"), Some(&false));
        let disk = on("Remote (a)", false).keep_other_workspaces_of(disk);
        assert_eq!(disk.fast_mode.get("Remote (a)"), Some(&false));
    }
}
