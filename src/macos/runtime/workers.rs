use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use tokio::runtime::{Builder as RuntimeBuilder, Runtime};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use crate::app::{
    self, AccountGeneration, CatalogErrorKind, CatalogGeneration, CreatePlaylistError,
    HomeGeneration, Message, MutationId, PlaylistLoadError, PlaylistMutationError,
    PlaylistViewGeneration, SearchErrorKind,
    SearchGeneration,
};
use crate::catalog::{self, CatalogError};
use crate::auth::{
    AuthError, CredentialStore, FileCredentialStore, MemoryCredentialStore, OAuthClientConfig,
    Session,
};
use crate::control::{self, AddError, AddFn};
use crate::macos::runtime::oauth_config::default_google_sign_in_path;
use crate::model::{CatalogRequest, Credit, Page, PlaylistId, PlaylistItemId, Song, VideoId};
use crate::my_mix::MixClient;
use crate::song_search::{SearchError, SongSearchClient};
use crate::youtube::{
    self, AddVideoResult, CreatePlaylistResult, PlaylistEntryAvailability, RemoveEntryResult,
    YoutubeClient, YoutubeError,
};

#[derive(Debug, Clone, PartialEq)]
pub enum RuntimeEvent {
    AppMessage(Message),
    StartupRestoreReady { channel_name: Option<String> },
    StartupRestoreAuthExpired,
}

#[derive(Clone)]
pub struct AccountClients {
    pub session: Arc<Session>,
    pub youtube: YoutubeClient,
}

pub struct WorkerPool {
    rt: Runtime,
    search_client: SongSearchClient,
    mix_client: MixClient,
    account_clients: Arc<StdMutex<Option<AccountClients>>>,
    latest_search_gen: Arc<AtomicU64>,
    latest_account_gen: Arc<AtomicU64>,
    search_task: StdMutex<Option<AbortHandle>>,
    signin_cancel: StdMutex<Option<(AccountGeneration, watch::Sender<bool>)>>,
    dispatch: Arc<dyn Fn(RuntimeEvent) + Send + Sync>,
}

impl WorkerPool {
    pub fn new(dispatch: Arc<dyn Fn(RuntimeEvent) + Send + Sync>) -> Result<Self, String> {
        let search_client =
            SongSearchClient::new().map_err(|err| format!("failed to create search client: {err}"))?;
        let mix_client =
            MixClient::new().map_err(|err| format!("failed to create mix client: {err}"))?;
        let rt = RuntimeBuilder::new_multi_thread()
            .worker_threads(2)
            .thread_name("yt-rust-worker")
            .enable_all()
            .build()
            .map_err(|err| format!("failed to build tokio runtime: {err}"))?;

        Ok(Self {
            rt,
            search_client,
            mix_client,
            account_clients: Arc::new(StdMutex::new(None)),
            latest_search_gen: Arc::new(AtomicU64::new(0)),
            latest_account_gen: Arc::new(AtomicU64::new(0)),
            search_task: StdMutex::new(None),
            signin_cancel: StdMutex::new(None),
            dispatch,
        })
    }

    pub fn with_search_client(mut self, client: SongSearchClient) -> Self {
        self.search_client = client;
        self
    }

    pub fn set_oauth_config(&self, config: OAuthClientConfig) {
        let store: Arc<dyn CredentialStore> = match default_google_sign_in_path() {
            Some(path) => Arc::new(FileCredentialStore::new(path)),
            None => Arc::new(MemoryCredentialStore::new()),
        };
        let session = Arc::new(Session::with_store(config, store));
        let youtube = YoutubeClient::new(Arc::clone(&session));
        self.set_account_clients(Some(AccountClients { session, youtube }));
    }

    pub fn set_account_clients(&self, clients: Option<AccountClients>) {
        *self
            .account_clients
            .lock()
            .expect("account_clients lock poisoned") = clients;
    }

    pub fn has_account_clients(&self) -> bool {
        self.account_clients
            .lock()
            .expect("account_clients lock poisoned")
            .is_some()
    }

    pub fn clone_session(&self) -> Option<Arc<Session>> {
        self.account_clients
            .lock()
            .expect("account_clients lock poisoned")
            .as_ref()
            .map(|clients| Arc::clone(&clients.session))
    }

    pub fn sync_generations(&self, search_gen: SearchGeneration, account_gen: AccountGeneration) {
        let prev_search = self.latest_search_gen.swap(search_gen.0, Ordering::SeqCst);
        if prev_search != search_gen.0 {
            if let Some(abort) = self
                .search_task
                .lock()
                .expect("search_task lock poisoned")
                .take()
            {
                abort.abort();
            }
        }

        let prev_account = self.latest_account_gen.swap(account_gen.0, Ordering::SeqCst);
        if prev_account != account_gen.0 {
            let active = self
                .signin_cancel
                .lock()
                .expect("signin_cancel lock poisoned")
                .take();
            if let Some((gen_id, tx)) = active {
                if gen_id.0 != account_gen.0 {
                    let _ = tx.send(true);
                } else {
                    *self
                        .signin_cancel
                        .lock()
                        .expect("signin_cancel lock poisoned") = Some((gen_id, tx));
                }
            }
        }
    }

    pub fn spawn_startup_auth_restore(&self) {
        let Some(clients) = self.clone_account_clients() else {
            return;
        };
        let latest_account_gen = Arc::clone(&self.latest_account_gen);
        let dispatch = Arc::clone(&self.dispatch);

        self.rt.spawn(async move {
            match clients.session.has_stored_credential().await {
                Ok(true) => {}
                Ok(false) | Err(_) => return,
            }
            if latest_account_gen.load(Ordering::SeqCst) != 0 {
                return;
            }
            let outcome = match clients.youtube.channel_title().await {
                Ok(channel_name) => Some(RuntimeEvent::StartupRestoreReady { channel_name }),
                Err(YoutubeError::Disconnected | YoutubeError::Auth(AuthError::Disconnected)) => {
                    None
                }
                Err(YoutubeError::Auth(AuthError::ReauthRequired | AuthError::SignedOut)) => {
                    Some(RuntimeEvent::StartupRestoreAuthExpired)
                }
                Err(_) => Some(RuntimeEvent::StartupRestoreReady { channel_name: None }),
            };
            if latest_account_gen.load(Ordering::SeqCst) != 0 {
                return;
            }
            if let Some(ev) = outcome {
                dispatch(ev);
            }
        });
    }

