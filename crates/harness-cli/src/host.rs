//! Explicit host settings hold paths only, never candidate facts or credentials.
use job_harness_core::{Engine, HarnessError};
use job_harness_protocol::remote::Client;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

fn user_settings_base() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(path) = std::env::var_os("APPDATA") {
        return Some(PathBuf::from(path));
    }
    std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config"))
}
/// The jobs browser's upload folder. `jh browser serve` reads it and `jh mcp` on the same
/// host copies each prepared packet's frozen CV into it.
pub fn uploads_dir() -> Option<PathBuf> {
    if let Some(development) = super::development::current() {
        return Some(development.uploads);
    }
    std::env::var_os("XDG_DATA_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .map(|base| base.join("job-harness/approved-uploads"))
}
pub fn settings_path() -> anyhow::Result<PathBuf> {
    if let Some(development) = super::development::current() {
        return Ok(development.settings);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(user_settings_base)
        .ok_or_else(|| {
            HarnessError::new(
                "invalid_arguments",
                "Select --root explicitly or configure a user-owned host settings directory (XDG_CONFIG_HOME, APPDATA on Windows, or HOME).",
            )
        })?;
    Ok(base.join("job-harness/settings.json"))
}

/// The selected workspace, refused unless the host's workspace pins list it.
pub fn resolve(explicit: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    let selected = if let Some(path) = explicit {
        path
    } else if let Some(development) = super::development::current() {
        development_selection(&development)?
    } else if let Some(path) = std::env::var_os("JOB_HARNESS_WORKSPACE") {
        PathBuf::from(path)
    } else {
        read_selection(&settings_path()?, None)?
    };
    Ok(job_harness_core::engine::pinned_root(&selected)?)
}

/// Source CLI and desktop selection share this boundary before any live env fallback.
pub fn development_workspace() -> Option<PathBuf> {
    super::development::current().map(|development| development.workspace)
}

fn development_selection(development: &super::development::Development) -> anyhow::Result<PathBuf> {
    read_selection(&development.settings, Some(&development.workspace))
}

fn read_selection(path: &Path, fallback: Option<&Path>) -> anyhow::Result<PathBuf> {
    if !path.is_file() {
        if let Some(path) = fallback {
            return Ok(path.to_owned());
        }
        return Err(HarnessError::new(
            "invalid_arguments",
            "Select --root PATH or run job-harness configure --workspace PATH.",
        )
        .into());
    }
    let data: Value = serde_json::from_slice(&fs::read(path)?)?;
    if data["schema_version"] == 1 && data["remote"].is_object() && data["workspace"].is_null() {
        return Err(HarnessError::new(
            "invalid_arguments",
            "This host reaches its workspace through jh serve, which only jh call and jh mcp use. Pass --root PATH for local commands.",
        )
        .into());
    }
    if data["schema_version"] == 1 && data["open"].is_array() && data["workspace"].is_null() {
        // Only the desktop app's recent servers are saved here.
        return read_selection(Path::new(""), fallback);
    }
    if data["schema_version"] != 1 || !data["workspace"].is_string() {
        return Err(HarnessError::new(
            "invalid_arguments",
            "Invalid host settings; supply --root or configure your workspace again.",
        )
        .into());
    }
    Ok(PathBuf::from(data["workspace"].as_str().unwrap()))
}

/// Remote mode for `jh call` and `jh mcp`: a `jh serve` socket (`unix:PATH`), from
/// `JOB_HARNESS_REMOTE_URL` or host settings. Source builds read only their development
/// settings.
pub fn remote() -> anyhow::Result<Option<Client>> {
    let url = match super::development::current()
        .is_none()
        .then(|| std::env::var("JOB_HARNESS_REMOTE_URL").ok())
        .flatten()
    {
        Some(url) => url,
        None => {
            let path = settings_path()?;
            let Ok(bytes) = fs::read(&path) else {
                return Ok(None);
            };
            let data: Value = serde_json::from_slice(&bytes)?;
            let Some(url) = data["remote"]["url"].as_str() else {
                return Ok(None);
            };
            url.to_owned()
        }
    };
    Ok(Some(Client::new(&url)?))
}

pub async fn configure_remote(url: &str) -> anyhow::Result<Value> {
    let client = Client::new(url)?;
    let ready = client.call("bootstrap", &json!({})).await;
    if ready["ok"] != true {
        return Err(HarnessError::new(
            "invalid_arguments",
            format!(
                "The server at {url} did not answer bootstrap: {}",
                ready["error"]
            ),
        )
        .into());
    }
    save(json!({"schema_version":1,"remote":{"url":url}}))?;
    Ok(json!({"remote":url,"settings":settings_path()?}))
}

pub fn configure(root: &Path) -> anyhow::Result<Value> {
    let root = root.canonicalize()?;
    let ready = Engine::open(&root)?.call("bootstrap", &json!({}));
    if ready["ok"] != true {
        return Err(HarnessError::new(
            "invalid_arguments",
            "Choose an initialized readable workspace.",
        )
        .into());
    }
    let path = save(json!({"schema_version":1,"workspace":root}))?;
    Ok(
        json!({"workspace":root,"settings":path,"note":"Host-local path only. Credentials stay in the host's secure store."}),
    )
}

/// The servers the desktop app opened recently, newest first, as `jh open` arguments
/// (destination, key path, socket paths; never credentials). A plain app launch reopens
/// each in its own window; `jh configure` replaces the settings and so forgets them.
/// `args` remembers one more, replacing an older entry for the same destination.
pub fn recent_opens(args: Option<&[std::ffi::OsString]>) -> anyhow::Result<Vec<Vec<String>>> {
    let path = settings_path()?;
    let mut settings: Value = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({"schema_version": 1}));
    let mut recent: Vec<Vec<String>> =
        serde_json::from_value(settings["open"].take()).unwrap_or_default();
    let Some(args) = args else { return Ok(recent) };
    let args: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    recent.retain(|old| old.get(1) != args.get(1));
    recent.insert(0, args);
    recent.truncate(5);
    settings["open"] = json!(recent);
    save(settings)?;
    Ok(recent)
}

fn save(settings: Value) -> anyhow::Result<PathBuf> {
    let path = settings_path()?;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid settings destination."))?;
    fs::create_dir_all(parent)?;
    if fs::symlink_metadata(parent)?.file_type().is_symlink() || path.is_symlink() {
        return Err(
            HarnessError::new("invalid_arguments", "Host settings may not use symlinks.").into(),
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(serde_json::to_string_pretty(&settings)?.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(&path)
        .map_err(|_| HarnessError::new("io_error", "Could not save host settings."))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_development_settings_choose_only_the_development_workspace() {
        let root = tempfile::tempdir().unwrap();
        let development = super::super::development::Development {
            workspace: root.path().join("development/workspace"),
            settings: root.path().join("development/host-settings/settings.json"),
            uploads: root.path().join("development/uploads"),
        };
        assert_eq!(
            development_selection(&development).unwrap(),
            development.workspace
        );
        assert!(!development.workspace.exists());
    }

    #[test]
    fn invalid_development_settings_fail_without_falling_back_to_live_settings() {
        let root = tempfile::tempdir().unwrap();
        let development = super::super::development::Development {
            workspace: root.path().join("development/workspace"),
            settings: root.path().join("development-settings.json"),
            uploads: root.path().join("development/uploads"),
        };
        fs::write(
            &development.settings,
            r#"{"schema_version":1,"workspace":null}"#,
        )
        .unwrap();
        assert!(development_selection(&development).is_err());
        assert!(read_selection(&root.path().join("missing.json"), None).is_err());
    }
}
