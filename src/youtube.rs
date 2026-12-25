use crate::auth::{AuthError, Session};
use crate::model::{Page, PlaylistId, PlaylistItemId, VideoId};
use reqwest::header::{ETAG, HeaderValue, IF_NONE_MATCH};
use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use url::Url;

pub const DEFAULT_YOUTUBE_BASE_URL: &str = "https://www.googleapis.com/youtube/v3";
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_MAX_PAGES: usize = 100;
const PLAYLIST_TITLE_MAX_CHARS: usize = 150;

#[derive(Debug, Clone)]
pub struct YoutubeConfig {
    pub base_url: String,
    pub request_timeout: Duration,
    pub max_pages: usize,
}

impl Default for YoutubeConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_YOUTUBE_BASE_URL.to_owned(),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_pages: DEFAULT_MAX_PAGES,
        }
    }
}

impl YoutubeConfig {
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_owned();
        self
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    pub fn with_max_pages(mut self, max_pages: usize) -> Self {
        self.max_pages = max_pages.max(1);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaylistPrivacy {
    Private,
    Unlisted,
    Public,
    Unknown,
}

impl PlaylistPrivacy {
    fn from_api(value: Option<&str>) -> Self {
        match value {
            Some("private") => Self::Private,
            Some("unlisted") => Self::Unlisted,
            Some("public") => Self::Public,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistSummary {
    pub id: PlaylistId,
    pub title: String,
    pub privacy: PlaylistPrivacy,
    pub item_count: u32,
    pub writable: bool,
    pub thumbnail_url: Option<String>,
    pub channel_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistEntryAvailability {
    Available,
    Private,
    Deleted,
    Unavailable { reason: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistEntry {
    pub item_id: PlaylistItemId,
    pub video_id: Option<VideoId>,
    pub position: u32,
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub channel_title: Option<String>,
    pub availability: PlaylistEntryAvailability,
}

impl PlaylistEntry {
    pub fn is_playable(&self) -> bool {
        matches!(self.availability, PlaylistEntryAvailability::Available)
            && self.video_id.is_some()
    }

    pub fn display_position(&self) -> u32 {
        self.position.saturating_add(1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreatePlaylistResult {
    Created(PlaylistSummary),
    ReconciledCreated {
        playlist: PlaylistSummary,
        playlists: Vec<PlaylistSummary>,
    },
    Unconfirmed {
        playlists: Vec<PlaylistSummary>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddVideoResult {
    Added(PlaylistEntry),
    ReconciledAdded {
        entry: PlaylistEntry,
        entries: Vec<PlaylistEntry>,
    },
    Unconfirmed {
        entries: Vec<PlaylistEntry>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveEntryResult {
    Removed,
    ReconciledRemoved {
        entries: Vec<PlaylistEntry>,
    },
    Unconfirmed {
        entries: Vec<PlaylistEntry>,
    },
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum YoutubeError {
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error("account disconnected while request was in flight")]
    Disconnected,
    #[error("playlist edits are disabled in read-only scope")]
    ReadOnlyBuild,
    #[error("invalid playlist input: {0}")]
    InvalidInput(String),
    #[error("YouTube Data API quota exceeded")]
    QuotaExceeded,
    #[error("playlist cannot be modified")]
    PlaylistReadOnly,
    #[error("insufficient OAuth scope for YouTube playlist write")]
    InsufficientScope,
    #[error("YouTube resource not found{}: {message}", .reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default())]
    NotFound {
        reason: Option<String>,
        message: String,
    },
    #[error("YouTube rejected the request{}: {message}", .reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default())]
    BadRequest {
        reason: Option<String>,
        message: String,
    },
    #[error("YouTube Data API error (HTTP {status}): {message}")]
    ServerError { status: u16, message: String },
    #[error("YouTube network error: {0}")]
    Network(String),
    #[error("unreadable YouTube Data API response: {0}")]
    UnreadableResponse(String),
    #[error("write outcome for {operation} could not be confirmed and reload failed: {reload_error}")]
    AmbiguousWrite {
        operation: &'static str,
        reload_error: String,
    },
}

#[derive(Clone)]
struct CachedPlaylists {
    generation: u64,
    items: Vec<PlaylistSummary>,
    complete: bool,
}

#[derive(Clone)]
struct CachedEntries {
    generation: u64,
    items: Vec<PlaylistEntry>,
    complete: bool,
}

const MAX_VALIDATED_PAGES: usize = 64;
const MAX_PAGE_BYTES: usize = 256 * 1024;

fn body_etag(body: &str) -> Option<HeaderValue> {
    #[derive(Deserialize)]
    struct Version<'a> {
        etag: &'a str,
    }

    let tag = serde_json::from_str::<Version>(body).ok()?.etag;
    if tag.is_empty() || tag.contains('"') {
        return None;
    }
    HeaderValue::from_str(&format!(r#""{tag}""#)).ok()
}

#[derive(Clone)]
struct ValidatedPage {
    url: Url,
    generation: u64,
    etag: HeaderValue,
    body: Arc<str>,
}

#[derive(Clone)]
pub struct YoutubeClient {
    session: Arc<Session>,
    config: YoutubeConfig,
    http: Client,
    playlist_locks: Arc<StdMutex<HashMap<PlaylistId, Arc<AsyncMutex<()>>>>>,
    create_lock: Arc<AsyncMutex<()>>,
    validated_pages: Arc<StdMutex<VecDeque<ValidatedPage>>>,
    playlists_cache: Arc<StdMutex<Option<CachedPlaylists>>>,
    entries_cache: Arc<StdMutex<HashMap<PlaylistId, CachedEntries>>>,
}

impl YoutubeClient {
    pub fn new(session: Arc<Session>) -> Self {
        let config = YoutubeConfig::default();
        let http = Client::builder()
            .timeout(config.request_timeout)
            .build()
            .unwrap_or_else(|_| Client::new());
        Self::with_config(session, config, http)
    }

    pub fn with_config(session: Arc<Session>, config: YoutubeConfig, http: Client) -> Self {
        Self {
            session,
            config,
            http,
            playlist_locks: Arc::new(StdMutex::new(HashMap::new())),
            create_lock: Arc::new(AsyncMutex::new(())),
            validated_pages: Arc::default(),
            playlists_cache: Arc::new(StdMutex::new(None)),
            entries_cache: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    pub fn can_write(&self) -> bool {
        self.session.can_write()
    }

    pub fn clear_cached_state(&self) {
        self.validated_pages
            .lock()
            .expect("page cache poisoned")
            .clear();
        *self
            .playlists_cache
            .lock()
            .expect("playlists_cache lock poisoned") = None;
        self.entries_cache
            .lock()
            .expect("entries_cache lock poisoned")
            .clear();
    }

    pub async fn channel_title(&self) -> Result<Option<String>, YoutubeError> {
        let mut url = self.endpoint_url("channels")?;
        url.query_pairs_mut()
            .append_pair("part", "snippet")
            .append_pair("mine", "true")
            .append_pair("maxResults", "1");

        let (body, _) = self.send_read(url).await?;
        let parsed: ChannelListResponse = serde_json::from_str(&body)
            .map_err(|err| YoutubeError::UnreadableResponse(format!("channels JSON: {err}")))?;
        Ok(parsed
            .items
            .into_iter()
            .next()
            .and_then(|item| item.snippet)
            .map(|s| s.title)
            .filter(|t| !t.is_empty()))
    }

    pub async fn my_playlists(
        &self,
        page_token: Option<&str>,
    ) -> Result<Page<PlaylistSummary>, YoutubeError> {
        let mut url = self.endpoint_url("playlists")?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("part", "snippet,contentDetails,status")
                .append_pair("mine", "true")
                .append_pair("maxResults", "50");
            if let Some(tok) = page_token.filter(|t| !t.is_empty()) {
                qp.append_pair("pageToken", tok);
            }
        }

        let (body, epoch) = self.send_read(url).await?;
        let parsed: PlaylistListResponse = serde_json::from_str(&body)
            .map_err(|err| YoutubeError::UnreadableResponse(format!("playlists JSON: {err}")))?;

        let can_write = self.session.can_write();
        let items: Vec<PlaylistSummary> = parsed
            .items
            .into_iter()
            .map(|raw| raw.into_summary(can_write))
            .collect();
        let next_page_token = parsed.next_page_token.filter(|t| !t.is_empty());

        if page_token.is_none()
            && next_page_token.is_none()
            && self.session.is_generation_current(epoch)
        {
            *self
                .playlists_cache
                .lock()
                .expect("playlists_cache lock poisoned") = Some(CachedPlaylists {
                generation: epoch,
                items: items.clone(),
                complete: true,
            });
        }

        Ok(Page {
            items,
            next_page_token,
        })
    }

    pub async fn all_my_playlists(&self) -> Result<Vec<PlaylistSummary>, YoutubeError> {
        let mut all = Vec::new();
        let mut seen_tokens = HashSet::new();
        let mut next_token: Option<String> = None;
        let start_gen = self.session.generation();

        for _ in 0..self.config.max_pages {
            let page = self.my_playlists(next_token.as_deref()).await?;
            all.extend(page.items);
            match page.next_page_token {
                Some(tok) => {
                    if !seen_tokens.insert(tok.clone()) {
                        return Err(YoutubeError::UnreadableResponse(
                            "duplicate nextPageToken in playlists response".to_owned(),
                        ));
                    }
                    next_token = Some(tok);
                }
                None => {
                    let current_gen = self.session.generation();
                    if current_gen != start_gen && start_gen != 0 {
                        // A disconnect or re-auth happened between pages.
                        return Err(YoutubeError::Disconnected);
                    }
                    if current_gen != 0 || self.session.is_generation_current(current_gen) {
                        *self
                            .playlists_cache
                            .lock()
                            .expect("playlists_cache lock poisoned") = Some(CachedPlaylists {
                            generation: current_gen,
                            items: all.clone(),
                            complete: true,
                        });
                    }
                    return Ok(all);
                }
            }
        }

        Err(YoutubeError::UnreadableResponse(format!(
            "playlists pagination exceeded max_pages ({})",
            self.config.max_pages
        )))
    }

    pub async fn playlist_entries(
        &self,
        playlist_id: &PlaylistId,
        page_token: Option<&str>,
    ) -> Result<Page<PlaylistEntry>, YoutubeError> {
        match page_token {
            Some(token) => Ok(self.read_entries_page(playlist_id, Some(token), 0).await?.0),
            None => self.playlist_entries_prefix(playlist_id, 0).await,
        }
    }

    async fn read_entries_page(
        &self,
        playlist_id: &PlaylistId,
        page_token: Option<&str>,
        offset: usize,
    ) -> Result<(Page<PlaylistEntry>, u64), YoutubeError> {
        if playlist_id.0.trim().is_empty() {
            return Err(YoutubeError::InvalidInput(
                "playlist_id must not be empty".into(),
            ));
        }
        let mut url = self.endpoint_url("playlistItems")?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("part", "snippet,contentDetails,status")
                .append_pair("playlistId", &playlist_id.0)
                .append_pair("maxResults", "50");
            if let Some(token) = page_token.filter(|t| !t.is_empty()) {
                qp.append_pair("pageToken", token);
            }
        }
        let (body, generation) = self.send_read(url).await?;
        let parsed: PlaylistItemListResponse = serde_json::from_str(&body).map_err(|err| {
            YoutubeError::UnreadableResponse(format!("playlistItems JSON: {err}"))
        })?;
        let items = parsed
            .items
            .into_iter()
            .enumerate()
            .map(|(i, raw)| raw.into_entry((offset + i) as u32))
            .collect();
        let next_page_token = parsed.next_page_token.filter(|t| !t.is_empty());
        Ok((
            Page {
                items,
                next_page_token,
            },
            generation,
        ))
    }

    pub async fn all_playlist_entries(
        &self,
        playlist_id: &PlaylistId,
    ) -> Result<Vec<PlaylistEntry>, YoutubeError> {
        Ok(self
            .playlist_entries_prefix(playlist_id, usize::MAX)
            .await?
            .items)
    }

    pub async fn playlist_entries_prefix(
        &self,
        playlist_id: &PlaylistId,
        min_items: usize,
    ) -> Result<Page<PlaylistEntry>, YoutubeError> {
        let mut all = Vec::new();
        let mut seen_tokens = HashSet::new();
        let mut next_token: Option<String> = None;
        let epoch = self.session.generation();

        for _ in 0..self.config.max_pages {
            let (page, generation) = self
                .read_entries_page(playlist_id, next_token.as_deref(), all.len())
                .await?;
            if generation != epoch {
                return Err(YoutubeError::Disconnected);
            }
            all.extend(page.items);
            match page.next_page_token {
                Some(tok) => {
                    if !seen_tokens.insert(tok.clone()) {
                        return Err(YoutubeError::UnreadableResponse(
                            "duplicate nextPageToken in playlistItems response".to_owned(),
                        ));
                    }
                    if all.len() >= min_items {
                        return Ok(Page {
                            items: all,
                            next_page_token: Some(tok),
                        });
                    }
                    next_token = Some(tok);
                }
                None => {
                    if !self.session.is_generation_current(epoch) {
                        self.clear_cached_state();
                        return Err(YoutubeError::Disconnected);
                    }
                    self.entries_cache
                        .lock()
                        .expect("entries_cache lock poisoned")
                        .insert(
                            playlist_id.clone(),
                            CachedEntries {
                                generation: epoch,
                                items: all.clone(),
                                complete: true,
                            },
                        );
                    return Ok(Page {
                        items: all,
                        next_page_token: None,
                    });
                }
            }
        }

        Err(YoutubeError::UnreadableResponse(format!(
            "playlistItems pagination exceeded max_pages ({})",
            self.config.max_pages
        )))
    }

    pub async fn create_playlist(&self, title: &str) -> Result<CreatePlaylistResult, YoutubeError> {
        if !self.session.can_write() {
            return Err(YoutubeError::ReadOnlyBuild);
        }

        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(YoutubeError::InvalidInput(
                "playlist title must not be blank".to_owned(),
            ));
        }
        if trimmed.chars().count() > PLAYLIST_TITLE_MAX_CHARS {
            return Err(YoutubeError::InvalidInput(format!(
                "playlist title exceeds {PLAYLIST_TITLE_MAX_CHARS} characters"
            )));
        }

        let epoch = self.session.generation();
        let _create_guard = self.race_disconnect(epoch, self.create_lock.lock()).await?;

        let mut url = self.endpoint_url("playlists")?;
        url.query_pairs_mut()
            .append_pair("part", "snippet,status,contentDetails");

        let payload = CreatePlaylistRequest {
            snippet: CreatePlaylistSnippet { title: trimmed },
            status: CreatePlaylistStatus {
                privacy_status: "private",
            },
        };
        let body_json = serde_json::to_string(&payload)
            .map_err(|err| YoutubeError::InvalidInput(err.to_string()))?;

        let pre_snapshot = {
            let epoch = self.session.generation();
            let guard = self
                .playlists_cache
                .lock()
                .expect("playlists_cache lock poisoned");
            guard
                .as_ref()
                .filter(|c| c.complete && c.generation == epoch)
                .map(|c| {
                    c.items
                        .iter()
                        .map(|p| p.id.clone())
                        .collect::<HashSet<PlaylistId>>()
                })
        };

        match self
            .send_write(epoch, Method::POST, url, Some(body_json))
            .await
        {
            Ok((resp_body, epoch)) => {
                let raw: ApiPlaylist = serde_json::from_str(&resp_body).map_err(|err| {
                    YoutubeError::UnreadableResponse(format!("create_playlist JSON: {err}"))
                })?;
                let summary = raw.into_summary(true);
                if self.session.is_generation_current(epoch) {
                    let mut guard = self
                        .playlists_cache
                        .lock()
                        .expect("playlists_cache lock poisoned");
                    if let Some(cache) = guard.as_mut().filter(|c| c.generation == epoch) {
                        cache.items.push(summary.clone());
                    }
                }
                Ok(CreatePlaylistResult::Created(summary))
            }
            Err(WriteFailure::Fatal(err)) => Err(err),
            Err(WriteFailure::Ambiguous) => {
                let playlists = self.race_disconnect(epoch, self.all_my_playlists()).await?.map_err(|reload_err| {
                    if matches!(reload_err, YoutubeError::Disconnected) {
                        YoutubeError::Disconnected
                    } else {
                        YoutubeError::AmbiguousWrite {
                            operation: "create_playlist",
                            reload_error: reload_err.to_string(),
                        }
                    }
                })?;

                if let Some(known_ids) = pre_snapshot {
                    if let Some(created) = playlists.iter().find(|p| {
                        !known_ids.contains(&p.id)
                            && p.title == trimmed
                            && p.privacy == PlaylistPrivacy::Private
                    }) {
                        return Ok(CreatePlaylistResult::ReconciledCreated {
                            playlist: created.clone(),
                            playlists,
                        });
                    }
                }

                Ok(CreatePlaylistResult::Unconfirmed { playlists })
            }
        }
    }

    pub async fn add_video(
        &self,
        playlist_id: &PlaylistId,
        video_id: &VideoId,
    ) -> Result<AddVideoResult, YoutubeError> {
        if !self.session.can_write() {
            return Err(YoutubeError::ReadOnlyBuild);
        }
        if playlist_id.0.trim().is_empty() {
            return Err(YoutubeError::InvalidInput(
                "playlist_id must not be empty".to_owned(),
            ));
        }
        if video_id.0.trim().is_empty() {
            return Err(YoutubeError::InvalidInput(
                "video_id must not be empty".to_owned(),
            ));
        }

        let epoch = self.session.generation();
        let _playlist_guard = self.race_disconnect(epoch, self.lock_playlist(playlist_id)).await?;

        let mut url = self.endpoint_url("playlistItems")?;
        url.query_pairs_mut()
            .append_pair("part", "snippet,contentDetails,status");

        let payload = AddVideoRequest {
            snippet: AddVideoSnippet {
                playlist_id: &playlist_id.0,
                resource_id: AddVideoResourceId {
                    kind: "youtube#video",
                    video_id: &video_id.0,
                },
            },
        };
        let body_json = serde_json::to_string(&payload)
            .map_err(|err| YoutubeError::InvalidInput(err.to_string()))?;

        let pre_snapshot = {
            let epoch = self.session.generation();
            let guard = self
                .entries_cache
                .lock()
                .expect("entries_cache lock poisoned");
            guard
                .get(playlist_id)
                .filter(|c| c.complete && c.generation == epoch)
                .map(|c| {
                    c.items
                        .iter()
                        .map(|e| e.item_id.clone())
                        .collect::<HashSet<PlaylistItemId>>()
                })
        };

        match self
            .send_write(epoch, Method::POST, url, Some(body_json))
            .await
        {
            Ok((resp_body, epoch)) => {
                let raw: ApiPlaylistItem = serde_json::from_str(&resp_body).map_err(|err| {
                    YoutubeError::UnreadableResponse(format!("add_video JSON: {err}"))
                })?;
                let entry = raw.into_entry(0);
                if self.session.is_generation_current(epoch) {
                    let mut guard = self
                        .entries_cache
                        .lock()
                        .expect("entries_cache lock poisoned");
                    if let Some(cache) = guard.get_mut(playlist_id).filter(|c| c.generation == epoch)
                    {
                        let mut cached_entry = entry.clone();
                        cached_entry.position = cache.items.len() as u32;
                        cache.items.push(cached_entry);
                    }
                }
                Ok(AddVideoResult::Added(entry))
            }
            Err(WriteFailure::Fatal(err)) => Err(err),
            Err(WriteFailure::Ambiguous) => {
                let entries = self
                    .race_disconnect(epoch, self.all_playlist_entries(playlist_id))
                    .await?
                    .map_err(|reload_err| {
                        if matches!(reload_err, YoutubeError::Disconnected) {
                            YoutubeError::Disconnected
                        } else {
                            YoutubeError::AmbiguousWrite {
                                operation: "add_video",
                                reload_error: reload_err.to_string(),
                            }
                        }
                    })?;

                if let Some(known_ids) = pre_snapshot {
                    if let Some(added) = entries.iter().find(|entry| {
                        !known_ids.contains(&entry.item_id)
                            && entry.video_id.as_ref() == Some(video_id)
                    }) {
                        return Ok(AddVideoResult::ReconciledAdded {
                            entry: added.clone(),
                            entries,
                        });
                    }
                }

                Ok(AddVideoResult::Unconfirmed { entries })
            }
        }
    }

    pub async fn remove_entry(
        &self,
        playlist_id: &PlaylistId,
        item_id: &PlaylistItemId,
    ) -> Result<RemoveEntryResult, YoutubeError> {
        if !self.session.can_write() {
            return Err(YoutubeError::ReadOnlyBuild);
        }
        if playlist_id.0.trim().is_empty() {
            return Err(YoutubeError::InvalidInput(
                "playlist_id must not be empty".to_owned(),
            ));
        }
        if item_id.0.trim().is_empty() {
            return Err(YoutubeError::InvalidInput(
                "item_id must not be empty".to_owned(),
            ));
        }

        let epoch = self.session.generation();
        let _playlist_guard = self.race_disconnect(epoch, self.lock_playlist(playlist_id)).await?;

        let mut url = self.endpoint_url("playlistItems")?;
        url.query_pairs_mut().append_pair("id", &item_id.0);

        match self.send_write(epoch, Method::DELETE, url, None).await {
            Ok((_, epoch)) => {
                if self.session.is_generation_current(epoch) {
                    let mut guard = self
                        .entries_cache
                        .lock()
                        .expect("entries_cache lock poisoned");
                    if let Some(cache) = guard.get_mut(playlist_id).filter(|c| c.generation == epoch)
                    {
                        cache.items.retain(|e| &e.item_id != item_id);
                    }
                }
                Ok(RemoveEntryResult::Removed)
            }
            Err(WriteFailure::Fatal(err)) => Err(err),
            Err(WriteFailure::Ambiguous) => {
                let entries = self
                    .race_disconnect(epoch, self.all_playlist_entries(playlist_id))
                    .await?
                    .map_err(|reload_err| {
                        if matches!(reload_err, YoutubeError::Disconnected) {
                            YoutubeError::Disconnected
                        } else {
                            YoutubeError::AmbiguousWrite {
                                operation: "remove_entry",
                                reload_error: reload_err.to_string(),
                            }
                        }
                    })?;

                if entries.iter().any(|entry| &entry.item_id == item_id) {
                    Ok(RemoveEntryResult::Unconfirmed { entries })
                } else {
                    Ok(RemoveEntryResult::ReconciledRemoved { entries })
                }
            }
        }
    }

    async fn lock_playlist(&self, playlist_id: &PlaylistId) -> OwnedMutexGuard<()> {
        let mutex = {
            let mut map = self
                .playlist_locks
                .lock()
                .expect("playlist_locks lock poisoned");
            Arc::clone(
                map.entry(playlist_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        mutex.lock_owned().await
    }

    fn endpoint_url(&self, resource: &str) -> Result<Url, YoutubeError> {
        let full = format!("{}/{}", self.config.base_url.trim_end_matches('/'), resource);
        Url::parse(&full).map_err(|err| YoutubeError::InvalidInput(format!("invalid URL: {err}")))
    }

    async fn send_read(&self, url: Url) -> Result<(Arc<str>, u64), YoutubeError> {
        let mut token = self.session.access_token().await?;
        let cacheable = url.path().ends_with("/playlistItems");

        for attempt in 0..2 {
            let epoch = token.generation();
            let mut request = self.http.get(url.clone()).bearer_auth(token.as_str());
            let previous = if cacheable {
                self.validated_pages
                    .lock()
                    .expect("page cache poisoned")
                    .iter()
                    .find(|p| p.generation == epoch && p.url == url)
                    .cloned()
            } else {
                None
            };
            if let Some(page) = &previous {
                request = request.header(IF_NONE_MATCH, &page.etag);
            }
            let resp = self
                .race_disconnect(epoch, request.send())
                .await?
                .map_err(|err| YoutubeError::Network(err.to_string()))?;

            let status = resp.status();
            let etag = resp.headers().get(ETAG).cloned();
            let body = self
                .race_disconnect(epoch, resp.text())
                .await?
                .map_err(|err| YoutubeError::Network(err.to_string()))?;

            if !self.session.is_generation_current(epoch) {
                self.clear_cached_state();
                return Err(YoutubeError::Disconnected);
            }

            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                token = self
                    .session
                    .refresh_after_unauthorized(&token)
                    .await
                    .map_err(map_auth_disconnect)?;
                continue;
            }

            if status == StatusCode::NOT_MODIFIED
                && let Some(page) = previous
            {
                return Ok((page.body, epoch));
            }
            if !status.is_success() {
                return Err(map_api_error(status, &body));
            }

            let body: Arc<str> = body.into();
            if cacheable {
                let etag = if body.len() <= MAX_PAGE_BYTES {
                    etag.or_else(|| body_etag(&body))
                } else {
                    None
                };
                let mut pages = self.validated_pages.lock().expect("page cache poisoned");
                pages.retain(|p| p.generation == epoch && p.url != url);
                if let Some(etag) = etag && self.session.is_generation_current(epoch)
                {
                    pages.push_front(ValidatedPage {
                        url,
                        generation: epoch,
                        etag,
                        body: Arc::clone(&body),
                    });
                    pages.truncate(MAX_VALIDATED_PAGES);
                }
            }
            return Ok((body, epoch));
        }

        unreachable!("read loop runs at most two attempts")
    }

    async fn send_write(
        &self,
        expected_epoch: u64,
        method: Method,
        url: Url,
        body_json: Option<String>,
    ) -> Result<(String, u64), WriteFailure> {
        let mut token = self
            .session
            .access_token()
            .await
            .map_err(|e| WriteFailure::Fatal(map_auth_disconnect(e)))?;

        for attempt in 0..2 {
            let epoch = token.generation();
            if epoch != expected_epoch {
                return Err(WriteFailure::Fatal(YoutubeError::Disconnected));
            }
            let mut req = self
                .http
                .request(method.clone(), url.clone())
                .bearer_auth(token.as_str());
            if let Some(ref json) = body_json {
                req = req
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(json.clone());
            }

            let resp = match self.race_disconnect(epoch, req.send()).await {
                Ok(Ok(r)) => r,
                Ok(Err(err)) => {
                    if err.is_connect() {
                        return Err(WriteFailure::Fatal(YoutubeError::Network(err.to_string())));
                    }
                    // The request may already have been submitted to YouTube; do not retry blindly.
                    return Err(WriteFailure::Ambiguous);
                }
                Err(disconnected) => return Err(WriteFailure::Fatal(disconnected)),
            };

            let status = resp.status();
            if status == StatusCode::GATEWAY_TIMEOUT {
                return Err(WriteFailure::Ambiguous);
            }

            let resp_body = match self.race_disconnect(epoch, resp.text()).await {
                Ok(Ok(text)) => text,
                Ok(Err(_)) => {
                    return Err(WriteFailure::Ambiguous);
                }
                Err(disconnected) => return Err(WriteFailure::Fatal(disconnected)),
            };

            if !self.session.is_generation_current(epoch) {
                self.clear_cached_state();
                return Err(WriteFailure::Fatal(YoutubeError::Disconnected));
            }

            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                token = self
                    .session
                    .refresh_after_unauthorized(&token)
                    .await
                    .map_err(|e| WriteFailure::Fatal(map_auth_disconnect(e)))?;
                continue;
            }

            if !status.is_success() {
                return Err(WriteFailure::Fatal(map_api_error(status, &resp_body)));
            }

            return Ok((resp_body, epoch));
        }

        unreachable!("write loop runs at most two attempts")
    }

    async fn race_disconnect<F, T>(&self, epoch: u64, fut: F) -> Result<T, YoutubeError>
    where
        F: std::future::Future<Output = T>,
    {
        if !self.session.is_generation_current(epoch) {
            self.clear_cached_state();
            return Err(YoutubeError::Disconnected);
        }

        tokio::select! {
            biased;
            _ = self.session.wait_for_generation_change(epoch) => {
                self.clear_cached_state();
                Err(YoutubeError::Disconnected)
            }
            out = fut => Ok(out),
        }
    }
}

enum WriteFailure {
    Fatal(YoutubeError),
    Ambiguous,
}

fn map_auth_disconnect(err: AuthError) -> YoutubeError {
    match err {
        AuthError::Disconnected => YoutubeError::Disconnected,
        other => YoutubeError::Auth(other),
    }
}

fn is_system_readonly_playlist(id: &str) -> bool {
    matches!(id, "LL" | "WL" | "HL")
}

fn map_api_error(status: StatusCode, body: &str) -> YoutubeError {
    let parsed: Option<ApiErrorEnvelope> = serde_json::from_str(body).ok();
    let (reason, message) = match parsed {
        Some(env) => {
            let reason = env
                .error
                .errors
                .into_iter()
                .find_map(|d| d.reason)
                .filter(|r| !r.is_empty());
            (reason, env.error.message)
        }
        None => (None, format!("HTTP {status}")),
    };

    if let Some(r) = reason.as_deref() {
        if matches!(
            r,
            "quotaExceeded" | "dailyLimitExceeded" | "rateLimitExceeded" | "userRateLimitExceeded"
        ) {
            return YoutubeError::QuotaExceeded;
        }
        if r == "insufficientPermissions" {
            return YoutubeError::InsufficientScope;
        }
        if matches!(r, "playlistOperationUnsupported" | "playlistItemsNotAccessible") {
            return YoutubeError::PlaylistReadOnly;
        }
    }

    match status {
        StatusCode::UNAUTHORIZED => YoutubeError::Auth(AuthError::ReauthRequired),
        StatusCode::FORBIDDEN => {
            if reason.as_deref() == Some("forbidden") {
                YoutubeError::PlaylistReadOnly
            } else {
                YoutubeError::BadRequest { reason, message }
            }
        }
        StatusCode::NOT_FOUND => YoutubeError::NotFound { reason, message },
        StatusCode::BAD_REQUEST => YoutubeError::BadRequest { reason, message },
        StatusCode::TOO_MANY_REQUESTS => YoutubeError::QuotaExceeded,
        s if s.is_server_error() => YoutubeError::ServerError {
            status: s.as_u16(),
            message,
        },
        s => YoutubeError::ServerError {
            status: s.as_u16(),
            message,
        },
    }
}

#[derive(Serialize)]
struct CreatePlaylistRequest<'a> {
    snippet: CreatePlaylistSnippet<'a>,
    status: CreatePlaylistStatus<'a>,
}

#[derive(Serialize)]
struct CreatePlaylistSnippet<'a> {
    title: &'a str,
}

#[derive(Serialize)]
struct CreatePlaylistStatus<'a> {
    #[serde(rename = "privacyStatus")]
    privacy_status: &'a str,
}

#[derive(Serialize)]
struct AddVideoRequest<'a> {
    snippet: AddVideoSnippet<'a>,
}

#[derive(Serialize)]
struct AddVideoSnippet<'a> {
    #[serde(rename = "playlistId")]
    playlist_id: &'a str,
    #[serde(rename = "resourceId")]
    resource_id: AddVideoResourceId<'a>,
}

#[derive(Serialize)]
struct AddVideoResourceId<'a> {
    kind: &'a str,
    #[serde(rename = "videoId")]
    video_id: &'a str,
}

#[derive(Deserialize)]
struct ApiErrorEnvelope {
    error: ApiErrorBody,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    #[serde(default)]
    message: String,
    #[serde(default)]
    errors: Vec<ApiErrorDetail>,
}

#[derive(Deserialize)]
struct ApiErrorDetail {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
struct ChannelListResponse {
    #[serde(default)]
    items: Vec<ApiChannel>,
}

#[derive(Deserialize)]
struct ApiChannel {
    #[serde(default)]
    snippet: Option<ApiChannelSnippet>,
}

#[derive(Deserialize)]
struct ApiChannelSnippet {
    #[serde(default)]
    title: String,
}

#[derive(Deserialize)]
struct PlaylistListResponse {
    #[serde(default, rename = "nextPageToken")]
    next_page_token: Option<String>,
    #[serde(default)]
    items: Vec<ApiPlaylist>,
}

#[derive(Deserialize)]
struct ApiPlaylist {
    id: String,
    #[serde(default)]
    snippet: Option<ApiPlaylistSnippet>,
    #[serde(default)]
    status: Option<ApiPlaylistStatus>,
    #[serde(default, rename = "contentDetails")]
    content_details: Option<ApiPlaylistContentDetails>,
}

#[derive(Deserialize)]
struct ApiPlaylistSnippet {
    #[serde(default)]
    thumbnails: serde_json::Value,
    #[serde(default)]
    title: String,
    #[serde(default, rename = "channelTitle")]
    channel_title: Option<String>,
}

#[derive(Deserialize)]
struct ApiPlaylistStatus {
    #[serde(default, rename = "privacyStatus")]
    privacy_status: Option<String>,
}

#[derive(Deserialize)]
struct ApiPlaylistContentDetails {
    #[serde(default, rename = "itemCount")]
    item_count: u32,
}

fn thumbnail_url(thumbnails: &serde_json::Value) -> Option<String> {
    ["maxres", "medium", "standard", "high", "default"]
        .iter()
        .filter_map(|size| thumbnails.get(size)?.get("url")?.as_str())
        .find(|url| url.starts_with("https://"))
        .map(str::to_owned)
}

impl ApiPlaylist {
    fn into_summary(self, can_write_scope: bool) -> PlaylistSummary {
        let writable = can_write_scope && !is_system_readonly_playlist(&self.id);
        let (title, channel_title, thumbnail_url) = match self.snippet {
            Some(s) => (s.title, s.channel_title.filter(|t| !t.is_empty()), thumbnail_url(&s.thumbnails)), 
            None => (String::new(), None, None),
        };
        let privacy = PlaylistPrivacy::from_api(
            self.status
                .as_ref()
                .and_then(|s| s.privacy_status.as_deref()),
        );
        let item_count = self.content_details.map(|c| c.item_count).unwrap_or(0);
        PlaylistSummary {
            id: PlaylistId(self.id),
            title,
            privacy,
            item_count,
            writable,
            thumbnail_url,
            channel_title,
        }
    }
}

#[derive(Deserialize)]
struct PlaylistItemListResponse {
    #[serde(default, rename = "nextPageToken")]
    next_page_token: Option<String>,
    #[serde(default)]
    items: Vec<ApiPlaylistItem>,
}

#[derive(Deserialize)]
struct ApiPlaylistItem {
    id: String,
    #[serde(default)]
    snippet: Option<ApiPlaylistItemSnippet>,
    #[serde(default, rename = "contentDetails")]
    content_details: Option<ApiPlaylistItemContentDetails>,
    #[serde(default)]
    status: Option<ApiPlaylistStatus>,
}

#[derive(Deserialize)]
struct ApiPlaylistItemSnippet {
    #[serde(default)]
    thumbnails: serde_json::Value,
    #[serde(default)]
    position: Option<u32>,
    #[serde(default)]
    title: String,
    #[serde(default, rename = "videoOwnerChannelTitle")]
    video_owner_channel_title: Option<String>,
    #[serde(default, rename = "resourceId")]
    resource_id: Option<ApiResourceId>,
}

#[derive(Deserialize)]
struct ApiResourceId {
    #[serde(default, rename = "videoId")]
    video_id: Option<String>,
}

#[derive(Deserialize)]
struct ApiPlaylistItemContentDetails {
    #[serde(default, rename = "videoId")]
    video_id: Option<String>,
}

impl ApiPlaylistItem {
    fn into_entry(self, fallback_position: u32) -> PlaylistEntry {
        let privacy_status = self
            .status
            .as_ref()
            .and_then(|s| s.privacy_status.as_deref())
            .map(str::to_owned);

        let content_video_id = self
            .content_details
            .and_then(|c| c.video_id)
            .filter(|v| !v.is_empty());

        let (position, title, channel_title, thumbnail_url, snippet_video_id) = match self.snippet {
            Some(s) => (
                s.position.unwrap_or(fallback_position),
                s.title,
                s.video_owner_channel_title.filter(|t| !t.is_empty()),
                thumbnail_url(&s.thumbnails),
                s.resource_id
                    .and_then(|r| r.video_id)
                    .filter(|v| !v.is_empty()),
            ),
            None => (fallback_position, String::new(), None, None, None),
        };

        let raw_video_id = snippet_video_id.or(content_video_id);
        let availability = classify_availability(
            &title,
            channel_title.as_deref(),
            privacy_status.as_deref(),
            raw_video_id.as_deref(),
        );

        PlaylistEntry {
            item_id: PlaylistItemId(self.id),
            video_id: raw_video_id.map(VideoId),
            position,
            title,
            channel_title,
            thumbnail_url,
            availability,
        }
    }
}

fn classify_availability(
    title: &str,
    owner_channel: Option<&str>,
    privacy_status: Option<&str>,
    video_id: Option<&str>,
) -> PlaylistEntryAvailability {
    if title.eq_ignore_ascii_case("Deleted video") {
        return PlaylistEntryAvailability::Deleted;
    }
    if title.eq_ignore_ascii_case("Private video") && owner_channel.is_none() {
        return PlaylistEntryAvailability::Private;
    }
    if privacy_status == Some("privacyStatusUnspecified") && owner_channel.is_none() {
        return PlaylistEntryAvailability::Deleted;
    }
    if privacy_status == Some("private") && owner_channel.is_none() {
        return PlaylistEntryAvailability::Private;
    }
    if video_id.is_none() {
        return PlaylistEntryAvailability::Unavailable {
            reason: Some("missing video id".to_owned()),
        };
    }
    PlaylistEntryAvailability::Available
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{MemoryCredentialStore, OAuthClientConfig, OAuthScope};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::Notify;

    #[derive(Clone, Debug)]
    struct RecordedRequest {
        method: String,
        path_and_query: String,
        auth: Option<String>,
        if_none_match: Option<String>,
        body: String,
    }

    enum MockAction {
        Json(u16, String),
        Empty(u16),
        DropConnectionAfterRead,
        HangUntil(Duration),
    }

    async fn spawn_mock_api<F, Fut>(handler: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(RecordedRequest) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = MockAction> + Send,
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
                    if reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_owned();
                    let path_and_query = parts.next().unwrap_or("/").to_owned();
                    let mut content_length = 0usize;
                    let mut auth = None;
                    let mut if_none_match = None;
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
                            } else if k.eq_ignore_ascii_case("if-none-match") {
                                if_none_match = Some(v.trim().to_owned());
                            } else if k.eq_ignore_ascii_case("authorization") {
                                auth = Some(v.trim().to_owned());
                            }
                        }
                    }
                    let mut body_bytes = vec![0u8; content_length];
                    if content_length > 0 {
                        let _ = reader.read_exact(&mut body_bytes).await;
                    }
                    let req = RecordedRequest {
                        method,
                        path_and_query,
                        auth,
                        if_none_match,
                        body: String::from_utf8_lossy(&body_bytes).into_owned(),
                    };
                    match handler(req).await {
                        MockAction::Json(status, body) => {
                            let status_line = status_text(status);
                            let resp = format!(
                                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.shutdown().await;
                        }
                        MockAction::Empty(status) => {
                            let status_line = status_text(status);
                            let resp = format!(
                                "HTTP/1.1 {status_line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            );
                            let _ = stream.write_all(resp.as_bytes()).await;
                            let _ = stream.shutdown().await;
                        }
                        MockAction::DropConnectionAfterRead => {
                            drop(reader);
                            drop(stream);
                        }
                        MockAction::HangUntil(d) => {
                            tokio::time::sleep(d).await;
                        }
                    }
                });
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    fn status_text(status: u16) -> &'static str {
        match status {
            304 => "304 Not Modified",
            200 => "200 OK",
            204 => "204 No Content",
            400 => "400 Bad Request",
            401 => "401 Unauthorized",
            403 => "403 Forbidden",
            404 => "404 Not Found",
            504 => "504 Gateway Timeout",
            _ => "500 Internal Server Error",
        }
    }

    async fn connected_session(
        token_url: Option<&str>,
        revoke_url: Option<&str>,
        scope: OAuthScope,
    ) -> Arc<Session> {
        let mut cfg = OAuthClientConfig::new("test-client").with_scopes(vec![scope]);
        if let (Some(tok), Some(rev)) = (token_url, revoke_url) {
            cfg = cfg.with_endpoints(
                "https://accounts.google.com/o/oauth2/v2/auth",
                tok,
                rev,
            );
        }
        let store = Arc::new(MemoryCredentialStore::with_token("rt-valid"));
        let session = Arc::new(Session::with_store(cfg, store));
        let _ = session.access_token().await;
        session
    }

    async fn session_with_mock_oauth(scope: OAuthScope) -> (Arc<Session>, tokio::task::JoinHandle<()>) {
        let refresh_fixture =
            include_str!("../fixtures/library/oauth_refresh_response.json").to_owned();
        let (oauth_base, oauth_srv) = spawn_mock_api(move |req| {
            let body = refresh_fixture.clone();
            async move {
                if req.path_and_query == "/token" {
                    MockAction::Json(200, body)
                } else {
                    MockAction::Json(200, "{}".to_owned())
                }
            }
        })
        .await;

        let token_ep = format!("{oauth_base}/token");
        let revoke_ep = format!("{oauth_base}/revoke");
        let session = connected_session(Some(&token_ep), Some(&revoke_ep), scope).await;
        (session, oauth_srv)
    }

    #[tokio::test]
    async fn refresh_revalidates_each_loaded_page_and_accepts_changes_after_page_one() {
        let first = include_str!("../fixtures/library/playlist_items_page1.json");
        let last = include_str!("../fixtures/library/playlist_items_page2.json");
        let (session, oauth) = session_with_mock_oauth(OAuthScope::ForceSsl).await;
        let validated = Arc::new(AtomicUsize::new(0));
        let count = validated.clone();
        let (url, api) = spawn_mock_api(move |req| {
            let count = count.clone();
            async move {
                let second_page = req.path_and_query.contains("pageToken=");
                if let Some(etag) = req.if_none_match {
                    assert_eq!(etag, if second_page { r#""last""# } else { r#""first""# });
                    count.fetch_add(1, Ordering::SeqCst);
                    if second_page {
                        return MockAction::Json(200, r#"{"items":[]}"#.into());
                    }
                    return MockAction::Empty(304);
                }
                let (text, version) = if second_page { (last, "last") } else { (first, "first") };
                let mut body: serde_json::Value = serde_json::from_str(text).unwrap();
                body["etag"] = version.into();
                MockAction::Json(200, body.to_string())
            }
        })
        .await;
        let client = YoutubeClient::with_config(
            session,
            YoutubeConfig::default().with_base_url(url),
            Client::new(),
        );
        let id = PlaylistId("drive".into());
        let original = client.all_playlist_entries(&id).await.unwrap();
        let updated = client
            .playlist_entries_prefix(&id, original.len())
            .await
            .unwrap();
        assert!(updated.next_page_token.is_none());
        assert_eq!(updated.items, original[..original.len() - 1]);
        assert_eq!(validated.load(Ordering::SeqCst), 2);
        oauth.abort();
        api.abort();
    }

    #[tokio::test]
    async fn lists_all_playlists_across_pages_and_marks_readonly_system_playlist() {
        let page1 = include_str!("../fixtures/library/playlists_page1.json").to_owned();
        let page2 = include_str!("../fixtures/library/playlists_page2.json").to_owned();
        let (session, oauth_srv) = session_with_mock_oauth(OAuthScope::ForceSsl).await;

        let (api_base, api_srv) = spawn_mock_api(move |req| {
            let page1 = page1.clone();
            let page2 = page2.clone();
            async move {
                assert_eq!(req.method, "GET");
                assert_eq!(
                    req.auth.as_deref(),
                    Some("Bearer fixture-access-token-2")
                );
                if req.path_and_query.contains("pageToken=CDIQAA") {
                    MockAction::Json(200, page2)
                } else {
                    MockAction::Json(200, page1)
                }
            }
        })
        .await;

        let client = YoutubeClient::with_config(
            session,
            YoutubeConfig::default().with_base_url(api_base),
            reqwest::Client::new(),
        );

        let playlists = client.all_my_playlists().await.unwrap();
        assert_eq!(playlists.len(), 3);
        assert_eq!(playlists[0].id, PlaylistId("PL_DRIVE_001".into()));
        assert_eq!(playlists[0].title, "Drive");
        assert_eq!(playlists[0].privacy, PlaylistPrivacy::Private);
        assert_eq!(playlists[0].item_count, 4);
        assert!(playlists[0].writable);
        assert_eq!(playlists[0].channel_title.as_deref(), Some("Test Listener"));

        assert_eq!(playlists[1].id, PlaylistId("PL_FOCUS_002".into()));
        assert_eq!(playlists[1].privacy, PlaylistPrivacy::Unlisted);
        assert!(playlists[1].writable);

        assert_eq!(playlists[2].id, PlaylistId("LL".into()));
        assert!(!playlists[2].writable);

        api_srv.abort();
        oauth_srv.abort();
    }

    #[tokio::test]
    async fn preserves_duplicate_occurrences_unavailable_rows_and_pagination() {
        let page1 = include_str!("../fixtures/library/playlist_items_page1.json").to_owned();
        let page2 = include_str!("../fixtures/library/playlist_items_page2.json").to_owned();
        let (session, oauth_srv) = session_with_mock_oauth(OAuthScope::ForceSsl).await;

        let (api_base, api_srv) = spawn_mock_api(move |req| {
            let page1 = page1.clone();
            let page2 = page2.clone();
            async move {
                if req.path_and_query.contains("pageToken=EAAaBlBUOkNBRQ") {
                    MockAction::Json(200, page2)
                } else {
                    MockAction::Json(200, page1)
                }
            }
        })
        .await;

        let client = YoutubeClient::with_config(
            session,
            YoutubeConfig::default().with_base_url(api_base),
            reqwest::Client::new(),
        );

        let entries = client
            .all_playlist_entries(&PlaylistId("PL_DRIVE_001".into()))
            .await
            .unwrap();
        assert_eq!(entries.len(), 4);

        // Two occurrences of the same VideoId keep distinct PlaylistItemIds and positions.
        assert_eq!(entries[0].item_id, PlaylistItemId("PLI_OCCURRENCE_1".into()));
        assert_eq!(entries[1].item_id, PlaylistItemId("PLI_OCCURRENCE_2_DUP".into()));
        assert_eq!(entries[0].video_id, entries[1].video_id);
        assert_eq!(entries[0].display_position(), 1);
        assert_eq!(entries[1].display_position(), 2);
        assert!(entries[0].is_playable());
        assert!(entries[1].is_playable());

        // Unavailable rows are represented explicitly and are not playable.
        assert_eq!(entries[2].availability, PlaylistEntryAvailability::Private);
        assert!(!entries[2].is_playable());
        assert_eq!(entries[3].availability, PlaylistEntryAvailability::Deleted);
        assert!(!entries[3].is_playable());

        api_srv.abort();
        oauth_srv.abort();
    }

    #[tokio::test]
    async fn create_private_playlist_and_add_and_remove_specific_occurrence() {
        let create_resp = include_str!("../fixtures/library/create_playlist_response.json").to_owned();
        let add_resp = include_str!("../fixtures/library/add_video_response.json").to_owned();
        let requests = Arc::new(StdMutex::new(Vec::<RecordedRequest>::new()));
        let requests_srv = Arc::clone(&requests);
        let (session, oauth_srv) = session_with_mock_oauth(OAuthScope::ForceSsl).await;

        let (api_base, api_srv) = spawn_mock_api(move |req| {
            let create_resp = create_resp.clone();
            let add_resp = add_resp.clone();
            let requests = Arc::clone(&requests_srv);
            async move {
                requests.lock().unwrap().push(req.clone());
                match (req.method.as_str(), req.path_and_query.as_str()) {
                    ("POST", p) if p.starts_with("/playlists") => MockAction::Json(200, create_resp),
                    ("POST", p) if p.starts_with("/playlistItems") => MockAction::Json(200, add_resp),
                    ("DELETE", p) if p.starts_with("/playlistItems") => MockAction::Empty(204),
                    _ => MockAction::Empty(404),
                }
            }
        })
        .await;

        let client = YoutubeClient::with_config(
            session,
            YoutubeConfig::default().with_base_url(api_base),
            reqwest::Client::new(),
        );

        // Blank and >150 char titles rejected locally before any API call.
        assert!(matches!(
            client.create_playlist("   ").await,
            Err(YoutubeError::InvalidInput(_))
        ));
        let long_title = "a".repeat(151);
        assert!(matches!(
            client.create_playlist(&long_title).await,
            Err(YoutubeError::InvalidInput(_))
        ));

        let created = client.create_playlist("  Night Run  ").await.unwrap();
        let CreatePlaylistResult::Created(pl) = created else {
            panic!("expected direct Created result");
        };
        assert_eq!(pl.id, PlaylistId("PL_CREATED_999".into()));
        assert_eq!(pl.privacy, PlaylistPrivacy::Private);

        let added = client
            .add_video(&pl.id, &VideoId("K0HSD_i2DvA".into()))
            .await
            .unwrap();
        let AddVideoResult::Added(entry) = added else {
            panic!("expected direct Added result");
        };
        assert_eq!(entry.item_id, PlaylistItemId("PLI_CREATED_501".into()));

        let removed = client
            .remove_entry(&pl.id, &PlaylistItemId("PLI_OCCURRENCE_2_DUP".into()))
            .await
            .unwrap();
        assert_eq!(removed, RemoveEntryResult::Removed);

        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 3);
        let create_body: serde_json::Value = serde_json::from_str(&recorded[0].body).unwrap();
        assert_eq!(create_body["snippet"]["title"], "Night Run");
        assert_eq!(create_body["status"]["privacyStatus"], "private");

        let add_body: serde_json::Value = serde_json::from_str(&recorded[1].body).unwrap();
        assert_eq!(add_body["snippet"]["playlistId"], "PL_CREATED_999");
        assert_eq!(add_body["snippet"]["resourceId"]["videoId"], "K0HSD_i2DvA");

        assert!(recorded[2]
            .path_and_query
            .contains("id=PLI_OCCURRENCE_2_DUP"));

        api_srv.abort();
        oauth_srv.abort();
    }

    #[tokio::test]
    async fn readonly_scope_blocks_writes_before_network() {
        let (session, oauth_srv) = session_with_mock_oauth(OAuthScope::ReadOnly).await;
        let client = YoutubeClient::new(session);

        assert!(!client.can_write());
        assert_eq!(
            client.create_playlist("Drive").await.unwrap_err(),
            YoutubeError::ReadOnlyBuild
        );
        assert_eq!(
            client
                .add_video(&PlaylistId("PL1".into()), &VideoId("V1".into()))
                .await
                .unwrap_err(),
            YoutubeError::ReadOnlyBuild
        );
        assert_eq!(
            client
                .remove_entry(&PlaylistId("PL1".into()), &PlaylistItemId("I1".into()))
                .await
                .unwrap_err(),
            YoutubeError::ReadOnlyBuild
        );
        oauth_srv.abort();
    }

    #[tokio::test]
    async fn lost_add_video_response_reconciles_without_retrying_post() {
        let post_calls = Arc::new(AtomicUsize::new(0));
        let post_calls_srv = Arc::clone(&post_calls);
        let list_calls = Arc::new(AtomicUsize::new(0));
        let list_calls_srv = Arc::clone(&list_calls);

        let initial_list = include_str!("../fixtures/library/playlist_items_empty.json").to_owned();
        let after_insert_list = r#"{
            "items": [{
                "id": "PLI_SERVER_APPLIED_1",
                "snippet": {
                    "position": 0,
                    "title": "Around the World",
                    "videoOwnerChannelTitle": "Daft Punk",
                    "resourceId": { "videoId": "K0HSD_i2DvA" }
                },
                "status": { "privacyStatus": "public" }
            }]
        }"#
        .to_owned();

        let (session, oauth_srv) = session_with_mock_oauth(OAuthScope::ForceSsl).await;
        let (api_base, api_srv) = spawn_mock_api(move |req| {
            let post_calls = Arc::clone(&post_calls_srv);
            let list_calls = Arc::clone(&list_calls_srv);
            let initial_list = initial_list.clone();
            let after_insert_list = after_insert_list.clone();
            async move {
                match req.method.as_str() {
                    "GET" => {
                        let n = list_calls.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            MockAction::Json(200, initial_list)
                        } else {
                            MockAction::Json(200, after_insert_list)
                        }
                    }
                    "POST" => {
                        post_calls.fetch_add(1, Ordering::SeqCst);
                        // Simulate server applying the write, then dropping the response connection.
                        MockAction::DropConnectionAfterRead
                    }
                    _ => MockAction::Empty(404),
                }
            }
        })
        .await;

        let client = YoutubeClient::with_config(
            session,
            YoutubeConfig::default().with_base_url(api_base),
            reqwest::Client::new(),
        );
        let pl_id = PlaylistId("PL_DRIVE_001".into());

        // Populate initial complete snapshot first.
        assert!(client.all_playlist_entries(&pl_id).await.unwrap().is_empty());

        let result = client
            .add_video(&pl_id, &VideoId("K0HSD_i2DvA".into()))
            .await
            .unwrap();

        // POST was issued exactly once (never unsafely retried!), and reload confirmed the insert.
        assert_eq!(post_calls.load(Ordering::SeqCst), 1);
        assert_eq!(list_calls.load(Ordering::SeqCst), 2);
        match result {
            AddVideoResult::ReconciledAdded { entry, entries } => {
                assert_eq!(entry.item_id, PlaylistItemId("PLI_SERVER_APPLIED_1".into()));
                assert_eq!(entries.len(), 1);
            }
            other => panic!("expected ReconciledAdded, got {other:?}"),
        }

        api_srv.abort();
        oauth_srv.abort();
    }

    #[tokio::test]
    async fn lost_remove_entry_response_reconciles_absent_vs_still_present() {
        let delete_calls = Arc::new(AtomicUsize::new(0));
        let delete_calls_srv = Arc::clone(&delete_calls);
        let empty_list = include_str!("../fixtures/library/playlist_items_empty.json").to_owned();

        let (session, oauth_srv) = session_with_mock_oauth(OAuthScope::ForceSsl).await;
        let (api_base, api_srv) = spawn_mock_api(move |req| {
            let delete_calls = Arc::clone(&delete_calls_srv);
            let empty_list = empty_list.clone();
            async move {
                match req.method.as_str() {
                    "DELETE" => {
                        delete_calls.fetch_add(1, Ordering::SeqCst);
                        MockAction::DropConnectionAfterRead
                    }
                    "GET" => MockAction::Json(200, empty_list),
                    _ => MockAction::Empty(404),
                }
            }
        })
        .await;

        let client = YoutubeClient::with_config(
            session,
            YoutubeConfig::default().with_base_url(api_base),
            reqwest::Client::new(),
        );

        let res = client
            .remove_entry(
                &PlaylistId("PL_DRIVE_001".into()),
                &PlaylistItemId("PLI_OCCURRENCE_2_DUP".into()),
            )
            .await
            .unwrap();

        assert_eq!(delete_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            res,
            RemoveEntryResult::ReconciledRemoved { entries: vec![] }
        );

        api_srv.abort();
        oauth_srv.abort();
    }

    #[tokio::test]
    async fn edits_to_same_playlist_are_serialized() {
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let in_flight_srv = Arc::clone(&in_flight);
        let max_in_flight_srv = Arc::clone(&max_in_flight);
        let add_resp = include_str!("../fixtures/library/add_video_response.json").to_owned();

        let (session, oauth_srv) = session_with_mock_oauth(OAuthScope::ForceSsl).await;
        let (api_base, api_srv) = spawn_mock_api(move |_req| {
            let in_flight = Arc::clone(&in_flight_srv);
            let max_in_flight = Arc::clone(&max_in_flight_srv);
            let add_resp = add_resp.clone();
            async move {
                let current = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                max_in_flight.fetch_max(current, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(30)).await;
                in_flight.fetch_sub(1, Ordering::SeqCst);
                MockAction::Json(200, add_resp)
            }
        })
        .await;

        let client = Arc::new(YoutubeClient::with_config(
            session,
            YoutubeConfig::default().with_base_url(api_base),
            reqwest::Client::new(),
        ));
        let pl = PlaylistId("PL_SAME".into());

        let mut tasks = Vec::new();
        for i in 0..4 {
            let c = Arc::clone(&client);
            let p = pl.clone();
            tasks.push(tokio::spawn(async move {
                c.add_video(&p, &VideoId(format!("VID_{i}"))).await
            }));
        }
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        assert_eq!(max_in_flight.load(Ordering::SeqCst), 1);

        api_srv.abort();
        oauth_srv.abort();
    }

    #[tokio::test]
    async fn disconnect_cancels_a_write_waiting_for_the_playlist_lock() {
        let (session, oauth) = session_with_mock_oauth(OAuthScope::ForceSsl).await;
        let client = YoutubeClient::new(Arc::clone(&session));
        let playlist = PlaylistId("test-playlist".into());
        let video = VideoId("test-video".into());
        let _held = client.lock_playlist(&playlist).await;
        let write = client.add_video(&playlist, &video);
        tokio::pin!(write);
        tokio::select! {
            biased;
            _ = &mut write => panic!("edit ran before acquiring the playlist lock"),
            _ = std::future::ready(()) => {}
        }
        session.disconnect().await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(1), write).await.unwrap();
        assert_eq!(result.unwrap_err(), YoutubeError::Disconnected);
        oauth.abort();
    }

    #[tokio::test]
    async fn disconnect_during_inflight_read_aborts_and_invalidates() {
        let read_started = Arc::new(Notify::new());
        let read_started_srv = Arc::clone(&read_started);
        let (session, oauth_srv) = session_with_mock_oauth(OAuthScope::ForceSsl).await;

        let (api_base, api_srv) = spawn_mock_api(move |_req| {
            let read_started = Arc::clone(&read_started_srv);
            async move {
                read_started.notify_one();
                MockAction::HangUntil(Duration::from_secs(5))
            }
        })
        .await;

        let client = YoutubeClient::with_config(
            Arc::clone(&session),
            YoutubeConfig::default().with_base_url(api_base),
            reqwest::Client::new(),
        );

        let read_task = tokio::spawn(async move { client.my_playlists(None).await });
        read_started.notified().await;
        session.disconnect().await.unwrap();

        let err = read_task.await.unwrap().unwrap_err();
        assert_eq!(err, YoutubeError::Disconnected);

        api_srv.abort();
        oauth_srv.abort();
    }

    #[tokio::test]
    async fn maps_quota_exceeded_and_refreshes_on_401() {
        let quota_json = include_str!("../fixtures/library/error_quota_exceeded.json").to_owned();
        let unauth_json = include_str!("../fixtures/library/error_unauthorized.json").to_owned();
        let page2_json = include_str!("../fixtures/library/playlists_page2.json").to_owned();

        let refresh_count = Arc::new(AtomicUsize::new(0));
        let refresh_count_srv = Arc::clone(&refresh_count);
        let (oauth_base, oauth_srv) = spawn_mock_api(move |_req| {
            let n = refresh_count_srv.fetch_add(1, Ordering::SeqCst);
            let tok = format!(
                "{{\"access_token\":\"tok-{n}\",\"expires_in\":3600,\"token_type\":\"Bearer\"}}"
            );
            async move { MockAction::Json(200, tok) }
        })
        .await;

        let token_ep = format!("{oauth_base}/token");
        let revoke_ep = format!("{oauth_base}/revoke");
        let session = connected_session(Some(&token_ep), Some(&revoke_ep), OAuthScope::ForceSsl).await;

        let call_n = Arc::new(AtomicUsize::new(0));
        let call_n_srv = Arc::clone(&call_n);
        let (api_base, api_srv) = spawn_mock_api(move |_req| {
            let n = call_n_srv.fetch_add(1, Ordering::SeqCst);
            let quota_json = quota_json.clone();
            let unauth_json = unauth_json.clone();
            let page2_json = page2_json.clone();
            async move {
                match n {
                    0 => MockAction::Json(401, unauth_json),
                    1 => MockAction::Json(200, page2_json),
                    _ => MockAction::Json(403, quota_json),
                }
            }
        })
        .await;

        let client = YoutubeClient::with_config(
            session,
            YoutubeConfig::default().with_base_url(api_base),
            reqwest::Client::new(),
        );

        // First call receives 401, refreshes once, and succeeds on retry.
        let page = client.my_playlists(None).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(refresh_count.load(Ordering::SeqCst), 2);

        // Next call receives 403 quotaExceeded -> mapped to YoutubeError::QuotaExceeded.
        let err = client.my_playlists(None).await.unwrap_err();
        assert_eq!(err, YoutubeError::QuotaExceeded);

        api_srv.abort();
        oauth_srv.abort();
    }

    #[tokio::test]
    async fn lost_create_playlist_and_unconfirmed_remove_and_page_cycle_handled_safely() {
        let playlists_before = include_str!("../fixtures/library/playlists_page2.json").to_owned();
        let playlists_after = r#"{
            "items": [
                {
                    "id": "LL",
                    "snippet": { "title": "Liked videos", "channelTitle": "Test Listener" },
                    "status": { "privacyStatus": "private" },
                    "contentDetails": { "itemCount": 12 }
                },
                {
                    "id": "PL_CREATED_RECONCILED",
                    "snippet": { "title": "Night Run", "channelTitle": "Test Listener" },
                    "status": { "privacyStatus": "private" },
                    "contentDetails": { "itemCount": 0 }
                }
            ]
        }"#
        .to_owned();
        let items_still_present =
            include_str!("../fixtures/library/playlist_items_page2.json").to_owned();

        let post_calls = Arc::new(AtomicUsize::new(0));
        let post_calls_srv = Arc::clone(&post_calls);
        let delete_calls = Arc::new(AtomicUsize::new(0));
        let delete_calls_srv = Arc::clone(&delete_calls);
        let get_playlists_calls = Arc::new(AtomicUsize::new(0));
        let get_playlists_calls_srv = Arc::clone(&get_playlists_calls);

        let (session, oauth_srv) = session_with_mock_oauth(OAuthScope::ForceSsl).await;
        let (api_base, api_srv) = spawn_mock_api(move |req| {
            let playlists_before = playlists_before.clone();
            let playlists_after = playlists_after.clone();
            let items_still_present = items_still_present.clone();
            let post_calls = Arc::clone(&post_calls_srv);
            let delete_calls = Arc::clone(&delete_calls_srv);
            let get_playlists_calls = Arc::clone(&get_playlists_calls_srv);
            async move {
                match (req.method.as_str(), req.path_and_query.as_str()) {
                    ("GET", p) if p.starts_with("/playlists") => {
                        let n = get_playlists_calls.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            MockAction::Json(200, playlists_before)
                        } else {
                            MockAction::Json(200, playlists_after)
                        }
                    }
                    ("POST", p) if p.starts_with("/playlists") => {
                        post_calls.fetch_add(1, Ordering::SeqCst);
                        MockAction::Empty(504)
                    }
                    ("DELETE", p) if p.starts_with("/playlistItems") => {
                        delete_calls.fetch_add(1, Ordering::SeqCst);
                        MockAction::Empty(504)
                    }
                    ("GET", p) if p.starts_with("/playlistItems") => {
                        MockAction::Json(200, items_still_present)
                    }
                    _ => MockAction::Empty(404),
                }
            }
        })
        .await;

        let client = YoutubeClient::with_config(
            session,
            YoutubeConfig::default().with_base_url(api_base),
            reqwest::Client::new(),
        );

        // Seed playlists cache first.
        assert_eq!(client.all_my_playlists().await.unwrap().len(), 1);

        // 504 on create_playlist reconciles via reload without retrying POST.
        let created = client.create_playlist("Night Run").await.unwrap();
        assert_eq!(post_calls.load(Ordering::SeqCst), 1);
        match created {
            CreatePlaylistResult::ReconciledCreated { playlist, playlists } => {
                assert_eq!(playlist.id, PlaylistId("PL_CREATED_RECONCILED".into()));
                assert_eq!(playlists.len(), 2);
            }
            other => panic!("expected ReconciledCreated, got {other:?}"),
        }

        // 504 on remove_entry where item is still present returns Unconfirmed without retrying DELETE.
        let removed = client
            .remove_entry(
                &PlaylistId("PL_DRIVE_001".into()),
                &PlaylistItemId("PLI_OCCURRENCE_4_DELETED".into()),
            )
            .await
            .unwrap();
        assert_eq!(delete_calls.load(Ordering::SeqCst), 1);
        match removed {
            RemoveEntryResult::Unconfirmed { entries } => {
                assert_eq!(entries.len(), 1);
                assert_eq!(
                    entries[0].item_id,
                    PlaylistItemId("PLI_OCCURRENCE_4_DELETED".into())
                );
            }
            other => panic!("expected Unconfirmed, got {other:?}"),
        }

        api_srv.abort();
        oauth_srv.abort();
    }

    #[tokio::test]
    async fn duplicate_page_token_stops_pagination_with_error() {
        let looping_page = include_str!("../fixtures/library/playlists_page1.json").to_owned();
        let (session, oauth_srv) = session_with_mock_oauth(OAuthScope::ForceSsl).await;
        let (api_base, api_srv) = spawn_mock_api(move |_req| {
            let body = looping_page.clone();
            async move { MockAction::Json(200, body) }
        })
        .await;

        let client = YoutubeClient::with_config(
            session,
            YoutubeConfig::default().with_base_url(api_base),
            reqwest::Client::new(),
        );
        let err = client.all_my_playlists().await.unwrap_err();
        assert!(matches!(err, YoutubeError::UnreadableResponse(_)));

        api_srv.abort();
        oauth_srv.abort();
    }
}