    pub fn fetch_search_first_page(&self, generation: SearchGeneration, query: String) {
        if self.latest_search_gen.load(Ordering::SeqCst) != generation.0 {
            return;
        }
        let client = self.search_client.clone();
        let latest_gen = Arc::clone(&self.latest_search_gen);
        let dispatch = Arc::clone(&self.dispatch);

        let handle = self.rt.spawn(async move {
            let res = client.search_songs(&query).await;
            if latest_gen.load(Ordering::SeqCst) != generation.0 {
                return;
            }
            let msg = match res {
                Ok(page) => Message::SearchFirstPageLoaded { generation, page },
                Err(err) => Message::SearchFirstPageFailed {
                    generation,
                    kind: map_search_error(&err),
                },
            };
            dispatch(RuntimeEvent::AppMessage(msg));
        });

        self.replace_search_task(handle.abort_handle());
    }

    pub fn fetch_search_continuation(&self, generation: SearchGeneration, token: String) {
        if self.latest_search_gen.load(Ordering::SeqCst) != generation.0 {
            return;
        }
        let client = self.search_client.clone();
        let latest_gen = Arc::clone(&self.latest_search_gen);
        let dispatch = Arc::clone(&self.dispatch);

        let handle = self.rt.spawn(async move {
            let res = client.more_songs(&token).await;
            if latest_gen.load(Ordering::SeqCst) != generation.0 {
                return;
            }
            let msg = match res {
                Ok(page) => Message::SearchContinuationLoaded {
                    generation,
                    requested_token: token,
                    page,
                },
                Err(_) => Message::SearchContinuationFailed {
                    generation,
                    requested_token: token,
                },
            };
            dispatch(RuntimeEvent::AppMessage(msg));
        });

        self.replace_search_task(handle.abort_handle());
    }

    pub fn fetch_search_matches(&self, generation: SearchGeneration, query: String) {
        let client = self.search_client.clone();
        let latest_gen = Arc::clone(&self.latest_search_gen);
        let dispatch = Arc::clone(&self.dispatch);
        self.rt.spawn(async move {
            let res = catalog::search_matches(&client, &query).await;
            if latest_gen.load(Ordering::SeqCst) != generation.0 {
                return;
            }
            match res {
                Ok(matches) => {
                    dispatch(RuntimeEvent::AppMessage(Message::SearchMatchesLoaded { generation, matches }));
                }
                Err(err) => eprintln!("artist and album matches failed: {err}"),
            }
        });
    }

    pub fn fetch_catalog(&self, generation: CatalogGeneration, request: CatalogRequest) {
        let client = self.search_client.clone();
        let dispatch = Arc::clone(&self.dispatch);
        self.rt.spawn(async move {
            let msg = match catalog::load_page(&client, &request).await {
                Ok(page) => Message::CatalogLoaded { generation, page },
                Err(err) => Message::CatalogFailed { generation, kind: map_catalog_error(&err) },
            };
            dispatch(RuntimeEvent::AppMessage(msg));
        });
    }

    pub fn fetch_home(&self, generation: HomeGeneration) {
        let client = self.search_client.clone();
        let dispatch = Arc::clone(&self.dispatch);
        self.rt.spawn(async move {
            let msg = match client.explore().await {
                Ok(feed) => Message::HomeLoaded { generation, feed },
                Err(err) => Message::HomeFailed {
                    generation,
                    kind: map_search_error(&err),
                },
            };
            dispatch(RuntimeEvent::AppMessage(msg));
        });
    }

    pub fn fetch_for_you(&self, generation: AccountGeneration) {
        let dispatch = Arc::clone(&self.dispatch);
        let Some(clients) = self.clone_account_clients() else {
            dispatch(RuntimeEvent::AppMessage(Message::ForYouUnavailable { generation }));
            return;
        };
        let client = self.mix_client.clone();
        self.rt.spawn(async move {
            let songs = match clients.session.access_token().await {
                Ok(token) => client.my_mix(token.as_str()).await.map_err(|err| err.to_string()),
                Err(err) => Err(err.to_string()),
            };
            let msg = match songs {
                Ok(songs) => Message::ForYouLoaded { generation, songs },
                Err(err) => {
                    eprintln!("yt-rust: Quick picks unavailable: {err}");
                    Message::ForYouUnavailable { generation }
                }
            };
            dispatch(RuntimeEvent::AppMessage(msg));
        });
    }

