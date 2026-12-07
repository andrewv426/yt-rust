use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::auth::{AuthError, OAuthClientConfig, OAuthScope};

pub const APPLICATION_SUPPORT_SUBDIR: &str = "yt-rust";
pub const GOOGLE_CLIENT_FILENAME: &str = "google-client.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigLoadError {
    Missing { expected_path: Option<PathBuf> },
    Invalid { source: String, detail: String },
}

impl ConfigLoadError {
    pub fn expected_path(&self) -> Option<&Path> {
        match self {
            Self::Missing { expected_path } => expected_path.as_deref(),
            Self::Invalid { .. } => None,
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::Missing { expected_path } => match expected_path {
                Some(path) => format!(
                    "No Google OAuth client file was found at {}.",
                    path.display()
                ),
                None => "No Google OAuth client credentials are configured.".to_string(),
            },
            Self::Invalid { source, detail } => {
                format!("Could not load Google OAuth credentials from {source}: {detail}")
            }
        }
    }
}

pub fn is_readonly_env() -> bool {
    std::env::var("YTRUST_OAUTH_READONLY").is_ok_and(|raw| is_truthy(&raw))
}

fn is_truthy(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
}

pub fn default_google_client_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let home_path = PathBuf::from(home);
    if home_path.as_os_str().is_empty() {
        return None;
    }
    Some(
        home_path
            .join("Library")
            .join("Application Support")
            .join(APPLICATION_SUPPORT_SUBDIR),
    )
}

pub fn default_google_client_path() -> Option<PathBuf> {
    default_google_client_dir().map(|dir| dir.join(GOOGLE_CLIENT_FILENAME))
}

pub fn load_oauth_config(
    bundled_fallback: Option<&Path>,
) -> Result<OAuthClientConfig, ConfigLoadError> {
    let env_creds_file = std::env::var("YTRUST_GOOGLE_CREDENTIALS_FILE")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let env_client_id = std::env::var("YTRUST_GOOGLE_CLIENT_ID")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let env_client_secret = std::env::var("YTRUST_GOOGLE_CLIENT_SECRET")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let readonly = is_readonly_env();
    let app_support_path = default_google_client_path();

    resolve_oauth_config_from(
        env_creds_file.as_deref(),
        env_client_id.as_deref(),
        env_client_secret.as_deref(),
        readonly,
        app_support_path.as_deref(),
        bundled_fallback,
    )
}

fn resolve_oauth_config_from(
    env_creds_file: Option<&str>,
    env_client_id: Option<&str>,
    env_client_secret: Option<&str>,
    readonly: bool,
    app_support_path: Option<&Path>,
    bundled_fallback: Option<&Path>,
) -> Result<OAuthClientConfig, ConfigLoadError> {
    let mut config = if let Some(path_str) = env_creds_file {
        OAuthClientConfig::from_google_credentials_file(Path::new(path_str)).map_err(|err| {
            ConfigLoadError::Invalid {
                source: path_str.to_string(),
                detail: err.to_string(),
            }
        })?
    } else if let Some(client_id) = env_client_id {
        let mut cfg = OAuthClientConfig::new(client_id);
        if let Some(secret) = env_client_secret {
            cfg = cfg.with_client_secret(secret);
        }
        cfg
    } else if let Some(path) = app_support_path.filter(|p| p.exists()) {
        OAuthClientConfig::from_google_credentials_file(path).map_err(|err| {
            ConfigLoadError::Invalid {
                source: path.display().to_string(),
                detail: err.to_string(),
            }
        })?
    } else if let Some(path) = bundled_fallback.filter(|p| p.exists()) {
        OAuthClientConfig::from_google_credentials_file(path).map_err(|err| {
            ConfigLoadError::Invalid {
                source: path.display().to_string(),
                detail: err.to_string(),
            }
        })?
    } else {
        return Err(ConfigLoadError::Missing {
            expected_path: app_support_path.map(Path::to_path_buf),
        });
    };

    if readonly {
        config.scopes = vec![OAuthScope::ReadOnly];
    }
    config
        .validate()
        .map_err(|err| ConfigLoadError::Invalid {
            source: "OAuth configuration".to_string(),
            detail: err.to_string(),
        })?;
    Ok(config)
}

