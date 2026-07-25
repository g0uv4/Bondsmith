//! Platform path and naming abstraction.
//!
//! Every place that used to reach for `%APPDATA%` or a `.exe` suffix goes through
//! here instead, so Windows behaviour is unchanged while macOS and Linux resolve to
//! their own conventions.
use std::path::PathBuf;

/// The user's home directory, or `None` when the environment names none.
/// Windows prefers `USERPROFILE`; Unix prefers `HOME`. Each still falls back to the
/// other so a shell that only sets one keeps working.
pub fn home_opt() -> Option<PathBuf> {
    #[cfg(windows)]
    let primary = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let primary = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));

    primary
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// [`home_opt`] with the historical `"."` fallback, for callers that only build
/// paths and treat a missing agent directory as "agent not present".
pub fn home() -> PathBuf {
    home_opt().unwrap_or_else(|| PathBuf::from("."))
}

/// Roaming application data root (the parent of the Bondsmiths data directory).
///
/// - Windows: `%APPDATA%`
/// - macOS: `~/Library/Application Support`
/// - Linux: `$XDG_DATA_HOME` or `~/.local/share`
fn app_data_root() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| home().join("AppData").join("Roaming"))
    }
    #[cfg(target_os = "macos")]
    {
        home().join("Library").join("Application Support")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| home().join(".local").join("share"))
    }
}

/// Per-user application data root used to detect installed desktop agent apps.
/// macOS detects `.app` bundles instead, so this exists only off macOS.
///
/// - Windows: `%LOCALAPPDATA%`
/// - Linux: `$XDG_DATA_HOME` or `~/.local/share`
#[cfg(not(target_os = "macos"))]
fn local_app_data_root() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| home().join("AppData").join("Local"))
    }
    #[cfg(not(windows))]
    {
        app_data_root()
    }
}

/// `%APPDATA%\Bondsmiths` / `~/Library/Application Support/Bondsmiths`.
pub fn bondsmiths_data_dir() -> PathBuf {
    app_data_root().join("Bondsmiths")
}

/// File name of the hooks sidecar for this platform.
pub const HOOKS_BIN_NAME: &str = if cfg!(windows) {
    "bondsmiths-hooks.exe"
} else {
    "bondsmiths-hooks"
};

/// File name of the Grok CLI binary for this platform.
pub const GROK_BIN_NAME: &str = if cfg!(windows) { "grok.exe" } else { "grok" };

/// Whether a desktop agent app is installed, given the Windows `%LOCALAPPDATA%`
/// sub-path and the macOS `.app` bundle name.
///
/// macOS ships GUI apps as bundles rather than per-user data directories, so the
/// authoritative check there is the bundle in `/Applications` or `~/Applications`;
/// the Application Support directory is only a secondary signal (it can survive an
/// uninstall, so it must never be the sole evidence).
pub fn desktop_app_installed(windows_local_subpath: &[&str], macos_bundle_name: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = windows_local_subpath;
        let bundle = format!("{macos_bundle_name}.app");
        PathBuf::from("/Applications").join(&bundle).exists()
            || home().join("Applications").join(&bundle).exists()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = macos_bundle_name;
        let mut path = local_app_data_root();
        for part in windows_local_subpath {
            path = path.join(part);
        }
        path.exists()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_is_absolute_on_a_normal_environment() {
        // Both CI and a developer machine set one of HOME / USERPROFILE.
        assert_ne!(home(), PathBuf::from("."));
    }

    #[test]
    fn data_dir_is_under_the_platform_app_data_root() {
        let dir = bondsmiths_data_dir();
        assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some("Bondsmiths"));
        assert_eq!(dir.parent(), Some(app_data_root().as_path()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_data_dir_lives_in_application_support() {
        assert_eq!(
            bondsmiths_data_dir(),
            home()
                .join("Library")
                .join("Application Support")
                .join("Bondsmiths")
        );
    }

    #[test]
    fn binary_names_carry_the_exe_suffix_only_on_windows() {
        if cfg!(windows) {
            assert!(HOOKS_BIN_NAME.ends_with(".exe"));
            assert!(GROK_BIN_NAME.ends_with(".exe"));
        } else {
            assert_eq!(HOOKS_BIN_NAME, "bondsmiths-hooks");
            assert_eq!(GROK_BIN_NAME, "grok");
        }
    }
}