    pub fn start_browser_sign_in(&self, generation: AccountGeneration) {
        let Some(clients) = self.clone_account_clients() else {
            (self.dispatch)(RuntimeEvent::AppMessage(Message::SignInFailed {
                generation,
                message: "This build has no Google OAuth credentials. Add them to connect an account.".to_string(),
            }));
            return;
        };

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        {
            let mut guard = self
                .signin_cancel
                .lock()
                .expect("signin_cancel lock poisoned");
            if let Some((_, prev_tx)) = guard.take() {
                let _ = prev_tx.send(true);
            }
            *guard = Some((generation, cancel_tx));
        }

        let latest_account_gen = Arc::clone(&self.latest_account_gen);
        let dispatch = Arc::clone(&self.dispatch);

        self.rt.spawn(async move {
            let pending = tokio::select! {
                biased;
                _ = wait_cancel(&mut cancel_rx) => return,
                res = clients.session.start_sign_in() => match res {
                    Ok(p) => p,
                    Err(err) => {
                        emit_signin_error(generation, err, &latest_account_gen, &dispatch);
                        return;
                    }
                }
            };

            let cancel_handle = pending.cancellation_handle();
            if *cancel_rx.borrow() || latest_account_gen.load(Ordering::SeqCst) != generation.0 {
                cancel_handle.cancel();
                return;
            }

            let complete_res = tokio::select! {
                biased;
                _ = wait_cancel(&mut cancel_rx) => {
                    cancel_handle.cancel();
                    return;
                }
                res = pending.complete() => res,
            };

            if *cancel_rx.borrow() || latest_account_gen.load(Ordering::SeqCst) != generation.0 {
                return;
            }

            match complete_res {
                Ok(_token) => {
                    let channel_res = tokio::select! {
                        biased;
                        _ = wait_cancel(&mut cancel_rx) => return,
                        res = clients.youtube.channel_title() => res,
                    };
                    if *cancel_rx.borrow()
                        || latest_account_gen.load(Ordering::SeqCst) != generation.0
                    {
                        return;
                    }
                    match channel_res {
                        Ok(channel_name) => {
                            dispatch(RuntimeEvent::AppMessage(Message::SignInCompleted {
                                generation,
                                channel_name,
                            }));
                        }
                        Err(
                            YoutubeError::Disconnected | YoutubeError::Auth(AuthError::Disconnected),
                        ) => {}
                        Err(YoutubeError::Auth(err)) => {
                            emit_signin_error(generation, err, &latest_account_gen, &dispatch);
                        }
                        Err(YoutubeError::QuotaExceeded) => {
                            dispatch(RuntimeEvent::AppMessage(Message::SignInCompleted {
                                generation,
                                channel_name: None,
                            }));
                            dispatch(RuntimeEvent::AppMessage(Message::QuotaExceeded {
                                generation,
                            }));
                        }
                        Err(_) => {
                            dispatch(RuntimeEvent::AppMessage(Message::SignInCompleted {
                                generation,
                                channel_name: None,
                            }));
                        }
                    }
                }
                Err(err) => emit_signin_error(generation, err, &latest_account_gen, &dispatch),
            }
        });
    }

    pub fn cancel_browser_sign_in(&self, generation: AccountGeneration) {
        let mut guard = self
            .signin_cancel
            .lock()
            .expect("signin_cancel lock poisoned");
        if matches!(&*guard, Some((g, _)) if *g == generation) {
            if let Some((_, tx)) = guard.take() {
                let _ = tx.send(true);
            }
        }
    }

    pub fn revoke_and_clear_account(&self) {
        if let Some((_, tx)) = self
            .signin_cancel
            .lock()
            .expect("signin_cancel lock poisoned")
            .take()
        {
            let _ = tx.send(true);
        }

        let Some(clients) = self.clone_account_clients() else {
            return;
        };
        clients.youtube.clear_cached_state();
        self.rt.spawn(async move {
            let _ = clients.session.disconnect().await;
        });
    }

    pub fn fetch_playlists_page(&self, generation: AccountGeneration, page_token: Option<String>) {
        if self.latest_account_gen.load(Ordering::SeqCst) != generation.0 {
            return;
        }
        let Some(clients) = self.clone_account_clients() else {
            (self.dispatch)(RuntimeEvent::AppMessage(Message::PlaylistsLoadFailed {
                generation,
            }));
            return;
        };
        let latest_account_gen = Arc::clone(&self.latest_account_gen);
        let dispatch = Arc::clone(&self.dispatch);

        self.rt.spawn(async move {
            let res = clients.youtube.my_playlists(page_token.as_deref()).await;
            if latest_account_gen.load(Ordering::SeqCst) != generation.0 {
                return;
            }
            match res {
                Ok(page) => {
                    dispatch(RuntimeEvent::AppMessage(Message::PlaylistsPageLoaded {
                        generation,
                        page: to_app_playlists_page(page),
                    }));
                }
                Err(YoutubeError::Disconnected | YoutubeError::Auth(AuthError::Disconnected)) => {}
                Err(
                    YoutubeError::Auth(AuthError::ReauthRequired | AuthError::SignedOut)
                    | YoutubeError::InsufficientScope,
                ) => {
                    dispatch(RuntimeEvent::AppMessage(Message::AuthExpired {
                        generation,
                    }));
                }
                Err(YoutubeError::QuotaExceeded) => {
                    dispatch(RuntimeEvent::AppMessage(Message::PlaylistsLoadFailed {
                        generation,
                    }));
                    dispatch(RuntimeEvent::AppMessage(Message::QuotaExceeded {
                        generation,
                    }));
                }
                Err(_) => {
                    dispatch(RuntimeEvent::AppMessage(Message::PlaylistsLoadFailed {
                        generation,
                    }));
                }
            }
        });
    }