pub fn install_google_client_file(source: &Path) -> Result<(PathBuf, OAuthClientConfig), AuthError> {
    let dest = default_google_client_path().ok_or_else(|| {
        AuthError::InvalidConfig("HOME environment variable is not set".to_string())
    })?;
    install_google_client_file_to(source, &dest, is_readonly_env())
}

fn install_google_client_file_to(
    source: &Path,
    dest: &Path,
    readonly: bool,
) -> Result<(PathBuf, OAuthClientConfig), AuthError> {
    let raw = fs::read_to_string(source).map_err(|err| {
        AuthError::InvalidConfig(format!(
            "failed to read Google credentials file {}: {err}",
            source.display()
        ))
    })?;
    let mut config = OAuthClientConfig::from_google_credentials_json(&raw)?;
    if readonly {
        config.scopes = vec![OAuthScope::ReadOnly];
    }
    config.validate()?;

    let parent = dest.parent().ok_or_else(|| {
        AuthError::InvalidConfig(format!("invalid destination path {}", dest.display()))
    })?;
    fs::create_dir_all(parent).map_err(|err| {
        AuthError::InvalidConfig(format!(
            "failed to create {}: {err}",
            parent.display()
        ))
    })?;

    if source != dest {
        let tmp_name = format!(
            ".{}.{}.tmp",
            GOOGLE_CLIENT_FILENAME,
            std::process::id()
        );
        let tmp_path = parent.join(tmp_name);
        let write_result = (|| -> std::io::Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(raw.as_bytes())?;
            file.sync_all()?;
            let perms = fs::Permissions::from_mode(0o600);
            fs::set_permissions(&tmp_path, perms)?;
            fs::rename(&tmp_path, dest)?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(AuthError::InvalidConfig(format!(
                "failed to save {}: {err}",
                dest.display()
            )));
        }
    }

    Ok((dest.to_path_buf(), config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "yt-rust-oauth-cfg-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolves_application_support_json_and_readonly_override() {
        let dir = temp_dir("app-support");
        let json_path = dir.join(GOOGLE_CLIENT_FILENAME);
        fs::write(
            &json_path,
            r#"{"installed":{"client_id":"abc.apps.googleusercontent.com","client_secret":"sec"}}"#,
        )
        .unwrap();

        let cfg = resolve_oauth_config_from(None, None, None, false, Some(&json_path), None)
            .expect("should load app support config");
        assert_eq!(cfg.client_id, "abc.apps.googleusercontent.com");
        assert!(cfg.can_write());

        let ro_cfg = resolve_oauth_config_from(None, None, None, true, Some(&json_path), None)
            .expect("should apply readonly scope");
        assert!(!ro_cfg.can_write());
        assert_eq!(ro_cfg.scopes, vec![OAuthScope::ReadOnly]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_and_invalid_configs_report_actionable_errors() {
        let dir = temp_dir("missing-invalid");
        let missing = dir.join(GOOGLE_CLIENT_FILENAME);

        let err = resolve_oauth_config_from(None, None, None, false, Some(&missing), None)
            .unwrap_err();
        assert_eq!(
            err,
            ConfigLoadError::Missing {
                expected_path: Some(missing.clone())
            }
        );

        fs::write(&missing, "{not valid json").unwrap();
        let invalid = resolve_oauth_config_from(None, None, None, false, Some(&missing), None)
            .unwrap_err();
        assert!(matches!(invalid, ConfigLoadError::Invalid { .. }));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_validates_and_copies_with_restricted_permissions() {
        let dir = temp_dir("install");
        let src = dir.join("picked-client.json");
        let dest = dir.join("nested").join(GOOGLE_CLIENT_FILENAME);
        fs::write(
            &src,
            r#"{"installed":{"client_id":"picked.apps.googleusercontent.com","client_secret":"top-secret"}}"#,
        )
        .unwrap();

        let (saved_path, cfg) = install_google_client_file_to(&src, &dest, false).unwrap();
        assert_eq!(saved_path, dest);
        assert_eq!(cfg.client_id, "picked.apps.googleusercontent.com");
        assert_eq!(
            fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let bad = dir.join("bad.json");
        fs::write(&bad, r#"{"installed":{"client_id":""}}"#).unwrap();
        assert!(install_google_client_file_to(&bad, &dest, false).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
