use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::{rngs::OsRng, RngCore};
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Mutex as AsyncMutex};
use tokio::task::spawn_blocking;
use url::Url;

pub const DEFAULT_AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const DEFAULT_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
pub const DEFAULT_REVOKE_ENDPOINT: &str = "https://oauth2.googleapis.com/revoke";
pub const DEFAULT_REDIRECT_HOST: &str = "127.0.0.1";
pub const DEFAULT_CALLBACK_PATH: &str = "/oauth2/callback";

const DEFAULT_CALLBACK_TIMEOUT: Duration = Duration::from_secs(180);
const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const CALLBACK_CONN_READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CALLBACK_REQUEST_BYTES: usize = 16 * 1024;
const MAX_REFRESH_LEEWAY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OAuthScope {
    ReadOnly,
    ForceSsl,
}

impl OAuthScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "https://www.googleapis.com/auth/youtube.readonly",
            Self::ForceSsl => "https://www.googleapis.com/auth/youtube.force-ssl",
        }
    }

    pub fn can_write(self) -> bool {
        matches!(self, Self::ForceSsl)
    }
}

#[derive(Clone)]
pub struct OAuthClientConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub scopes: Vec<OAuthScope>,
    pub auth_endpoint: String,
    pub token_endpoint: String,
    pub revoke_endpoint: String,
    pub redirect_host: String,
    pub callback_path: String,
    pub callback_timeout: Duration,
    pub http_timeout: Duration,
    pub prompt_consent: bool,
}

impl fmt::Debug for OAuthClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthClientConfig")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[redacted]"),
            )
            .field("scopes", &self.scopes)
            .field("auth_endpoint", &self.auth_endpoint)
            .field("token_endpoint", &self.token_endpoint)
            .field("revoke_endpoint", &self.revoke_endpoint)
            .field("redirect_host", &self.redirect_host)
            .field("callback_path", &self.callback_path)
            .field("callback_timeout", &self.callback_timeout)
            .field("http_timeout", &self.http_timeout)
            .field("prompt_consent", &self.prompt_consent)
            .finish()
    }
}

#[derive(Deserialize)]
struct GoogleCredentialsWrapper {
    installed: Option<GoogleCredentialsBody>,
    #[serde(flatten)]
    direct: Option<GoogleCredentialsBody>,
}

#[derive(Deserialize)]
struct GoogleCredentialsBody {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    auth_uri: Option<String>,
    #[serde(default)]
    token_uri: Option<String>,
}