    pub fn fetch_playlist_entries(
        &self,
        account_gen: AccountGeneration,
        view_gen: PlaylistViewGeneration,
        playlist_id: PlaylistId,
        page_token: Option<String>,
        min_items: usize,
    ) {
        if self.latest_account_gen.load(Ordering::SeqCst) != account_gen.0 {
            return;
        }
        let Some(clients) = self.clone_account_clients() else {
            let msg = match page_token {
                None => Message::PlaylistEntriesFailed {
                    account_gen,
                    view_gen,
                    playlist_id,
                    error: PlaylistLoadError::AuthExpired,
                },
                Some(requested_token) => Message::PlaylistContinuationFailed {
                    account_gen,
                    view_gen,
                    playlist_id,
                    requested_token,
                },
            };
            (self.dispatch)(RuntimeEvent::AppMessage(msg));
            return;
        };

        let latest_account_gen = Arc::clone(&self.latest_account_gen);
        let dispatch = Arc::clone(&self.dispatch);

        self.rt.spawn(async move {
            let res = match page_token.as_deref() {
                None => {
                    clients
                        .youtube
                        .playlist_entries_prefix(&playlist_id, min_items)
                        .await
                }
                Some(token) => {
                    clients
                        .youtube
                        .playlist_entries(&playlist_id, Some(token))
                        .await
                }
            };
            if latest_account_gen.load(Ordering::SeqCst) != account_gen.0 {
                return;
            }
            match page_token {
                None => match res {
                    Ok(page) => {
                        dispatch(RuntimeEvent::AppMessage(Message::PlaylistEntriesLoaded {
                            account_gen,
                            view_gen,
                            playlist_id,
                            page: to_app_entries_page(page),
                        }));
                    }
                    Err(err) => {
                        if let Some(error) = map_playlist_load_error(err) {
                            dispatch(RuntimeEvent::AppMessage(Message::PlaylistEntriesFailed {
                                account_gen,
                                view_gen,
                                playlist_id,
                                error,
                            }));
                        }
                    }
                },
                Some(requested_token) => match res {
                    Ok(page) => {
                        dispatch(RuntimeEvent::AppMessage(
                            Message::PlaylistContinuationLoaded {
                                account_gen,
                                view_gen,
                                playlist_id,
                                requested_token,
                                page: to_app_entries_page(page),
                            },
                        ));
                    }
                    Err(err) => match map_playlist_load_error(err) {
                        None => {}
                        Some(PlaylistLoadError::AuthExpired) => {
                            dispatch(RuntimeEvent::AppMessage(Message::AuthExpired {
                                generation: account_gen,
                            }));
                        }
                        Some(PlaylistLoadError::QuotaExceeded) => {
                            dispatch(RuntimeEvent::AppMessage(
                                Message::PlaylistContinuationFailed {
                                    account_gen,
                                    view_gen,
                                    playlist_id,
                                    requested_token,
                                },
                            ));
                            dispatch(RuntimeEvent::AppMessage(Message::QuotaExceeded {
                                generation: account_gen,
                            }));
                        }
                        Some(_) => {
                            dispatch(RuntimeEvent::AppMessage(
                                Message::PlaylistContinuationFailed {
                                    account_gen,
                                    view_gen,
                                    playlist_id,
                                    requested_token,
                                },
                            ));
                        }
                    },
                },
            }
        });
    }

    pub fn create_playlist(&self, account_gen: AccountGeneration, title: String) {
        if self.latest_account_gen.load(Ordering::SeqCst) != account_gen.0 {
            return;
        }
        let Some(clients) = self.clone_account_clients() else {
            (self.dispatch)(RuntimeEvent::AppMessage(Message::CreatePlaylistFailed {
                account_gen,
                error: CreatePlaylistError::AuthExpired,
            }));
            return;
        };

        let latest_account_gen = Arc::clone(&self.latest_account_gen);
        let dispatch = Arc::clone(&self.dispatch);

        self.rt.spawn(async move {
            let res = clients.youtube.create_playlist(&title).await;
            if latest_account_gen.load(Ordering::SeqCst) != account_gen.0 {
                return;
            }
            match res {
                Ok(
                    CreatePlaylistResult::Created(playlist)
                    | CreatePlaylistResult::ReconciledCreated { playlist, .. },
                ) => {
                    dispatch(RuntimeEvent::AppMessage(Message::CreatePlaylistSucceeded {
                        account_gen,
                        playlist: to_app_playlist_summary(playlist),
                    }));
                }
                Ok(CreatePlaylistResult::Unconfirmed { .. }) => {
                    dispatch(RuntimeEvent::AppMessage(Message::CreatePlaylistFailed {
                        account_gen,
                        error: CreatePlaylistError::Other(
                            "Couldn't confirm if YouTube created the playlist. Check your playlists before trying again."
                                .to_string(),
                        ),
                    }));
                }
                Err(err) => {
                    if let Some(error) = map_create_playlist_error(err) {
                        dispatch(RuntimeEvent::AppMessage(Message::CreatePlaylistFailed {
                            account_gen,
                            error,
                        }));
                    }
                }
            }
        });
    }

    pub fn add_videos_to_playlist(
        &self,
        account_gen: AccountGeneration,
        mutation_id: MutationId,
        playlist_id: PlaylistId,
        video_ids: Vec<VideoId>,
    ) {
        if self.latest_account_gen.load(Ordering::SeqCst) != account_gen.0 {
            return;
        }
        let Some(clients) = self.clone_account_clients() else {
            (self.dispatch)(RuntimeEvent::AppMessage(Message::PlaylistMutationFailed {
                account_gen,
                mutation_id,
                playlist_id,
                error: PlaylistMutationError::AuthExpired,
            }));
            return;
        };

        let latest_account_gen = Arc::clone(&self.latest_account_gen);
        let dispatch = Arc::clone(&self.dispatch);

        self.rt.spawn(async move {
            let mut added_entries = Vec::with_capacity(video_ids.len());
            for video_id in &video_ids {
                if latest_account_gen.load(Ordering::SeqCst) != account_gen.0 {
                    return;
                }
                match clients.youtube.add_video(&playlist_id, video_id).await {
                    Ok(
                        AddVideoResult::Added(entry)
                        | AddVideoResult::ReconciledAdded { entry, .. },
                    ) => {
                        added_entries.push(to_app_playlist_entry(entry));
                    }
                    Ok(AddVideoResult::Unconfirmed { .. }) => {
                        if latest_account_gen.load(Ordering::SeqCst) == account_gen.0 {
                            dispatch(RuntimeEvent::AppMessage(Message::PlaylistMutationFailed {
                                account_gen,
                                mutation_id,
                                playlist_id,
                                error: PlaylistMutationError::TimeoutAfterSubmit,
                            }));
                        }
                        return;
                    }
                    Err(err) => {
                        if latest_account_gen.load(Ordering::SeqCst) != account_gen.0 {
                            return;
                        }
                        if !added_entries.is_empty() {
                            dispatch(RuntimeEvent::AppMessage(Message::PlaylistChanged {
                                account_gen,
                                playlist_id: playlist_id.clone(),
                            }));
                        }
                        if let Some(error) = map_mutation_error(err) {
                            dispatch(RuntimeEvent::AppMessage(Message::PlaylistMutationFailed {
                                account_gen,
                                mutation_id,
                                playlist_id,
                                error,
                            }));
                        }
                        return;
                    }
                }
            }
            if latest_account_gen.load(Ordering::SeqCst) == account_gen.0 {
                dispatch(RuntimeEvent::AppMessage(
                    Message::PlaylistMutationSucceeded {
                        added_entries,
                        account_gen,
                        mutation_id,
                        playlist_id,
                    },
                ));
            }
        });
    }

