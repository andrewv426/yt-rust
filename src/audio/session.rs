use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use sha1::{Digest, Sha1};

use crate::auth::{AuthError, CredentialStore, MemoryCredentialStore};

pub const WEBMUSIC_KEYCHAIN_SERVICE: &str = "com.yt-rust.webmusic";
pub const WEBMUSIC_KEYCHAIN_ACCOUNT: &str = "youtube-music-cookies";

#[derive(Debug, Default)]
struct CachedCookies {
    loaded: bool,
    cookie_header: Option<String>,
}

pub struct WebMusicSession {
    store: Arc<dyn CredentialStore>,
    cache: Mutex<CachedCookies>,
}

impl WebMusicSession {
    #[cfg(target_os = "macos")]
    pub fn new_keychain() -> Self {
        let store = Arc::new(crate::auth::KeychainStore::new(
            WEBMUSIC_KEYCHAIN_SERVICE,
            WEBMUSIC_KEYCHAIN_ACCOUNT,
        ));
        Self::with_store(store)
    }

    #[cfg(not(target_os = "macos"))]
    pub fn new_keychain() -> Self {
        Self::with_store(Arc::new(MemoryCredentialStore::new()))
    }

    pub fn new_memory() -> Self {
        Self::with_store(Arc::new(MemoryCredentialStore::new()))
    }

    pub fn with_store(store: Arc<dyn CredentialStore>) -> Self {
        Self {
            store,
            cache: Mutex::new(CachedCookies::default()),
        }
    }

    pub fn load_cookie_header(&self) -> Result<Option<String>, AuthError> {
        {
            let guard = self.cache.lock().expect("webmusic cache lock poisoned");
            if guard.loaded {
                return Ok(guard.cookie_header.clone());
            }
        }
        let loaded = self
            .store
            .load_refresh_token()?
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let mut guard = self.cache.lock().expect("webmusic cache lock poisoned");
        guard.loaded = true;
        guard.cookie_header = loaded.clone();
        Ok(loaded)
    }

    pub fn has_session(&self) -> bool {
        self.load_cookie_header()
            .ok()
            .flatten()
            .and_then(|c| extract_sapisid(&c))
            .is_some()
    }

    pub fn save_cookie_header(&self, cookie_header: &str) -> Result<(), AuthError> {
        let trimmed = cookie_header.trim();
        if extract_sapisid(trimmed).is_none() {
            return Err(AuthError::InvalidConfig(
                "YouTube session cookies are missing SAPISID".to_owned(),
            ));
        }
        self.store.save_refresh_token(trimmed)?;
        let mut guard = self.cache.lock().expect("webmusic cache lock poisoned");
        guard.loaded = true;
        guard.cookie_header = Some(trimmed.to_owned());
        Ok(())
    }

    pub fn clear(&self) -> Result<(), AuthError> {
        self.store.delete_refresh_token()?;
        let mut guard = self.cache.lock().expect("webmusic cache lock poisoned");
        guard.loaded = true;
        guard.cookie_header = None;
        Ok(())
    }

    pub fn auth_headers(&self, origin: &str) -> Option<(String, String)> {
        let cookies = self.load_cookie_header().ok().flatten()?;
        let sapisid = extract_sapisid(&cookies)?;
        let auth = compute_sapisidhash(&sapisid, origin, unix_timestamp_secs());
        Some((cookies, auth))
    }
}

pub fn extract_sapisid(cookie_header: &str) -> Option<String> {
    let mut fallback_3p = None;
    for part in cookie_header.split(';') {
        let Some((name, value)) = part.trim().split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        if name == "SAPISID" {
            return Some(value.to_owned());
        }
        if name == "__Secure-3PAPISID" {
            fallback_3p = Some(value.to_owned());
        }
    }
    fallback_3p
}

pub fn compute_sapisidhash(sapisid: &str, origin: &str, timestamp_secs: u64) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("{timestamp_secs} {sapisid} {origin}").as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(40);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("SAPISIDHASH {timestamp_secs}_{hex}")
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_sapisid_and_computes_sapisidhash() {
        let header = "HSID=abc; SAPISID=my_secret_sid; __Secure-3PAPISID=fallback_sid";
        assert_eq!(extract_sapisid(header).as_deref(), Some("my_secret_sid"));

        let fallback = "__Secure-3PAPISID=fallback_sid; SID=xyz";
        assert_eq!(extract_sapisid(fallback).as_deref(), Some("fallback_sid"));

        let auth = compute_sapisidhash("test_sid", "https://music.youtube.com", 1_700_000_000);
        assert!(auth.starts_with("SAPISIDHASH 1700000000_"));
        assert_eq!(auth.len(), "SAPISIDHASH 1700000000_".len() + 40);
    }

    #[test]
    fn session_persists_and_clears_cookies() {
        let session = WebMusicSession::new_memory();
        assert!(!session.has_session());
        assert!(session.save_cookie_header("SID=only").is_err());

        session
            .save_cookie_header("SID=1; SAPISID=abc123; HSID=2")
            .unwrap();
        assert!(session.has_session());
        let (cookie, auth) = session.auth_headers("https://music.youtube.com").unwrap();
        assert!(cookie.contains("SAPISID=abc123"));
        assert!(auth.starts_with("SAPISIDHASH "));

        session.clear().unwrap();
        assert!(!session.has_session());
    }
}