impl OAuthClientConfig {
    pub fn new(client_id: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            client_secret: None,
            scopes: vec![OAuthScope::ForceSsl],
            auth_endpoint: DEFAULT_AUTH_ENDPOINT.to_owned(),
            token_endpoint: DEFAULT_TOKEN_ENDPOINT.to_owned(),
            revoke_endpoint: DEFAULT_REVOKE_ENDPOINT.to_owned(),
            redirect_host: DEFAULT_REDIRECT_HOST.to_owned(),
            callback_path: DEFAULT_CALLBACK_PATH.to_owned(),
            callback_timeout: DEFAULT_CALLBACK_TIMEOUT,
            http_timeout: DEFAULT_HTTP_TIMEOUT,
            prompt_consent: true,
        }
    }

    pub fn from_env() -> Result<Self, AuthError> {
        let mut config = if let Ok(path) = std::env::var("YTRUST_GOOGLE_CREDENTIALS_FILE") {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                Self::from_env_vars()?
            } else {
                Self::from_google_credentials_file(Path::new(trimmed))?
            }
        } else {
            Self::from_env_vars()?
        };

        if let Ok(readonly) = std::env::var("YTRUST_OAUTH_READONLY") {
            let v = readonly.trim();
            if v == "1" || v.eq_ignore_ascii_case("true") {
                config.scopes = vec![OAuthScope::ReadOnly];
            }
        }
        config.validate()?;
        Ok(config)
    }

    fn from_env_vars() -> Result<Self, AuthError> {
        let client_id = std::env::var("YTRUST_GOOGLE_CLIENT_ID")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .ok_or(AuthError::MissingCredentials(
                "YTRUST_GOOGLE_CLIENT_ID or YTRUST_GOOGLE_CREDENTIALS_FILE must be set",
            ))?;
        let client_secret = std::env::var("YTRUST_GOOGLE_CLIENT_SECRET")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let mut cfg = Self::new(client_id);
        cfg.client_secret = client_secret;
        Ok(cfg)
    }

    pub fn from_google_credentials_file(path: &Path) -> Result<Self, AuthError> {
        let raw = std::fs::read_to_string(path).map_err(|err| {
            AuthError::InvalidConfig(format!(
                "failed to read Google credentials file {}: {err}",
                path.display()
            ))
        })?;
        Self::from_google_credentials_json(&raw)
    }

    pub fn from_google_credentials_json(raw: &str) -> Result<Self, AuthError> {
        let parsed: GoogleCredentialsWrapper = serde_json::from_str(raw).map_err(|err| {
            AuthError::InvalidConfig(format!("invalid Google desktop credentials JSON: {err}"))
        })?;
        let body = parsed
            .installed
            .or(parsed.direct)
            .ok_or(AuthError::MissingCredentials(
                "Google credentials JSON missing installed client fields",
            ))?;
        let mut cfg = Self::new(body.client_id.trim().to_owned());
        cfg.client_secret = body
            .client_secret
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if let Some(auth_uri) = body
            .auth_uri
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            cfg.auth_endpoint = auth_uri;
        }
        if let Some(token_uri) = body
            .token_uri
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            cfg.token_endpoint = token_uri;
        }
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn with_client_secret(mut self, secret: impl Into<String>) -> Self {
        let secret = secret.into();
        self.client_secret = if secret.trim().is_empty() {
            None
        } else {
            Some(secret)
        };
        self
    }

    pub fn with_scopes(mut self, scopes: Vec<OAuthScope>) -> Self {
        self.scopes = scopes;
        self
    }

    pub fn with_endpoints(
        mut self,
        auth_endpoint: impl Into<String>,
        token_endpoint: impl Into<String>,
        revoke_endpoint: impl Into<String>,
    ) -> Self {
        self.auth_endpoint = auth_endpoint.into();
        self.token_endpoint = token_endpoint.into();
        self.revoke_endpoint = revoke_endpoint.into();
        self
    }

    pub fn with_callback_timeout(mut self, timeout: Duration) -> Self {
        self.callback_timeout = timeout;
        self
    }

    pub fn with_http_timeout(mut self, timeout: Duration) -> Self {
        self.http_timeout = timeout;
        self
    }

    pub fn can_write(&self) -> bool {
        self.scopes.iter().any(|scope| scope.can_write())
    }

    pub fn validate(&self) -> Result<(), AuthError> {
        if self.client_id.trim().is_empty() {
            return Err(AuthError::MissingCredentials("OAuth client_id is empty"));
        }
        if self.scopes.is_empty() {
            return Err(AuthError::InvalidConfig(
                "at least one OAuth scope is required".to_owned(),
            ));
        }
        if !self.callback_path.starts_with('/') {
            return Err(AuthError::InvalidConfig(
                "callback_path must start with '/'".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct AccessToken {
    token: String,
    expires_at: Instant,
    refresh_at: Instant,
    generation: u64,
}

impl AccessToken {
    pub fn new(token: impl Into<String>, expires_in: Duration, generation: u64) -> Self {
        let now = Instant::now();
        let expires_at = now + expires_in;
        let leeway = if expires_in.is_zero() {
            Duration::ZERO
        } else {
            MAX_REFRESH_LEEWAY.min(expires_in / 2)
        };
        let refresh_at = now + expires_in.saturating_sub(leeway);
        Self {
            token: token.into(),
            expires_at,
            refresh_at,
            generation,
        }
    }

    pub fn as_str(&self) -> &str {
        &self.token
    }

    pub fn expires_at(&self) -> Instant {
        self.expires_at
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn needs_refresh(&self) -> bool {
        Instant::now() >= self.refresh_at
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccessToken")
            .field("token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field("generation", &self.generation)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisconnectResult {
    pub revoked_remotely: bool,
    pub revoke_error: Option<String>,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AuthError {
    #[error("Google OAuth client credentials are not configured: {0}")]
    MissingCredentials(&'static str),
    #[error("invalid OAuth configuration: {0}")]
    InvalidConfig(String),
    #[error("no Google account is connected")]
    SignedOut,
    #[error("Google account authorization was revoked or expired; reconnect required")]
    ReauthRequired,
    #[error("Google account was disconnected")]
    Disconnected,
    #[error("sign-in was cancelled")]
    Cancelled,
    #[error("sign-in timed out waiting for browser callback")]
    TimedOut,
    #[error("Google sign-in was denied: {0}")]
    AccessDenied(String),
    #[error("OAuth callback state verification failed")]
    StateMismatch,
    #[error("invalid OAuth callback: {0}")]
    InvalidCallback(String),
    #[error("OAuth token response did not include a refresh token")]
    MissingRefreshToken,
    #[error("failed to bind loopback OAuth callback listener: {0}")]
    LoopbackBind(String),
    #[error("failed to open system browser for sign-in: {0}")]
    BrowserLaunch(String),
    #[error("could not access the saved sign-in: {0}")]
    Storage(String),
    #[error("OAuth server returned error '{error}'{}", .description.as_deref().map(|d| format!(": {d}")).unwrap_or_default())]
    OAuthError {
        error: String,
        description: Option<String>,
    },
    #[error("OAuth network error: {0}")]
    Network(String),
    #[error("invalid OAuth token response: {0}")]
    InvalidResponse(String),
}

pub trait CredentialStore: Send + Sync {
    fn load_refresh_token(&self) -> Result<Option<String>, AuthError>;
    fn save_refresh_token(&self, token: &str) -> Result<(), AuthError>;
    fn delete_refresh_token(&self) -> Result<(), AuthError>;
}

/// Keeps the refresh token in a file only this user can read.
#[derive(Debug, Clone)]
pub struct FileCredentialStore {
    path: PathBuf,
}

impl FileCredentialStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn error(&self, err: io::Error) -> AuthError {
        AuthError::Storage(format!("{}: {err}", self.path.display()))
    }
}

impl CredentialStore for FileCredentialStore {
    fn load_refresh_token(&self) -> Result<Option<String>, AuthError> {
        match fs::read_to_string(&self.path) {
            Ok(token) => Ok(Some(token).filter(|token| !token.is_empty())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(self.error(err)),
        }
    }

    fn save_refresh_token(&self, token: &str) -> Result<(), AuthError> {
        write_private_file(&self.path, token.as_bytes()).map_err(|err| self.error(err))
    }

    fn delete_refresh_token(&self) -> Result<(), AuthError> {
        match fs::remove_file(&self.path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(self.error(err)),
            _ => Ok(()),
        }
    }
}

/// Replaces `path` in one step with a file only this user can read.
pub fn write_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let result = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(contents)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[derive(Default)]
pub struct MemoryCredentialStore {
    token: StdMutex<Option<String>>,
}

impl MemoryCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_token(token: impl Into<String>) -> Self {
        Self {
            token: StdMutex::new(Some(token.into())),
        }
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn load_refresh_token(&self) -> Result<Option<String>, AuthError> {
        Ok(self
            .token
            .lock()
            .expect("memory store lock poisoned")
            .clone())
    }

    fn save_refresh_token(&self, token: &str) -> Result<(), AuthError> {
        *self.token.lock().expect("memory store lock poisoned") = Some(token.to_owned());
        Ok(())
    }

    fn delete_refresh_token(&self) -> Result<(), AuthError> {
        *self.token.lock().expect("memory store lock poisoned") = None;
        Ok(())
    }
}

pub trait BrowserOpener: Send + Sync {
    fn open(&self, url: &Url) -> Result<(), AuthError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemBrowserOpener;

impl BrowserOpener for SystemBrowserOpener {
    fn open(&self, url: &Url) -> Result<(), AuthError> {
        #[cfg(target_os = "macos")]
        let status = std::process::Command::new("/usr/bin/open")
            .arg(url.as_str())
            .status()
            .map_err(|err| AuthError::BrowserLaunch(err.to_string()))?;

        #[cfg(not(target_os = "macos"))]
        let status = std::process::Command::new("xdg-open")
            .arg(url.as_str())
            .status()
            .map_err(|err| AuthError::BrowserLaunch(err.to_string()))?;

        if status.success() {
            Ok(())
        } else {
            Err(AuthError::BrowserLaunch(format!(
                "browser launcher exited with status {status}"
            )))
        }
    }
}

#[derive(Debug, Default)]
struct AuthState {
    access_token: Option<AccessToken>,
    refresh_token: Option<String>,
    tried_stored_load: bool,
    epoch: u64,
}

#[derive(Clone)]
pub struct SignInCancelHandle {
    cancel_tx: watch::Sender<bool>,
}

impl SignInCancelHandle {
    pub fn cancel(&self) {
        let _ = self.cancel_tx.send(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.cancel_tx.borrow()
    }
}

struct SessionInner {
    config: OAuthClientConfig,
    store: Arc<dyn CredentialStore>,
    browser: Arc<dyn BrowserOpener>,
    http: Client,
    state: StdMutex<AuthState>,
    refresh_lock: AsyncMutex<()>,
    store_lock: AsyncMutex<()>,
    epoch_tx: watch::Sender<u64>,
    active_signin_cancel: StdMutex<Option<(u64, SignInCancelHandle)>>,
    next_signin_id: StdMutex<u64>,
}

impl SessionInner {
    fn bump_epoch_locked(&self, state: &mut AuthState) -> u64 {
        state.epoch = state.epoch.wrapping_add(1);
        self.epoch_tx.send_replace(state.epoch);
        state.epoch
    }

    fn clear_active_signin_if(&self, signin_id: u64) {
        let mut guard = self
            .active_signin_cancel
            .lock()
            .expect("active_signin_cancel lock poisoned");
        if matches!(&*guard, Some((id, _)) if *id == signin_id) {
            *guard = None;
        }
    }

    fn cancel_active_signin(&self) {
        let active = self
            .active_signin_cancel
            .lock()
            .expect("active_signin_cancel lock poisoned")
            .take();
        if let Some((_, handle)) = active {
            handle.cancel();
        }
    }
}

pub struct PendingSignIn {
    signin_id: u64,
    session: Arc<SessionInner>,
    listener: Option<TcpListener>,
    authorize_url: Url,
    redirect_uri: String,
    code_verifier: String,
    expected_state: String,
    cancel_tx: watch::Sender<bool>,
    cancel_rx: watch::Receiver<bool>,
}

impl Drop for PendingSignIn {
    fn drop(&mut self) {
        self.listener.take();
        self.session.clear_active_signin_if(self.signin_id);
    }
}

impl PendingSignIn {
    pub fn authorize_url(&self) -> &Url {
        &self.authorize_url
    }

    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    pub fn cancellation_handle(&self) -> SignInCancelHandle {
        SignInCancelHandle {
            cancel_tx: self.cancel_tx.clone(),
        }
    }

    pub fn cancel(&self) {
        let _ = self.cancel_tx.send(true);
    }

    pub async fn complete(mut self) -> Result<AccessToken, AuthError> {
        if *self.cancel_rx.borrow() {
            return Err(AuthError::Cancelled);
        }

        let listener = self
            .listener
            .take()
            .ok_or_else(|| AuthError::InvalidCallback("listener already consumed".to_owned()))?;
        let callback_timeout = self.session.config.callback_timeout;
        let callback_path = self.session.config.callback_path.clone();
        let expected_state = self.expected_state.clone();
        let deadline = tokio::time::sleep(callback_timeout);
        tokio::pin!(deadline);

        let code = loop {
            tokio::select! {
                biased;
                _ = wait_cancelled(&mut self.cancel_rx) => {
                    return Err(AuthError::Cancelled);
                }
                _ = &mut deadline => {
                    return Err(AuthError::TimedOut);
                }
                accepted = listener.accept() => {
                    let (mut stream, _) = accepted.map_err(|err| {
                        AuthError::InvalidCallback(format!("accept failed: {err}"))
                    })?;
                    match handle_callback_connection(&mut stream, &callback_path, &expected_state).await {
                        CallbackStep::Ignore => continue,
                        CallbackStep::Finished(res) => {
                            let _ = stream.shutdown().await;
                            break res?;
                        }
                    }
                }
            }
        };

        // Drop the ephemeral loopback listener as soon as the callback arrives.
        drop(listener);

        if *self.cancel_rx.borrow() {
            return Err(AuthError::Cancelled);
        }

        let exchanged = tokio::select! {
            biased;
            _ = wait_cancelled(&mut self.cancel_rx) => {
                return Err(AuthError::Cancelled);
            }
            res = exchange_authorization_code(
                &self.session.http,
                &self.session.config,
                &code,
                &self.code_verifier,
                &self.redirect_uri,
            ) => res?,
        };

        let refresh_token = exchanged
            .refresh_token
            .filter(|rt| !rt.is_empty())
            .ok_or(AuthError::MissingRefreshToken)?;

        let _store_guard = self.session.store_lock.lock().await;
        if *self.cancel_rx.borrow() {
            return Err(AuthError::Cancelled);
        }

        let store = Arc::clone(&self.session.store);
        let rt_to_save = refresh_token.clone();
        spawn_blocking(move || store.save_refresh_token(&rt_to_save))
            .await
            .map_err(|err| AuthError::Storage(format!("credential task panicked: {err}")))??;

        let mut state = self.session.state.lock().expect("auth state lock poisoned");
        if *self.cancel_rx.borrow() {
            drop(state);
            let store = Arc::clone(&self.session.store);
            let _ = spawn_blocking(move || store.delete_refresh_token()).await;
            return Err(AuthError::Cancelled);
        }

        let new_epoch = self.session.bump_epoch_locked(&mut state);
        let access_token = AccessToken::new(
            exchanged.access_token,
            Duration::from_secs(exchanged.expires_in),
            new_epoch,
        );
        state.refresh_token = Some(refresh_token);
        state.access_token = Some(access_token.clone());
        state.tried_stored_load = true;
        drop(state);

        self.session.clear_active_signin_if(self.signin_id);
        Ok(access_token)
    }
}

#[derive(Clone)]
pub struct Session {
    inner: Arc<SessionInner>,
}

impl Session {
    pub fn with_store(config: OAuthClientConfig, store: Arc<dyn CredentialStore>) -> Self {
        let http = Client::builder()
            .timeout(config.http_timeout)
            .build()
            .unwrap_or_else(|_| Client::new());
        Self::with_parts(config, store, Arc::new(SystemBrowserOpener), http)
    }

    pub fn with_parts(
        config: OAuthClientConfig,
        store: Arc<dyn CredentialStore>,
        browser: Arc<dyn BrowserOpener>,
        http: Client,
    ) -> Self {
        let (epoch_tx, _) = watch::channel(0u64);
        Self {
            inner: Arc::new(SessionInner {
                config,
                store,
                browser,
                http,
                state: StdMutex::new(AuthState::default()),
                refresh_lock: AsyncMutex::new(()),
                store_lock: AsyncMutex::new(()),
                epoch_tx,
                active_signin_cancel: StdMutex::new(None),
                next_signin_id: StdMutex::new(0),
            }),
        }
    }

    pub fn config(&self) -> &OAuthClientConfig {
        &self.inner.config
    }

    pub fn can_write(&self) -> bool {
        self.inner.config.can_write()
    }

    pub fn generation(&self) -> u64 {
        self.inner
            .state
            .lock()
            .expect("auth state lock poisoned")
            .epoch
    }

    pub fn is_generation_current(&self, generation: u64) -> bool {
        self.generation() == generation
    }

    pub async fn wait_for_generation_change(&self, expected_generation: u64) {
        let mut rx = self.inner.epoch_tx.subscribe();
        if *rx.borrow_and_update() != expected_generation {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() != expected_generation {
                return;
            }
        }
    }

    pub async fn has_stored_credential(&self) -> Result<bool, AuthError> {
        {
            let state = self.inner.state.lock().expect("auth state lock poisoned");
            if state.refresh_token.is_some() {
                return Ok(true);
            }
            if state.tried_stored_load {
                return Ok(false);
            }
        }

        let _refresh_guard = self.inner.refresh_lock.lock().await;
        let epoch_before = {
            let state = self.inner.state.lock().expect("auth state lock poisoned");
            if state.refresh_token.is_some() {
                return Ok(true);
            }
            if state.tried_stored_load {
                return Ok(false);
            }
            state.epoch
        };

        let store = Arc::clone(&self.inner.store);
        let loaded = spawn_blocking(move || store.load_refresh_token())
            .await
            .map_err(|err| AuthError::Storage(format!("credential task panicked: {err}")))??;

        let mut state = self.inner.state.lock().expect("auth state lock poisoned");
        if state.epoch != epoch_before {
            return Ok(state.refresh_token.is_some());
        }
        state.tried_stored_load = true;
        let has_token = loaded.as_ref().is_some_and(|t| !t.is_empty());
        if has_token {
            state.refresh_token = loaded;
        }
        Ok(has_token)
    }

    pub async fn start_sign_in(&self) -> Result<PendingSignIn, AuthError> {
        self.inner.config.validate()?;
        self.inner.cancel_active_signin();

        let bind_addr = format!("{}:0", self.inner.config.redirect_host);
        let listener = TcpListener::bind(&bind_addr)
            .await
            .map_err(|err| AuthError::LoopbackBind(format!("{bind_addr}: {err}")))?;
        let port = listener
            .local_addr()
            .map_err(|err| AuthError::LoopbackBind(err.to_string()))?
            .port();

        let redirect_uri = format!(
            "http://{}:{}{}",
            self.inner.config.redirect_host, port, self.inner.config.callback_path
        );
        let code_verifier = random_base64url(48);
        let code_challenge = pkce_s256_challenge(&code_verifier);
        let state = random_base64url(32);

        let scope_param = self
            .inner
            .config
            .scopes
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(" ");

        let mut params = vec![
            ("client_id", self.inner.config.client_id.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("response_type", "code"),
            ("scope", scope_param.as_str()),
            ("code_challenge", code_challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", state.as_str()),
            ("access_type", "offline"),
        ];
        if self.inner.config.prompt_consent {
            params.push(("prompt", "consent"));
        }

        let authorize_url = Url::parse_with_params(&self.inner.config.auth_endpoint, &params)
            .map_err(|err| AuthError::InvalidConfig(format!("invalid auth_endpoint: {err}")))?;

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let signin_id = {
            let mut next_id = self
                .inner
                .next_signin_id
                .lock()
                .expect("next_signin_id lock poisoned");
            *next_id = next_id.wrapping_add(1);
            *next_id
        };
        {
            let mut active = self
                .inner
                .active_signin_cancel
                .lock()
                .expect("active_signin_cancel lock poisoned");
            *active = Some((
                signin_id,
                SignInCancelHandle {
                    cancel_tx: cancel_tx.clone(),
                },
            ));
        }

        let browser = Arc::clone(&self.inner.browser);
        let url_to_open = authorize_url.clone();
        let open_result = spawn_blocking(move || browser.open(&url_to_open))
            .await
            .map_err(|err| AuthError::BrowserLaunch(format!("browser task panicked: {err}")))?;
        if let Err(err) = open_result {
            self.inner.clear_active_signin_if(signin_id);
            return Err(err);
        }

        Ok(PendingSignIn {
            signin_id,
            session: Arc::clone(&self.inner),
            listener: Some(listener),
            authorize_url,
            redirect_uri,
            code_verifier,
            expected_state: state,
            cancel_tx,
            cancel_rx,
        })
    }

    pub async fn sign_in_with_browser(&self) -> Result<AccessToken, AuthError> {
        self.start_sign_in().await?.complete().await
    }

    pub async fn access_token(&self) -> Result<AccessToken, AuthError> {
        self.access_token_inner(None).await
    }

    pub async fn refresh_after_unauthorized(
        &self,
        failed_token: &AccessToken,
    ) -> Result<AccessToken, AuthError> {
        self.access_token_inner(Some(failed_token)).await
    }

    async fn access_token_inner(
        &self,
        invalidate_if_matches: Option<&AccessToken>,
    ) -> Result<AccessToken, AuthError> {
        if invalidate_if_matches.is_none() {
            let state = self.inner.state.lock().expect("auth state lock poisoned");
            if let Some(tok) = state.access_token.as_ref() {
                if !tok.needs_refresh() {
                    return Ok(tok.clone());
                }
            } else if state.tried_stored_load && state.refresh_token.is_none() {
                return Err(AuthError::SignedOut);
            }
        }

        let _refresh_guard = self.inner.refresh_lock.lock().await;

        let load_epoch: Option<u64> = {
            let mut state = self.inner.state.lock().expect("auth state lock poisoned");
            if let Some(failed) = invalidate_if_matches {
                if state.epoch != failed.generation() {
                    return Err(AuthError::Disconnected);
                }
                if state
                    .access_token
                    .as_ref()
                    .is_some_and(|cur| cur.as_str() == failed.as_str())
                {
                    state.access_token = None;
                }
            }

            if let Some(tok) = state.access_token.as_ref() {
                if !tok.needs_refresh() {
                    return Ok(tok.clone());
                }
            }

            if state.refresh_token.is_none() && !state.tried_stored_load {
                Some(state.epoch)
            } else {
                None
            }
        };

        let (refresh_token, epoch_before) = if let Some(epoch_at_load) = load_epoch {
            let store = Arc::clone(&self.inner.store);
            let loaded = spawn_blocking(move || store.load_refresh_token())
                .await
                .map_err(|err| {
                    AuthError::Storage(format!("credential task panicked: {err}"))
                })??;

            let mut state = self.inner.state.lock().expect("auth state lock poisoned");
            if state.epoch != epoch_at_load {
                return Err(AuthError::Disconnected);
            }
            state.tried_stored_load = true;
            state.refresh_token = loaded.filter(|rt| !rt.is_empty());
            let rt = state.refresh_token.clone().ok_or(AuthError::SignedOut)?;
            (rt, state.epoch)
        } else {
            let state = self.inner.state.lock().expect("auth state lock poisoned");
            let rt = state.refresh_token.clone().ok_or(AuthError::SignedOut)?;
            (rt, state.epoch)
        };

        self.inner.config.validate()?;

        let mut form = vec![
            ("client_id", self.inner.config.client_id.as_str()),
            ("refresh_token", refresh_token.as_str()),
            ("grant_type", "refresh_token"),
        ];
        if let Some(secret) = self.inner.config.client_secret.as_deref() {
            form.push(("client_secret", secret));
        }

        let response = self
            .inner
            .http
            .post(&self.inner.config.token_endpoint)
            .form(&form)
            .send()
            .await
            .map_err(|err| AuthError::Network(err.to_string()))?;

        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|err| AuthError::Network(err.to_string()))?;

        if !status.is_success() {
            let parsed_err = parse_oauth_error_body(&body);
            if let Some(oauth_err) = &parsed_err {
                if oauth_err.error == "invalid_grant" {
                    let _store_guard = self.inner.store_lock.lock().await;
                    let should_delete = {
                        let mut state = self.inner.state.lock().expect("auth state lock poisoned");
                        if state.epoch == epoch_before {
                            state.access_token = None;
                            state.refresh_token = None;
                            state.tried_stored_load = true;
                            self.inner.bump_epoch_locked(&mut state);
                            true
                        } else {
                            false
                        }
                    };
                    if should_delete {
                        let store = Arc::clone(&self.inner.store);
                        let _ = spawn_blocking(move || store.delete_refresh_token()).await;
                    }
                    return Err(AuthError::ReauthRequired);
                }
                return Err(AuthError::OAuthError {
                    error: oauth_err.error.clone(),
                    description: oauth_err.description.clone(),
                });
            }
            return Err(AuthError::InvalidResponse(format!(
                "token endpoint returned HTTP {status}"
            )));
        }

        let token_payload: TokenEndpointResponse = serde_json::from_str(&body)
            .map_err(|err| AuthError::InvalidResponse(format!("invalid token JSON: {err}")))?;

        if token_payload.access_token.is_empty() {
            return Err(AuthError::InvalidResponse(
                "token endpoint returned empty access_token".to_owned(),
            ));
        }

        let rotated_refresh_token = token_payload.refresh_token.filter(|rt| !rt.is_empty());
        if let Some(new_rt) = rotated_refresh_token.as_ref() {
            let _store_guard = self.inner.store_lock.lock().await;
            let still_same_epoch = {
                let state = self.inner.state.lock().expect("auth state lock poisoned");
                state.epoch == epoch_before
            };
            if !still_same_epoch {
                return Err(AuthError::Disconnected);
            }
            let store = Arc::clone(&self.inner.store);
            let rt_clone = new_rt.clone();
            spawn_blocking(move || store.save_refresh_token(&rt_clone))
                .await
                .map_err(|err| AuthError::Storage(format!("credential task panicked: {err}")))??;
        }

        let mut state = self.inner.state.lock().expect("auth state lock poisoned");
        if state.epoch != epoch_before {
            return Err(AuthError::Disconnected);
        }
        if let Some(new_rt) = rotated_refresh_token {
            state.refresh_token = Some(new_rt);
        }
        let access_token = AccessToken::new(
            token_payload.access_token,
            Duration::from_secs(token_payload.expires_in),
            state.epoch,
        );
        state.access_token = Some(access_token.clone());
        Ok(access_token)
    }

    pub async fn disconnect(&self) -> Result<DisconnectResult, AuthError> {
        self.inner.cancel_active_signin();

        let (mem_refresh, mem_access) = {
            let mut state = self.inner.state.lock().expect("auth state lock poisoned");
            self.inner.bump_epoch_locked(&mut state);
            let rt = state.refresh_token.take();
            let at = state.access_token.take().map(|t| t.as_str().to_owned());
            state.tried_stored_load = true;
            (rt, at)
        };

        let stored_refresh = {
            let _store_guard = self.inner.store_lock.lock().await;
            let loaded = if mem_refresh.is_none() {
                let store = Arc::clone(&self.inner.store);
                spawn_blocking(move || store.load_refresh_token())
                    .await
                    .map_err(|err| AuthError::Storage(format!("credential task panicked: {err}")))?
                    .ok()
                    .flatten()
            } else {
                None
            };

            let store = Arc::clone(&self.inner.store);
            spawn_blocking(move || store.delete_refresh_token())
                .await
                .map_err(|err| AuthError::Storage(format!("credential task panicked: {err}")))??;
            loaded
        };

        let token_to_revoke = mem_refresh.or(stored_refresh).or(mem_access);
        let Some(token) = token_to_revoke else {
            return Ok(DisconnectResult {
                revoked_remotely: true,
                revoke_error: None,
            });
        };

        match self
            .inner
            .http
            .post(&self.inner.config.revoke_endpoint)
            .form(&[("token", token.as_str())])
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => Ok(DisconnectResult {
                revoked_remotely: true,
                revoke_error: None,
            }),
            Ok(resp) => Ok(DisconnectResult {
                revoked_remotely: false,
                revoke_error: Some(format!("revocation endpoint returned HTTP {}", resp.status())),
            }),
            Err(err) => Ok(DisconnectResult {
                revoked_remotely: false,
                revoke_error: Some(err.to_string()),
            }),
        }
    }
}

#[derive(Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    #[serde(default = "default_expires_in")]
    expires_in: u64,
    #[serde(default)]
    refresh_token: Option<String>,
}

fn default_expires_in() -> u64 {
    3600
}

struct ParsedOAuthError {
    error: String,
    description: Option<String>,
}

#[derive(Deserialize)]
struct OAuthErrorJson {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

fn parse_oauth_error_body(body: &str) -> Option<ParsedOAuthError> {
    let parsed: OAuthErrorJson = serde_json::from_str(body).ok()?;
    if parsed.error.is_empty() {
        return None;
    }
    Some(ParsedOAuthError {
        error: parsed.error,
        description: parsed.error_description,
    })
}

async fn exchange_authorization_code(
    http: &Client,
    config: &OAuthClientConfig,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> Result<TokenEndpointResponse, AuthError> {
    let mut form = vec![
        ("client_id", config.client_id.as_str()),
        ("code", code),
        ("code_verifier", code_verifier),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect_uri),
    ];
    if let Some(secret) = config.client_secret.as_deref() {
        form.push(("client_secret", secret));
    }

    let response = http
        .post(&config.token_endpoint)
        .form(&form)
        .send()
        .await
        .map_err(|err| AuthError::Network(err.to_string()))?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|err| AuthError::Network(err.to_string()))?;

    if !status.is_success() {
        if let Some(oauth_err) = parse_oauth_error_body(&body) {
            return Err(AuthError::OAuthError {
                error: oauth_err.error,
                description: oauth_err.description,
            });
        }
        return Err(AuthError::InvalidResponse(format!(
            "token exchange failed with HTTP {status}"
        )));
    }

    let parsed: TokenEndpointResponse = serde_json::from_str(&body)
        .map_err(|err| AuthError::InvalidResponse(format!("invalid token JSON: {err}")))?;
    if parsed.access_token.is_empty() {
        return Err(AuthError::InvalidResponse(
            "token exchange returned empty access_token".to_owned(),
        ));
    }
    Ok(parsed)
}

enum CallbackStep {
    Ignore,
    Finished(Result<String, AuthError>),
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow_and_update() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

async fn handle_callback_connection(
    stream: &mut TcpStream,
    expected_path: &str,
    expected_state: &str,
) -> CallbackStep {
    let raw = match tokio::time::timeout(CALLBACK_CONN_READ_TIMEOUT, read_http_head(stream)).await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) | Err(_) => return CallbackStep::Ignore,
    };

    let request_text = String::from_utf8_lossy(&raw);
    let Some(first_line) = request_text.lines().next() else {
        let _ = write_html_response(
            stream,
            "400 Bad Request",
            "Sign-in failed",
            "Malformed OAuth callback request. You may close this window.",
        )
        .await;
        return CallbackStep::Finished(Err(AuthError::InvalidCallback(
            "empty HTTP request line".to_owned(),
        )));
    };

    let mut parts = first_line.split_whitespace();
    let Some(method) = parts.next() else {
        return CallbackStep::Ignore;
    };
    let Some(target) = parts.next() else {
        return CallbackStep::Ignore;
    };
    if method != "GET" {
        let _ = write_html_response(
            stream,
            "405 Method Not Allowed",
            "Method not allowed",
            "Expected GET callback. You may close this window.",
        )
        .await;
        return CallbackStep::Ignore;
    }

    let Ok(parsed_url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        let _ = write_html_response(
            stream,
            "400 Bad Request",
            "Sign-in failed",
            "Invalid OAuth callback URL. You may close this window.",
        )
        .await;
        return CallbackStep::Finished(Err(AuthError::InvalidCallback(
            "invalid callback request target".to_owned(),
        )));
    };

    if parsed_url.path() != expected_path {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return CallbackStep::Ignore;
    }

    let mut code: Option<String> = None;
    let mut state: Option<String> = None;
    let mut error: Option<String> = None;
    let mut error_description: Option<String> = None;

    for (k, v) in parsed_url.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" => error = Some(v.into_owned()),
            "error_description" => error_description = Some(v.into_owned()),
            _ => {}
        }
    }

    let state_ok = state
        .as_deref()
        .is_some_and(|received| constant_time_eq(received.as_bytes(), expected_state.as_bytes()));
    if !state_ok {
        let _ = write_html_response(
            stream,
            "400 Bad Request",
            "Sign-in verification failed",
            "State check failed. Please restart sign-in from yt-rust.",
        )
        .await;
        return CallbackStep::Finished(Err(AuthError::StateMismatch));
    }

    if let Some(err_code) = error {
        let _ = write_html_response(
            stream,
            "200 OK",
            "Sign-in cancelled",
            "Google sign-in was not completed. You may close this window and return to yt-rust.",
        )
        .await;
        let auth_err = if err_code == "access_denied" {
            AuthError::AccessDenied(error_description.unwrap_or(err_code))
        } else {
            AuthError::OAuthError {
                error: err_code,
                description: error_description,
            }
        };
        return CallbackStep::Finished(Err(auth_err));
    }

    match code.filter(|c| !c.is_empty()) {
        Some(auth_code) => {
            let _ = write_html_response(
                stream,
                "200 OK",
                "Sign-in complete",
                "You may close this window and return to yt-rust.",
            )
            .await;
            CallbackStep::Finished(Ok(auth_code))
        }
        None => {
            let _ = write_html_response(
                stream,
                "400 Bad Request",
                "Sign-in failed",
                "Authorization code missing from callback. You may close this window.",
            )
            .await;
            CallbackStep::Finished(Err(AuthError::InvalidCallback(
                "callback missing authorization code".to_owned(),
            )))
        }
    }
}

async fn read_http_head(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        let remaining = MAX_CALLBACK_REQUEST_BYTES.saturating_sub(buf.len());
        let to_take = n.min(remaining);
        buf.extend_from_slice(&chunk[..to_take]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_CALLBACK_REQUEST_BYTES {
            break;
        }
    }
    Ok(buf)
}

async fn write_html_response(
    stream: &mut TcpStream,
    status: &str,
    heading: &str,
    message: &str,
) -> std::io::Result<()> {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{heading}</title></head>\
         <body style=\"font-family:-apple-system,sans-serif;margin:3rem;color:#111\">\
         <h1>{heading}</h1><p>{message}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}

fn random_base64url(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(&bytes)
}

pub fn pkce_s256_challenge(code_verifier: &str) -> String {
    let digest = Sha256::digest(code_verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::sync::Notify;

    #[derive(Default)]
    struct MockBrowser {
        opened: StdMutex<Vec<Url>>,
    }

    impl BrowserOpener for MockBrowser {
        fn open(&self, url: &Url) -> Result<(), AuthError> {
            self.opened.lock().unwrap().push(url.clone());
            Ok(())
        }
    }

    struct FailingBrowser;

    impl BrowserOpener for FailingBrowser {
        fn open(&self, _url: &Url) -> Result<(), AuthError> {
            Err(AuthError::BrowserLaunch("simulated launch failure".into()))
        }
    }

    async fn spawn_mock_oauth_server<F, Fut>(handler: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(String, HashMap<String, String>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = (u16, String)> + Send,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handler = Arc::new(handler);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut stream);
                    let mut req_line = String::new();
                    if reader.read_line(&mut req_line).await.is_err() {
                        return;
                    }
                    let path = req_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_owned();
                    let mut content_length = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            break;
                        }
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = trimmed.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_length = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    let mut body = vec![0u8; content_length];
                    if content_length > 0 {
                        let _ = reader.read_exact(&mut body).await;
                    }
                    let form_params: HashMap<String, String> =
                        url::form_urlencoded::parse(&body)
                            .map(|(k, v)| (k.into_owned(), v.into_owned()))
                            .collect();
                    let (status, resp_body) = handler(path, form_params).await;
                    let status_text = match status {
                        200 => "200 OK",
                        400 => "400 Bad Request",
                        401 => "401 Unauthorized",
                        _ => "500 Internal Server Error",
                    };
                    let resp = format!(
                        "HTTP/1.1 {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    #[test]
    fn parses_external_google_desktop_credentials_json_and_redacts_secret() {
        let json = r#"{
            "installed": {
                "client_id": "test-desktop-client.apps.googleusercontent.com",
                "client_secret": "super-secret-value",
                "auth_uri": "https://accounts.google.com/o/oauth2/auth",
                "token_uri": "https://oauth2.googleapis.com/token"
            }
        }"#;
        let cfg = OAuthClientConfig::from_google_credentials_json(json).unwrap();
        assert_eq!(cfg.client_id, "test-desktop-client.apps.googleusercontent.com");
        assert_eq!(cfg.client_secret.as_deref(), Some("super-secret-value"));
        assert!(cfg.can_write());
        let debug_str = format!("{cfg:?}");
        assert!(!debug_str.contains("super-secret-value"));
        assert!(debug_str.contains("[redacted]"));
    }

    #[test]
    fn empty_credentials_rejected() {
        let err = OAuthClientConfig::new("   ").validate().unwrap_err();
        assert!(matches!(err, AuthError::MissingCredentials(_)));
    }

    #[test]
    fn access_token_debug_redacts_secret() {
        let token = AccessToken::new("ya29.secret-token-value", Duration::from_secs(3600), 1);
        let debug_str = format!("{token:?}");
        assert!(!debug_str.contains("ya29.secret-token-value"));
        assert!(debug_str.contains("[redacted]"));
    }

    #[test]
    fn saved_sign_in_survives_relaunch_and_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("yt-rust-sign-in-{}", random_base64url(8)));
        let path = dir.join("nested").join("google-sign-in");
        let store = FileCredentialStore::new(&path);
        assert_eq!(store.load_refresh_token().unwrap(), None);
        store.delete_refresh_token().unwrap();

        store.save_refresh_token("first").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        store.save_refresh_token("rotated").unwrap();

        let relaunched = FileCredentialStore::new(&path);
        assert_eq!(relaunched.load_refresh_token().unwrap().as_deref(), Some("rotated"));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

        relaunched.delete_refresh_token().unwrap();
        assert_eq!(store.load_refresh_token().unwrap(), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn browser_oauth_pkce_s256_state_and_store_persistence() {
        let seen_exchange = Arc::new(StdMutex::new(HashMap::<String, String>::new()));
        let seen_exchange_srv = Arc::clone(&seen_exchange);
        let token_fixture = include_str!("../fixtures/library/oauth_token_response.json").to_owned();

        let (base_url, srv) = spawn_mock_oauth_server(move |path, form| {
            let seen_exchange = Arc::clone(&seen_exchange_srv);
            let token_fixture = token_fixture.clone();
            async move {
                if path.starts_with("/channels?") {
                    return (200, r#"{"items":[{"snippet":{"title":"Test channel"}}]}"#.into());
                }
                assert_eq!(path, "/token");
                *seen_exchange.lock().unwrap() = form;
                (200, token_fixture)
            }
        })
        .await;

        let cfg = OAuthClientConfig::new("client-123")
            .with_client_secret("secret-456")
            .with_endpoints(
                "https://accounts.google.com/o/oauth2/v2/auth",
                format!("{base_url}/token"),
                format!("{base_url}/revoke"),
            );
        let store = Arc::new(MemoryCredentialStore::new());
        let browser = Arc::new(MockBrowser::default());
        let session = Session::with_store(cfg.clone(), Arc::clone(&store) as _);
        let session = Session::with_parts(
            cfg,
            Arc::clone(&store) as _,
            Arc::clone(&browser) as _,
            session.inner.http.clone(),
        );

        let pending = session.start_sign_in().await.unwrap();
        let auth_url = pending.authorize_url().clone();
        let opened = browser.opened.lock().unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0], auth_url);
        drop(opened);

        let params: HashMap<String, String> = auth_url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(params.get("code_challenge_method").unwrap(), "S256");
        let challenge = params.get("code_challenge").unwrap().clone();
        let state = params.get("state").unwrap().clone();
        let redirect_uri = params.get("redirect_uri").unwrap().clone();
        assert!(redirect_uri.starts_with("http://127.0.0.1:"));

        let handle = tokio::spawn(pending.complete());

        // First send a stray /favicon.ico request — must be ignored, not fail sign-in.
        let http = reqwest::Client::new();
        let mut favicon_url = Url::parse(&redirect_uri).unwrap();
        favicon_url.set_path("/favicon.ico");
        let fav_resp = http.get(favicon_url).send().await.unwrap();
        assert_eq!(fav_resp.status(), 404);

        // Now deliver the real OAuth callback.
        let mut cb_url = Url::parse(&redirect_uri).unwrap();
        cb_url
            .query_pairs_mut()
            .append_pair("code", "auth-code-xyz")
            .append_pair("state", &state);
        let cb_resp = http.get(cb_url).send().await.unwrap();
        assert_eq!(cb_resp.status(), 200);

        let access = handle.await.unwrap().unwrap();
        assert_eq!(access.as_str(), "fixture-access-token-1");
        assert_eq!(
            store.load_refresh_token().unwrap().as_deref(),
            Some("fixture-refresh-token-1")
        );

        // The first account request subscribes to session changes after sign-in.
        let client = crate::youtube::YoutubeClient::with_config(
            Arc::new(session),
            crate::youtube::YoutubeConfig::default().with_base_url(base_url),
            reqwest::Client::new(),
        );
        assert_eq!(client.channel_title().await.unwrap().as_deref(), Some("Test channel"));

        let form = seen_exchange.lock().unwrap();
        assert_eq!(form.get("code").unwrap(), "auth-code-xyz");
        assert_eq!(form.get("grant_type").unwrap(), "authorization_code");
        let verifier = form.get("code_verifier").unwrap();
        assert_eq!(pkce_s256_challenge(verifier), challenge);

        srv.abort();
    }

    #[tokio::test]
    async fn oauth_callback_rejects_mismatched_state() {
        let cfg = OAuthClientConfig::new("client-123");
        let store = Arc::new(MemoryCredentialStore::new());
        let browser = Arc::new(MockBrowser::default());
        let session = Session::with_parts(
            cfg,
            Arc::clone(&store) as _,
            browser,
            reqwest::Client::new(),
        );

        let pending = session.start_sign_in().await.unwrap();
        let redirect_uri = pending.redirect_uri().to_owned();
        let handle = tokio::spawn(pending.complete());

        let mut cb_url = Url::parse(&redirect_uri).unwrap();
        cb_url
            .query_pairs_mut()
            .append_pair("code", "auth-code-xyz")
            .append_pair("state", "wrong-state");
        let resp = reqwest::Client::new().get(cb_url).send().await.unwrap();
        assert_eq!(resp.status(), 400);

        let err = handle.await.unwrap().unwrap_err();
        assert_eq!(err, AuthError::StateMismatch);
        assert_eq!(store.load_refresh_token().unwrap(), None);
    }

    #[tokio::test]
    async fn oauth_signin_is_cancellable_and_bounded_by_timeout() {
        let cfg = OAuthClientConfig::new("client-123")
            .with_callback_timeout(Duration::from_millis(80));
        let store = Arc::new(MemoryCredentialStore::new());
        let browser = Arc::new(MockBrowser::default());
        let session = Session::with_parts(
            cfg.clone(),
            Arc::clone(&store) as _,
            Arc::clone(&browser) as _,
            reqwest::Client::new(),
        );

        // 1. Bounded timeout expires when no callback arrives.
        let pending_timeout = session.start_sign_in().await.unwrap();
        let err = pending_timeout.complete().await.unwrap_err();
        assert_eq!(err, AuthError::TimedOut);

        // 2. Explicit cancel unblocks immediately before timeout.
        let cfg_long = cfg.with_callback_timeout(Duration::from_secs(60));
        let session_long = Session::with_parts(
            cfg_long,
            store,
            browser,
            reqwest::Client::new(),
        );
        let pending_cancel = session_long.start_sign_in().await.unwrap();
        let cancel_handle = pending_cancel.cancellation_handle();
        let task = tokio::spawn(pending_cancel.complete());
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel_handle.cancel();
        let err = task.await.unwrap().unwrap_err();
        assert_eq!(err, AuthError::Cancelled);
    }

    #[tokio::test]
    async fn browser_launch_failure_propagates_and_releases_listener() {
        let cfg = OAuthClientConfig::new("client-123");
        let store = Arc::new(MemoryCredentialStore::new());
        let session = Session::with_parts(
            cfg,
            store,
            Arc::new(FailingBrowser),
            reqwest::Client::new(),
        );
        let err = session.start_sign_in().await.err().unwrap();
        assert!(matches!(err, AuthError::BrowserLaunch(_)));
    }

    #[tokio::test]
    async fn concurrent_access_token_callers_share_single_refresh() {
        let refresh_calls = Arc::new(AtomicUsize::new(0));
        let refresh_calls_srv = Arc::clone(&refresh_calls);
        let refresh_fixture = include_str!("../fixtures/library/oauth_refresh_response.json").to_owned();

        let (base_url, srv) = spawn_mock_oauth_server(move |path, form| {
            let refresh_calls = Arc::clone(&refresh_calls_srv);
            let refresh_fixture = refresh_fixture.clone();
            async move {
                assert_eq!(path, "/token");
                assert_eq!(form.get("grant_type").unwrap(), "refresh_token");
                assert_eq!(form.get("refresh_token").unwrap(), "stored-rt-1");
                refresh_calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(40)).await;
                (200, refresh_fixture)
            }
        })
        .await;

        let cfg = OAuthClientConfig::new("client-123").with_endpoints(
            "https://accounts.google.com/o/oauth2/v2/auth",
            format!("{base_url}/token"),
            format!("{base_url}/revoke"),
        );
        let store = Arc::new(MemoryCredentialStore::with_token("stored-rt-1"));
        let session = Session::with_store(cfg, store);

        let mut joins = Vec::new();
        for _ in 0..8 {
            let s = session.clone();
            joins.push(tokio::spawn(async move { s.access_token().await }));
        }

        let mut tokens = Vec::new();
        for j in joins {
            tokens.push(j.await.unwrap().unwrap());
        }

        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
        for t in tokens {
            assert_eq!(t.as_str(), "fixture-access-token-2");
        }

        // Subsequent cached read does not hit the token endpoint again.
        let cached = session.access_token().await.unwrap();
        assert_eq!(cached.as_str(), "fixture-access-token-2");
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);

        srv.abort();
    }

    #[tokio::test]
    async fn disconnect_revokes_token_clears_store_and_invalidates_inflight_refresh() {
        let refresh_started = Arc::new(Notify::new());
        let refresh_started_srv = Arc::clone(&refresh_started);
        let revoked_tokens = Arc::new(StdMutex::new(Vec::<String>::new()));
        let revoked_tokens_srv = Arc::clone(&revoked_tokens);
        let refresh_fixture = include_str!("../fixtures/library/oauth_refresh_response.json").to_owned();

        let (base_url, srv) = spawn_mock_oauth_server(move |path, form| {
            let refresh_started = Arc::clone(&refresh_started_srv);
            let revoked_tokens = Arc::clone(&revoked_tokens_srv);
            let refresh_fixture = refresh_fixture.clone();
            async move {
                match path.as_str() {
                    "/token" => {
                        refresh_started.notify_one();
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        (200, refresh_fixture)
                    }
                    "/revoke" => {
                        if let Some(tok) = form.get("token") {
                            revoked_tokens.lock().unwrap().push(tok.clone());
                        }
                        (200, "{}".to_owned())
                    }
                    _ => (404, "{}".to_owned()),
                }
            }
        })
        .await;

        let cfg = OAuthClientConfig::new("client-123").with_endpoints(
            "https://accounts.google.com/o/oauth2/v2/auth",
            format!("{base_url}/token"),
            format!("{base_url}/revoke"),
        );
        let store = Arc::new(MemoryCredentialStore::with_token("stored-rt-revoke"));
        let session = Session::with_store(cfg, Arc::clone(&store) as _);

        let s_refresh = session.clone();
        let refresh_task = tokio::spawn(async move { s_refresh.access_token().await });
        refresh_started.notified().await;

        let disconnect_res = session.disconnect().await.unwrap();
        assert!(disconnect_res.revoked_remotely);
        assert_eq!(store.load_refresh_token().unwrap(), None);
        assert_eq!(
            revoked_tokens.lock().unwrap().as_slice(),
            &["stored-rt-revoke"]
        );

        let refresh_err = refresh_task.await.unwrap().unwrap_err();
        assert_eq!(refresh_err, AuthError::Disconnected);
        assert_eq!(session.access_token().await.unwrap_err(), AuthError::SignedOut);

        srv.abort();
    }

    #[tokio::test]
    async fn invalid_grant_clears_credential_and_requires_reauth() {
        let invalid_grant_fixture =
            include_str!("../fixtures/library/oauth_invalid_grant.json").to_owned();
        let (base_url, srv) = spawn_mock_oauth_server(move |_path, _form| {
            let body = invalid_grant_fixture.clone();
            async move { (400, body) }
        })
        .await;

        let cfg = OAuthClientConfig::new("client-123").with_endpoints(
            "https://accounts.google.com/o/oauth2/v2/auth",
            format!("{base_url}/token"),
            format!("{base_url}/revoke"),
        );
        let store = Arc::new(MemoryCredentialStore::with_token("revoked-rt"));
        let session = Session::with_store(cfg, Arc::clone(&store) as _);

        let err = session.access_token().await.unwrap_err();
        assert_eq!(err, AuthError::ReauthRequired);
        assert_eq!(store.load_refresh_token().unwrap(), None);

        srv.abort();
    }

    #[tokio::test]
    async fn access_denied_callback_returns_access_denied() {
        let cfg = OAuthClientConfig::new("client-123");
        let store = Arc::new(MemoryCredentialStore::new());
        let browser = Arc::new(MockBrowser::default());
        let session = Session::with_parts(
            cfg,
            Arc::clone(&store) as _,
            browser,
            reqwest::Client::new(),
        );

        let pending = session.start_sign_in().await.unwrap();
        let state = pending
            .authorize_url()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        let redirect_uri = pending.redirect_uri().to_owned();
        let handle = tokio::spawn(pending.complete());

        let mut cb_url = Url::parse(&redirect_uri).unwrap();
        cb_url
            .query_pairs_mut()
            .append_pair("error", "access_denied")
            .append_pair("state", &state);
        let resp = reqwest::Client::new().get(cb_url).send().await.unwrap();
        assert_eq!(resp.status(), 200);

        let err = handle.await.unwrap().unwrap_err();
        assert_eq!(err, AuthError::AccessDenied("access_denied".to_owned()));
        assert_eq!(store.load_refresh_token().unwrap(), None);
    }

    #[tokio::test]
    async fn rotated_refresh_token_is_persisted_and_used() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = Arc::clone(&calls);
        let seen_rts = Arc::new(StdMutex::new(Vec::<String>::new()));
        let seen_rts_srv = Arc::clone(&seen_rts);

        let (base_url, srv) = spawn_mock_oauth_server(move |_path, form| {
            let n = calls_srv.fetch_add(1, Ordering::SeqCst);
            let seen_rts = Arc::clone(&seen_rts_srv);
            async move {
                if let Some(rt) = form.get("refresh_token") {
                    seen_rts.lock().unwrap().push(rt.clone());
                }
                if n == 0 {
                    (
                        200,
                        r#"{"access_token":"acc-1","expires_in":0,"refresh_token":"rt-rotated-2"}"#
                            .to_owned(),
                    )
                } else {
                    (
                        200,
                        r#"{"access_token":"acc-2","expires_in":3600}"#.to_owned(),
                    )
                }
            }
        })
        .await;

        let cfg = OAuthClientConfig::new("client-123").with_endpoints(
            "https://accounts.google.com/o/oauth2/v2/auth",
            format!("{base_url}/token"),
            format!("{base_url}/revoke"),
        );
        let store = Arc::new(MemoryCredentialStore::with_token("rt-initial-1"));
        let session = Session::with_store(cfg, Arc::clone(&store) as _);

        let tok1 = session.access_token().await.unwrap();
        assert_eq!(tok1.as_str(), "acc-1");
        assert_eq!(
            store.load_refresh_token().unwrap().as_deref(),
            Some("rt-rotated-2")
        );

        // expires_in == 0 triggers immediate refresh on next call using rotated token.
        let tok2 = session.access_token().await.unwrap();
        assert_eq!(tok2.as_str(), "acc-2");
        assert_eq!(
            seen_rts.lock().unwrap().as_slice(),
            &["rt-initial-1", "rt-rotated-2"]
        );

        srv.abort();
    }
}