    pub fn remove_playlist_items(
        &self,
        account_gen: AccountGeneration,
        mutation_id: MutationId,
        playlist_id: PlaylistId,
        item_ids: Vec<PlaylistItemId>,
    ) {
        if self.latest_account_gen.load(Ordering::SeqCst) != account_gen.0 {
            return;
        }
        let Some(clients) = self.clone_account_clients() else {
            (self.dispatch)(RuntimeEvent::AppMessage(Message::PlaylistMutationFailed {
                account_gen,
                mutation_id,
                playlist_id,
                error: PlaylistMutationError::AuthExpired,
            }));
            return;
        };

        let latest_account_gen = Arc::clone(&self.latest_account_gen);
        let dispatch = Arc::clone(&self.dispatch);

        self.rt.spawn(async move {
            for (i, item_id) in item_ids.iter().enumerate() {
                if latest_account_gen.load(Ordering::SeqCst) != account_gen.0 {
                    return;
                }
                match clients.youtube.remove_entry(&playlist_id, item_id).await {
                    Ok(
                        RemoveEntryResult::Removed | RemoveEntryResult::ReconciledRemoved { .. },
                    ) => {}
                    Ok(RemoveEntryResult::Unconfirmed { .. }) => {
                        if latest_account_gen.load(Ordering::SeqCst) == account_gen.0 {
                            dispatch(RuntimeEvent::AppMessage(Message::PlaylistMutationFailed {
                                account_gen,
                                mutation_id,
                                playlist_id,
                                error: PlaylistMutationError::TimeoutAfterSubmit,
                            }));
                        }
                        return;
                    }
                    Err(err) => {
                        if latest_account_gen.load(Ordering::SeqCst) != account_gen.0 {
                            return;
                        }
                        if i != 0 {
                            dispatch(RuntimeEvent::AppMessage(Message::PlaylistChanged {
                                account_gen,
                                playlist_id: playlist_id.clone(),
                            }));
                        }
                        if let Some(error) = map_mutation_error(err) {
                            dispatch(RuntimeEvent::AppMessage(Message::PlaylistMutationFailed {
                                account_gen,
                                mutation_id,
                                playlist_id,
                                error,
                            }));
                        }
                        return;
                    }
                }
            }
            if latest_account_gen.load(Ordering::SeqCst) == account_gen.0 {
                dispatch(RuntimeEvent::AppMessage(
                    Message::PlaylistMutationSucceeded {
                        added_entries: vec![],
                        account_gen,
                        mutation_id,
                        playlist_id,
                    },
                ));
            }
        });
    }

    /// Serves the control socket on this pool's runtime. Adds use whatever account is connected
    /// when the request arrives.
    pub fn spawn_control_server(
        &self,
        listener: std::os::unix::net::UnixListener,
        snapshot: Arc<StdMutex<control::Snapshot>>,
    ) {
        let account_clients = Arc::clone(&self.account_clients);
        let dispatch = Arc::clone(&self.dispatch);
        let latest_account_gen = Arc::clone(&self.latest_account_gen);
        let add: AddFn = Arc::new(move |playlist_id, video_id| {
            let account_gen = AccountGeneration(latest_account_gen.load(Ordering::SeqCst));
            let clients = account_clients
                .lock()
                .expect("account_clients lock poisoned")
                .clone();
            let dispatch = Arc::clone(&dispatch);
            Box::pin(async move {
                let Some(clients) = clients else {
                    return Err(AddError::SignedOut);
                };
                match clients.youtube.add_video(&playlist_id, &video_id).await {
                    Ok(AddVideoResult::Added(_) | AddVideoResult::ReconciledAdded { .. }) => {
                        dispatch(RuntimeEvent::AppMessage(Message::PlaylistChanged {
                            account_gen,
                            playlist_id,
                        }));
                        Ok(())
                    }
                    Ok(AddVideoResult::Unconfirmed { .. }) => {
                        dispatch(RuntimeEvent::AppMessage(Message::PlaylistChanged {
                            account_gen,
                            playlist_id,
                        }));
                        Err(AddError::Unconfirmed)
                    }
                    Err(err) => Err(match map_mutation_error(err) {
                        None => AddError::SignedOut,
                        Some(PlaylistMutationError::AuthExpired) => AddError::AuthExpired,
                        Some(PlaylistMutationError::QuotaExceeded) => AddError::QuotaExceeded,
                        Some(PlaylistMutationError::TimeoutAfterSubmit) => AddError::Unconfirmed,
                        Some(PlaylistMutationError::Network) => AddError::Network,
                        Some(PlaylistMutationError::Other(message)) => AddError::Other(message),
                    }),
                }
            })
        });
        self.rt.spawn(control::serve(listener, snapshot, add));
    }

    pub fn shutdown(&self) {
        if let Some(abort) = self
            .search_task
            .lock()
            .expect("search_task lock poisoned")
            .take()
        {
            abort.abort();
        }
        if let Some((_, tx)) = self
            .signin_cancel
            .lock()
            .expect("signin_cancel lock poisoned")
            .take()
        {
            let _ = tx.send(true);
        }
    }

