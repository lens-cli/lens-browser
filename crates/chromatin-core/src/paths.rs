use std::env;
use std::path::{Path, PathBuf};

pub fn chromatin_home() -> PathBuf {
    if let Ok(home) = env::var("CHROMATIN_HOME") {
        return PathBuf::from(home);
    }
    let user_home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    user_home.join(".lens")
}

pub fn profiles_root() -> PathBuf {
    chromatin_home().join("profiles")
}

pub fn sessions_root() -> PathBuf {
    chromatin_home().join("sessions")
}

pub fn vault_root() -> PathBuf {
    chromatin_home().join("vault")
}

pub fn runtime_dir() -> PathBuf {
    if let Ok(dir) = env::var("CHROMATIN_RUNTIME_DIR") {
        return PathBuf::from(dir);
    }
    if env::var_os("CHROMATIN_HOME").is_some() {
        return chromatin_home().join("run");
    }
    if cfg!(target_os = "macos") {
        let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        return home
            .join("Library")
            .join("Application Support")
            .join("chromatin");
    }
    if cfg!(windows) {
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("chromatin");
        }
    }
    if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime).join("chromatin");
    }
    chromatin_home().join("run")
}

pub fn is_inside(parent: &Path, child: &Path) -> bool {
    match child.strip_prefix(parent) {
        Ok(rel) => !rel.as_os_str().is_empty() && !rel.starts_with(".."),
        Err(_) => false,
    }
}