    fn clone_account_clients(&self) -> Option<AccountClients> {
        self.account_clients
            .lock()
            .expect("account_clients lock poisoned")
            .clone()
    }

    fn replace_search_task(&self, handle: AbortHandle) {
        let mut guard = self.search_task.lock().expect("search_task lock poisoned");
        if let Some(prev) = guard.replace(handle) {
            prev.abort();
        }
    }
}

async fn wait_cancel(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow_and_update() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

fn emit_signin_error(
    generation: AccountGeneration,
    err: AuthError,
    latest_account_gen: &AtomicU64,
    dispatch: &Arc<dyn Fn(RuntimeEvent) + Send + Sync>,
) {
    if latest_account_gen.load(Ordering::SeqCst) != generation.0 {
        return;
    }
    match err {
        AuthError::Cancelled | AuthError::Disconnected => {}
        AuthError::TimedOut => {
            dispatch(RuntimeEvent::AppMessage(Message::SignInTimedOut {
                generation,
            }));
        }
        other => {
            dispatch(RuntimeEvent::AppMessage(Message::SignInFailed {
                generation,
                message: other.to_string(),
            }));
        }
    }
}

pub fn to_app_playlist_summary(yt: youtube::PlaylistSummary) -> app::PlaylistSummary {
    let privacy = match yt.privacy {
        youtube::PlaylistPrivacy::Private => app::PlaylistPrivacy::Private,
        youtube::PlaylistPrivacy::Unlisted => app::PlaylistPrivacy::Unlisted,
        youtube::PlaylistPrivacy::Public => app::PlaylistPrivacy::Public,
        youtube::PlaylistPrivacy::Unknown => app::PlaylistPrivacy::Other("Playlist".to_string()),
    };
    app::PlaylistSummary {
        id: yt.id,
        title: yt.title,
        privacy,
        thumbnail_url: yt.thumbnail_url,
        item_count: Some(u64::from(yt.item_count)),
        writable: yt.writable,
    }
}

pub fn to_app_playlist_entry(yt: youtube::PlaylistEntry) -> app::PlaylistEntry {
    let position = yt.display_position() as usize;
    let kind = if yt.is_playable() {
        let video_id = yt.video_id.expect("is_playable ensures video_id");
        app::PlaylistItemKind::Playable(Song {
            video_id,
            title: yt.title,
            thumbnail_url: yt.thumbnail_url,
            artists: yt.channel_title.into_iter().map(Credit::unlinked).collect(),
            album: None,
            duration_secs: None,
        })
    } else {
        let reason = match yt.availability {
            PlaylistEntryAvailability::Private => app::UnavailableReason::Private,
            PlaylistEntryAvailability::Deleted => app::UnavailableReason::Deleted,
            PlaylistEntryAvailability::Available | PlaylistEntryAvailability::Unavailable { .. } => {
                app::UnavailableReason::Other
            }
        };
        app::PlaylistItemKind::Unavailable {
            title: yt.title,
            reason,
            video_id: yt.video_id,
        }
    };
    app::PlaylistEntry {
        item_id: yt.item_id,
        position,
        kind,
    }
}

fn to_app_playlists_page(page: Page<youtube::PlaylistSummary>) -> Page<app::PlaylistSummary> {
    Page {
        items: page.items.into_iter().map(to_app_playlist_summary).collect(),
        next_page_token: page.next_page_token,
    }
}

fn to_app_entries_page(page: Page<youtube::PlaylistEntry>) -> Page<app::PlaylistEntry> {
    Page {
        items: page.items.into_iter().map(to_app_playlist_entry).collect(),
        next_page_token: page.next_page_token,
    }
}

pub fn map_search_error(err: &SearchError) -> SearchErrorKind {
    match err {
        SearchError::Network(_) => SearchErrorKind::Network,
        SearchError::HttpStatus(code) if *code >= 500 || *code == 429 => SearchErrorKind::Network,
        SearchError::HttpStatus(_)
        | SearchError::IncompatibleResponse(_)
        | SearchError::InvalidContinuationToken => SearchErrorKind::UnreadableResponse,
    }
}

pub fn map_catalog_error(err: &CatalogError) -> CatalogErrorKind {
    match err {
        CatalogError::NotFound => CatalogErrorKind::NotFound,
        CatalogError::Search(err) => match map_search_error(err) {
            SearchErrorKind::Network => CatalogErrorKind::Network,
            SearchErrorKind::UnreadableResponse => CatalogErrorKind::UnreadableResponse,
        },
    }
}

pub fn map_playlist_load_error(err: YoutubeError) -> Option<PlaylistLoadError> {
    match err {
        YoutubeError::Disconnected | YoutubeError::Auth(AuthError::Disconnected) => None,
        YoutubeError::Auth(AuthError::ReauthRequired | AuthError::SignedOut)
        | YoutubeError::InsufficientScope => Some(PlaylistLoadError::AuthExpired),
        YoutubeError::QuotaExceeded => Some(PlaylistLoadError::QuotaExceeded),
        YoutubeError::NotFound { .. } => Some(PlaylistLoadError::NotFound),
        YoutubeError::Network(_) => Some(PlaylistLoadError::Network),
        other => {
            eprintln!("yt-rust: failed to load playlist: {other}");
            Some(PlaylistLoadError::Other(
                "Couldn't load this playlist. Try again later.".to_string(),
            ))
        }
    }
}

pub fn map_create_playlist_error(err: YoutubeError) -> Option<CreatePlaylistError> {
    match err {
        YoutubeError::Disconnected | YoutubeError::Auth(AuthError::Disconnected) => None,
        YoutubeError::Auth(AuthError::ReauthRequired | AuthError::SignedOut)
        | YoutubeError::InsufficientScope
        | YoutubeError::ReadOnlyBuild => Some(CreatePlaylistError::AuthExpired),
        YoutubeError::QuotaExceeded => Some(CreatePlaylistError::QuotaExceeded),
        YoutubeError::InvalidInput(msg) => {
            eprintln!("yt-rust: invalid playlist input: {msg}");
            Some(CreatePlaylistError::Validation(
                "Couldn't create the playlist. Check the name and try again.".to_string(),
            ))
        }
        YoutubeError::Network(_) => Some(CreatePlaylistError::Network),
        YoutubeError::AmbiguousWrite { reload_error, .. } => {
            eprintln!("yt-rust: failed to reload playlists after ambiguous create: {reload_error}");
            Some(CreatePlaylistError::Other(
                "Couldn't confirm if YouTube created the playlist. Check your playlists before trying again."
                    .to_string(),
            ))
        }
        other => {
            eprintln!("yt-rust: failed to create playlist: {other}");
            Some(CreatePlaylistError::Other(
                "Couldn't create the playlist. Try again later.".to_string(),
            ))
        }
    }
}

pub fn map_mutation_error(err: YoutubeError) -> Option<PlaylistMutationError> {
    match err {
        YoutubeError::Disconnected | YoutubeError::Auth(AuthError::Disconnected) => None,
        YoutubeError::Auth(AuthError::ReauthRequired | AuthError::SignedOut)
        | YoutubeError::InsufficientScope
        | YoutubeError::ReadOnlyBuild => Some(PlaylistMutationError::AuthExpired),
        YoutubeError::QuotaExceeded => Some(PlaylistMutationError::QuotaExceeded),
        YoutubeError::AmbiguousWrite { .. } => Some(PlaylistMutationError::TimeoutAfterSubmit),
        YoutubeError::Network(_) => Some(PlaylistMutationError::Network),
        other => {
            eprintln!("yt-rust: failed to update playlist: {other}");
            Some(PlaylistMutationError::Other(
                "Couldn't update the playlist. Try again later.".to_string(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::OAuthScope;
    use crate::youtube::{YoutubeConfig, YoutubeClient};
    use std::sync::mpsc;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    async fn spawn_mock_http<F, Fut>(handler: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(String, String) -> Fut + Send + Sync + 'static,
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
                    if reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_owned();
                    let path_and_query = parts.next().unwrap_or("/").to_owned();
                    let mut content_length = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            break;
                        }
                        if line.trim().is_empty() {
                            break;
                        }
                        if let Some((k, v)) = line.trim().split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_length = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    let mut body = vec![0u8; content_length];
                    if content_length > 0 {
                        let _ = reader.read_exact(&mut body).await;
                    }
                    let (status, resp_body) = handler(method, path_and_query).await;
                    let status_text = match status {
                        200 => "200 OK",
                        204 => "204 No Content",
                        504 => "504 Gateway Timeout",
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
    fn converts_youtube_models_preserving_thumbnail_position_and_unavailable_rows() {
        let yt_summary = youtube::PlaylistSummary {
            id: PlaylistId("PL1".into()),
            title: "Drive".into(),
            privacy: youtube::PlaylistPrivacy::Unlisted,
            item_count: 12,
            writable: true,
            thumbnail_url: Some("https://i.ytimg.com/vi/abc/mqdefault.jpg".into()),
            channel_title: Some("Andrew".into()),
        };
        let app_summary = to_app_playlist_summary(yt_summary);
        assert_eq!(app_summary.privacy, app::PlaylistPrivacy::Unlisted);
        assert_eq!(app_summary.item_count, Some(12));
        assert_eq!(
            app_summary.thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/abc/mqdefault.jpg")
        );

        let playable = to_app_playlist_entry(youtube::PlaylistEntry {
            item_id: PlaylistItemId("PLI1".into()),
            video_id: Some(VideoId("VID1".into())),
            position: 0,
            title: "Track One".into(),
            thumbnail_url: Some("https://i.ytimg.com/vi/VID1/mqdefault.jpg".into()),
            channel_title: Some("Artist".into()),
            availability: PlaylistEntryAvailability::Available,
        });
        assert_eq!(playable.position, 1);
        match playable.kind {
            app::PlaylistItemKind::Playable(song) => {
                assert_eq!(song.video_id, VideoId("VID1".into()));
                assert_eq!(
                    song.thumbnail_url.as_deref(),
                    Some("https://i.ytimg.com/vi/VID1/mqdefault.jpg")
                );
                assert_eq!(song.artists, vec![Credit::unlinked("Artist")]);
            }
            other => panic!("expected playable, got {other:?}"),
        }

        let private_entry = to_app_playlist_entry(youtube::PlaylistEntry {
            item_id: PlaylistItemId("PLI2".into()),
            video_id: None,
            position: 1,
            title: "Private video".into(),
            thumbnail_url: None,
            channel_title: None,
            availability: PlaylistEntryAvailability::Private,
        });
        assert_eq!(private_entry.position, 2);
        assert!(matches!(
            private_entry.kind,
            app::PlaylistItemKind::Unavailable {
                reason: app::UnavailableReason::Private,
                ..
            }
        ));
    }

    #[test]
    fn worker_pool_maps_ambiguous_write_to_timeout_after_submit() {
        let (tx, rx) = mpsc::channel();
        let pool = WorkerPool::new(Arc::new(move |ev| {
            let _ = tx.send(ev);
        }))
        .unwrap();

        let (base_url, srv) = pool.rt.block_on(async {
            spawn_mock_http(|method, path| async move {
                if method == "POST" && path.starts_with("/playlistItems") {
                    (504, "{}".to_string())
                } else if method == "GET" && path.starts_with("/playlistItems") {
                    (
                        200,
                        include_str!("../../../fixtures/library/playlist_items_empty.json")
                            .to_string(),
                    )
                } else {
                    (200, r#"{"access_token":"tok","expires_in":3600}"#.to_string())
                }
            })
            .await
        });

        let cfg = OAuthClientConfig::new("cid")
            .with_scopes(vec![OAuthScope::ForceSsl])
            .with_endpoints(
                "https://accounts.google.com/o/oauth2/v2/auth",
                format!("{base_url}/token"),
                format!("{base_url}/revoke"),
            );
        let session = Arc::new(Session::with_store(
            cfg,
            Arc::new(MemoryCredentialStore::with_token("rt")),
        ));
        let youtube = YoutubeClient::with_config(
            Arc::clone(&session),
            YoutubeConfig::default().with_base_url(base_url),
            reqwest::Client::new(),
        );
        pool.set_account_clients(Some(AccountClients { session, youtube }));
        pool.sync_generations(SearchGeneration(0), AccountGeneration(1));

        pool.add_videos_to_playlist(
            AccountGeneration(1),
            MutationId(9),
            PlaylistId("PL1".into()),
            vec![VideoId("V1".into())],
        );

        let ev = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            ev,
            RuntimeEvent::AppMessage(Message::PlaylistMutationFailed {
                account_gen: AccountGeneration(1),
                mutation_id: MutationId(9),
                playlist_id: PlaylistId("PL1".into()),
                error: PlaylistMutationError::TimeoutAfterSubmit,
            })
        );

        srv.abort();
    }

    #[test]
    fn worker_pool_drops_stale_search_generation_and_maps_playlist_errors() {
        let (tx, rx) = mpsc::channel();
        let pool = WorkerPool::new(Arc::new(move |ev| {
            let _ = tx.send(ev);
        }))
        .unwrap();

        let (search_base, search_srv) = pool.rt.block_on(async {
            spawn_mock_http(|_method, _path| async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                (
                    200,
                    include_str!("../../../fixtures/search/first_page.json").to_string(),
                )
            })
            .await
        });
        let pool = pool.with_search_client(
            SongSearchClient::with_base_url(search_base).unwrap(),
        );

        pool.sync_generations(SearchGeneration(1), AccountGeneration(1));
        pool.fetch_search_first_page(SearchGeneration(1), "daft".to_string());
        // Supersede generation immediately before slow response arrives.
        pool.sync_generations(SearchGeneration(2), AccountGeneration(1));

        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        search_srv.abort();

        let (yt_base, yt_srv) = pool.rt.block_on(async {
            spawn_mock_http(|method, path| async move {
                if method == "DELETE" && path.starts_with("/playlistItems") {
                    (504, "{}".to_string())
                } else if method == "GET" && path.starts_with("/playlistItems") {
                    (
                        200,
                        include_str!("../../../fixtures/library/playlist_items_page1.json")
                            .to_string(),
                    )
                } else if method == "POST" && path.starts_with("/playlists") {
                    (504, "{}".to_string())
                } else if method == "GET" && path.starts_with("/playlists") {
                    (
                        200,
                        include_str!("../../../fixtures/library/playlists_page1.json").to_string(),
                    )
                } else {
                    (200, r#"{"access_token":"tok","expires_in":3600}"#.to_string())
                }
            })
            .await
        });

        let cfg = OAuthClientConfig::new("cid")
            .with_scopes(vec![OAuthScope::ForceSsl])
            .with_endpoints(
                "https://accounts.google.com/o/oauth2/v2/auth",
                format!("{yt_base}/token"),
                format!("{yt_base}/revoke"),
            );
        let session = Arc::new(Session::with_store(
            cfg,
            Arc::new(MemoryCredentialStore::with_token("rt")),
        ));
        let youtube = YoutubeClient::with_config(
            Arc::clone(&session),
            YoutubeConfig::default().with_base_url(yt_base),
            reqwest::Client::new(),
        );
        pool.set_account_clients(Some(AccountClients { session, youtube }));

        // Remove entry returning 504 with item still present on reload -> TimeoutAfterSubmit.
        pool.remove_playlist_items(
            AccountGeneration(1),
            MutationId(11),
            PlaylistId("PL_DRIVE_001".into()),
            vec![PlaylistItemId("PLI_OCCURRENCE_1".into())],
        );
        let ev = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            ev,
            RuntimeEvent::AppMessage(Message::PlaylistMutationFailed {
                account_gen: AccountGeneration(1),
                mutation_id: MutationId(11),
                playlist_id: PlaylistId("PL_DRIVE_001".into()),
                error: PlaylistMutationError::TimeoutAfterSubmit,
            })
        );

        // Unconfirmed create_playlist surfaces explicit verification error.
        pool.create_playlist(AccountGeneration(1), "New Mix".to_string());
        let create_ev = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            create_ev,
            RuntimeEvent::AppMessage(Message::CreatePlaylistFailed {
                account_gen: AccountGeneration(1),
                error: CreatePlaylistError::Other(_),
            })
        ));

        yt_srv.abort();
    }

    #[test]
    fn create_playlist_errors_hide_raw_details() {
        let amb = map_create_playlist_error(YoutubeError::AmbiguousWrite {
            operation: "create_playlist",
            reload_error: "socket reset 10.0.0.1".to_string(),
        });
        assert_eq!(
            amb,
            Some(CreatePlaylistError::Other(
                "Couldn't confirm if YouTube created the playlist. Check your playlists before trying again."
                    .to_string()
            ))
        );

        let invalid = map_create_playlist_error(YoutubeError::InvalidInput(
            "invalid URL: bad host".to_string(),
        ));
        assert_eq!(
            invalid,
            Some(CreatePlaylistError::Validation(
                "Couldn't create the playlist. Check the name and try again.".to_string()
            ))
        );

        let server = map_create_playlist_error(YoutubeError::ServerError {
            status: 500,
            message: "internal stack trace".to_string(),
        });
        assert_eq!(
            server,
            Some(CreatePlaylistError::Other(
                "Couldn't create the playlist. Try again later.".to_string()
            ))
        );
    }
}
