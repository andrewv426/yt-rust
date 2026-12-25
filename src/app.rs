use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use crate::model::{
    CatalogPage, CatalogRequest, CatalogTarget, EntryId, HomeFeed, HomeShelf, Page, PlaylistId,
    PlaylistItemId, ShelfSong, Song, VideoId,
};
use crate::queue::{AdvanceCause, Queue, QueueEntry, RepeatMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SearchGeneration(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AccountGeneration(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlaylistViewGeneration(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LoadGeneration(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MutationId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CatalogGeneration(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HomeGeneration(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarSelection {
    Home,
    Search,
    Playlist(PlaylistId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchErrorKind {
    Network,
    UnreadableResponse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContinuationState {
    Idle,
    Loading { token: String },
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchState {
    Idle,
    Loading {
        query: String,
    },
    Loaded {
        query: String,
        results: Vec<Song>,
        next_page_token: Option<String>,
        continuation: ContinuationState,
    },
    Error {
        query: String,
        kind: SearchErrorKind,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogErrorKind {
    Network,
    UnreadableResponse,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogContent {
    Loading,
    Loaded(CatalogPage),
    Error(CatalogErrorKind),
}

/// An artist or album page opened over the current search or playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogView {
    pub generation: CatalogGeneration,
    pub request: CatalogRequest,
    pub content: CatalogContent,
}

impl CatalogView {
    pub fn title(&self) -> &str {
        match &self.content {
            CatalogContent::Loaded(page) => &page.target.title,
            _ => self.request.title(),
        }
    }

    fn shows(&self, request: &CatalogRequest) -> bool {
        let CatalogRequest::Browse(wanted) = request else {
            return self.request == *request;
        };
        match (&self.content, &self.request) {
            (CatalogContent::Loaded(page), _) => page.target.browse_id == wanted.browse_id,
            (_, CatalogRequest::Browse(target)) => target.browse_id == wanted.browse_id,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeState {
    Idle,
    Loading,
    Loaded(HomeFeed),
    Error(SearchErrorKind),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForYouState {
    SignedOut,
    Loading,
    Loaded(Vec<ShelfSong>),
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistPrivacy {
    Private,
    Unlisted,
    Public,
    Other(String),
}

impl PlaylistPrivacy {
    pub fn label(&self) -> &str {
        match self {
            PlaylistPrivacy::Private => "Private",
            PlaylistPrivacy::Unlisted => "Unlisted",
            PlaylistPrivacy::Public => "Public",
            PlaylistPrivacy::Other(s) => s.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistSummary {
    pub id: PlaylistId,
    pub title: String,
    pub privacy: PlaylistPrivacy,
    pub thumbnail_url: Option<String>,
    pub item_count: Option<u64>,
    pub writable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableReason {
    Private,
    Deleted,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistItemKind {
    Playable(Song),
    Unavailable {
        title: String,
        reason: UnavailableReason,
        video_id: Option<VideoId>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistEntry {
    pub item_id: PlaylistItemId,
    /// 1-based server position.
    pub position: usize,
    pub kind: PlaylistItemKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistsLoadState {
    Loading {
        items: Vec<PlaylistSummary>,
        next_page_token: Option<String>,
    },
    Loaded(Vec<PlaylistSummary>),
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountState {
    SignedOut,
    SigningIn,
    TimedOut,
    ReconnectRequired,
    Connected {
        channel_name: Option<String>,
        playlists: PlaylistsLoadState,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistLoadError {
    Network,
    AuthExpired,
    QuotaExceeded,
    NotFound,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistContentState {
    Loading,
    Loaded {
        entries: Vec<PlaylistEntry>,
        next_page_token: Option<String>,
        continuation: ContinuationState,
    },
    Error(PlaylistLoadError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistMutationKind {
    AddVideos { songs: Vec<Song> },
    RemoveItems { item_ids: Vec<PlaylistItemId> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPlaylistMutation {
    pub id: MutationId,
    pub kind: PlaylistMutationKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PlaylistMutationQueue {
    in_flight: Option<PendingPlaylistMutation>,
    pending: VecDeque<PendingPlaylistMutation>,
}

impl PlaylistMutationQueue {
    fn has_pending(&self) -> bool {
        self.in_flight.is_some() || !self.pending.is_empty()
    }

    fn contains_removing_item(&self, item_id: &PlaylistItemId) -> bool {
        let matches_mutation = |m: &PendingPlaylistMutation| match &m.kind {
            PlaylistMutationKind::RemoveItems { item_ids } => item_ids.contains(item_id),
            PlaylistMutationKind::AddVideos { .. } => false,
        };
        self.in_flight.as_ref().is_some_and(matches_mutation)
            || self.pending.iter().any(matches_mutation)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistMutationError {
    Network,
    AuthExpired,
    QuotaExceeded,
    TimeoutAfterSubmit,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TimedOutReload {
    view_gen: PlaylistViewGeneration,
    mutation: PlaylistMutationKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewPlaylistSource {
    Standalone,
    AddSongs(Vec<Song>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPlaylistSheetState {
    pub source: NewPlaylistSource,
    pub name: String,
    pub submitting: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreatePlaylistError {
    Network,
    AuthExpired,
    QuotaExceeded,
    Validation(String),
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackStatus {
    Stopped,
    Buffering,
    Playing,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerNotice {
    Unplayable { video_id: VideoId, message: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerState {
    pub queue_open: bool,
    pub room_open: bool,
    pub loaded: bool,
    pub status: PlaybackStatus,
    pub position_secs: f64,
    pub duration_secs: Option<f64>,
    pub is_seeking: bool,
    pub volume: f64,
    pub notice: Option<PlayerNotice>,
    pub load_gen: LoadGeneration,
    pub active_load_ended: bool,
    /// codec and bitrate of the stream that is actually playing
    pub stream_label: Option<String>,
}

impl Default for PlayerState {
    fn default() -> Self {
        Self {
            queue_open: false,
            room_open: false,
            loaded: false,
            status: PlaybackStatus::Stopped,
            position_secs: 0.0,
            duration_secs: None,
            is_seeking: false,
            volume: 1.0,
            notice: None,
            load_gen: LoadGeneration(0),
            active_load_ended: false,
            stream_label: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerKind {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BannerAction {
    ReconnectAccount,
    RetryPlaylistMutation { playlist_id: PlaylistId },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Banner {
    pub kind: BannerKind,
    pub message: String,
    pub action: Option<BannerAction>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    // Navigation & search
    SelectSidebar(SidebarSelection),
    UpdateSearchInput(String),
    ClearSearchInput,
    SubmitSearch(String),
    RetrySearch,
    RequestSearchContinuation,
    RetrySearchContinuation,
    Reload,

    // Home
    LoadHome,
    HomeLoaded {
        generation: HomeGeneration,
        feed: HomeFeed,
    },
    HomeFailed {
        generation: HomeGeneration,
        kind: SearchErrorKind,
    },
    SetHomeShelfExpanded {
        index: usize,
        expanded: bool,
    },
    ForYouLoaded {
        generation: AccountGeneration,
        songs: Vec<ShelfSong>,
    },
    ForYouUnavailable {
        generation: AccountGeneration,
    },

    // Search worker replies
    SearchFirstPageLoaded {
        generation: SearchGeneration,
        page: Page<Song>,
    },
    SearchFirstPageFailed {
        generation: SearchGeneration,
        kind: SearchErrorKind,
    },
    SearchContinuationLoaded {
        generation: SearchGeneration,
        requested_token: String,
        page: Page<Song>,
    },
    SearchContinuationFailed {
        generation: SearchGeneration,
        requested_token: String,
    },
    SearchMatchesLoaded {
        generation: SearchGeneration,
        matches: Vec<CatalogTarget>,
    },

    OpenCatalog(CatalogRequest),
    CatalogBack,
    RetryCatalog,
    PlayCatalog,
    CatalogLoaded {
        generation: CatalogGeneration,
        page: CatalogPage,
    },
    CatalogFailed {
        generation: CatalogGeneration,
        kind: CatalogErrorKind,
    },

    // Account & auth
    StartSignIn,
    CancelSignIn,
    RestoreSession {
        channel_name: Option<String>,
    },
    SignInCompleted {
        generation: AccountGeneration,
        channel_name: Option<String>,
    },
    SignInTimedOut {
        generation: AccountGeneration,
    },
    SignInFailed {
        generation: AccountGeneration,
        message: String,
    },
    AuthExpired {
        generation: AccountGeneration,
    },
    QuotaExceeded {
        generation: AccountGeneration,
    },
    Disconnect,
    RetryLoadPlaylists,

    // Playlist data replies & continuation
    PlaylistsPageLoaded {
        generation: AccountGeneration,
        page: Page<PlaylistSummary>,
    },
    PlaylistsLoadFailed {
        generation: AccountGeneration,
    },
    RequestPlaylistContinuation,
    RetryPlaylistContinuation,
    PlaylistEntriesLoaded {
        account_gen: AccountGeneration,
        view_gen: PlaylistViewGeneration,
        playlist_id: PlaylistId,
        page: Page<PlaylistEntry>,
    },
    PlaylistEntriesFailed {
        account_gen: AccountGeneration,
        view_gen: PlaylistViewGeneration,
        playlist_id: PlaylistId,
        error: PlaylistLoadError,
    },
    PlaylistContinuationLoaded {
        account_gen: AccountGeneration,
        view_gen: PlaylistViewGeneration,
        playlist_id: PlaylistId,
        requested_token: String,
        page: Page<PlaylistEntry>,
    },
    PlaylistContinuationFailed {
        account_gen: AccountGeneration,
        view_gen: PlaylistViewGeneration,
        playlist_id: PlaylistId,
        requested_token: String,
    },

    // Playlist editing & New Playlist sheet
    OpenNewPlaylistSheet {
        source: NewPlaylistSource,
    },
    UpdateNewPlaylistName(String),
    CancelNewPlaylistSheet,
    SubmitNewPlaylist,
    CreatePlaylistSucceeded {
        account_gen: AccountGeneration,
        playlist: PlaylistSummary,
    },
    CreatePlaylistFailed {
        account_gen: AccountGeneration,
        error: CreatePlaylistError,
    },
    AddSongsToPlaylist {
        playlist_id: PlaylistId,
        songs: Vec<Song>,
    },
    RemovePlaylistItems {
        playlist_id: PlaylistId,
        item_ids: Vec<PlaylistItemId>,
    },
    PlaylistMutationSucceeded {
        added_entries: Vec<PlaylistEntry>,
        account_gen: AccountGeneration,
        mutation_id: MutationId,
        playlist_id: PlaylistId,
    },
    PlaylistMutationFailed {
        account_gen: AccountGeneration,
        mutation_id: MutationId,
        playlist_id: PlaylistId,
        error: PlaylistMutationError,
    },
    PlaylistChanged {
        account_gen: AccountGeneration,
        playlist_id: PlaylistId,
    },
    RetryTimedOutPlaylistMutation {
        playlist_id: PlaylistId,
    },

    // Queue & song actions
    PlayPlaylist,
    PlayNow(Vec<Song>),
    /// Row index in the visible catalog page, Search results or Playlist entries.
    PlayFromRow(usize),
    PlayNext(Vec<Song>),
    AddToQueue(Vec<Song>),
    PlayQueueEntry(EntryId),
    MoveQueueEntry {
        id: EntryId,
        to_index: usize,
    },
    RemoveFromQueue(Vec<EntryId>),
    ClearQueue,
    OpenOnYouTube(VideoId),

    // Transport & visibility
    PlayPause,
    Next,
    Previous,
    ToggleShuffle,
    SetShuffle(bool),
    CycleRepeat,
    SetRepeat(RepeatMode),
    BeginSeek,
    SeekTo(f64),
    EndSeek(f64),
    SeekBy(f64),
    SetVolume(f64),
    AdjustVolume(f64),
    ToggleQueue,
    SetQueueOpen(bool),
    ToggleRoom,
    SetRoomOpen(bool),

    // Player callbacks
    PlayerStateChanged {
        load_gen: LoadGeneration,
        status: PlaybackStatus,
    },
    PlayerProgress {
        load_gen: LoadGeneration,
        position_secs: f64,
        duration_secs: Option<f64>,
    },
    PlayerEnded {
        load_gen: LoadGeneration,
    },
    PlayerStreamResolved {
        load_gen: LoadGeneration,
        label: String,
    },
    PlayerFailed {
        load_gen: LoadGeneration,
        message: String,
    },

    // Banner
    DismissBanner,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    // Search
    FetchSearchFirstPage {
        generation: SearchGeneration,
        query: String,
    },
    FetchSearchContinuation {
        generation: SearchGeneration,
        token: String,
    },
    FetchSearchMatches {
        generation: SearchGeneration,
        query: String,
    },
    FetchCatalog {
        generation: CatalogGeneration,
        request: CatalogRequest,
    },

    // Home
    FetchHome {
        generation: HomeGeneration,
    },
    FetchForYou {
        generation: AccountGeneration,
    },

    // Account & playlists
    StartBrowserSignIn {
        generation: AccountGeneration,
    },
    CancelBrowserSignIn {
        generation: AccountGeneration,
    },
    RevokeAndClearAccount,
    FetchPlaylistsPage {
        generation: AccountGeneration,
        page_token: Option<String>,
    },
    FetchPlaylistEntries {
        min_items: usize,
        account_gen: AccountGeneration,
        view_gen: PlaylistViewGeneration,
        playlist_id: PlaylistId,
        page_token: Option<String>,
    },
    CreatePlaylist {
        account_gen: AccountGeneration,
        title: String,
    },
    AddVideosToPlaylist {
        account_gen: AccountGeneration,
        mutation_id: MutationId,
        playlist_id: PlaylistId,
        video_ids: Vec<VideoId>,
    },
    RemovePlaylistItems {
        account_gen: AccountGeneration,
        mutation_id: MutationId,
        playlist_id: PlaylistId,
        item_ids: Vec<PlaylistItemId>,
    },

    // Player & window
    SetQueueOpen(bool),
    LoadVideo {
        load_gen: LoadGeneration,
        entry_id: EntryId,
        video_id: VideoId,
        start_secs: u64,
        autoplay: bool,
    },
    PlayPlayer,
    PausePlayer,
    StopPlayer,
    SeekPlayer {
        secs: f64,
    },
    SetPlayerVolume(f64),
    OpenExternalUrl(String),

    // Accessibility
    Announce(String),
}

#[derive(Debug, Clone, PartialEq)]
struct PlaylistPlayback {
    playlist_id: PlaylistId,
    view_gen: PlaylistViewGeneration,
    after: Option<EntryId>,
    token: String,
    requested: HashSet<String>,
}

const CACHED_PLAYLISTS: usize = 16;
const PLAYLIST_FRESHNESS: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, PartialEq)]
struct CachedPlaylist {
    id: PlaylistId,
    generation: PlaylistViewGeneration,
    content: PlaylistContentState,
    last_read: Option<Instant>,
    fetching: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub write_enabled: bool,
    pub sidebar_selection: SidebarSelection,
    pub search_input: String,
    pub search: SearchState,
    pub search_gen: SearchGeneration,
    pub search_matches: Vec<CatalogTarget>,
    /// catalog pages opened over the sidebar view, last one on screen
    pub catalog: Vec<CatalogView>,
    pub catalog_gen: CatalogGeneration,
    pub home: HomeState,
    pub home_gen: HomeGeneration,
    pub home_expanded: HashSet<usize>,
    pub for_you: ForYouState,
    pub account: AccountState,
    pub account_gen: AccountGeneration,
    pub playlist_view_gen: PlaylistViewGeneration,
    playlist_cache: VecDeque<CachedPlaylist>,
    next_playlist_generation: u64,
    pub new_playlist_sheet: Option<NewPlaylistSheetState>,
    pub queue: Queue,
    pub player: PlayerState,
    pub banner: Option<Banner>,

    playlist_playback: Option<PlaylistPlayback>,
    next_mutation_id: u64,
    playlist_queues: HashMap<PlaylistId, PlaylistMutationQueue>,
    timed_out_reloads: HashMap<PlaylistId, TimedOutReload>,
    retryable_mutations: HashMap<PlaylistId, PlaylistMutationKind>,
}

impl Default for App {
    fn default() -> Self {
        Self::new(true)
    }
}

impl App {
    pub fn new(write_enabled: bool) -> Self {
        Self {
            write_enabled,
            sidebar_selection: SidebarSelection::Home,
            search_input: String::new(),
            search: SearchState::Idle,
            search_gen: SearchGeneration(0),
            search_matches: Vec::new(),
            catalog: Vec::new(),
            catalog_gen: CatalogGeneration(0),
            home: HomeState::Idle,
            home_gen: HomeGeneration(0),
            home_expanded: HashSet::new(),
            for_you: ForYouState::SignedOut,
            account: AccountState::SignedOut,
            account_gen: AccountGeneration(0),
            playlist_view_gen: PlaylistViewGeneration(0),
            playlist_cache: VecDeque::new(),
            next_playlist_generation: 0,
            new_playlist_sheet: None,
            queue: Queue::new(),
            player: PlayerState::default(),
            banner: None,
            playlist_playback: None,
            next_mutation_id: 1,
            playlist_queues: HashMap::new(),
            timed_out_reloads: HashMap::new(),
            retryable_mutations: HashMap::new(),
        }
    }

    /// Home's shelves: the listener's Quick picks when signed in, then the public Explore shelves.
    pub fn home_feed(&self) -> Option<HomeFeed> {
        let HomeState::Loaded(explore) = &self.home else {
            return None;
        };
        let mut shelves = Vec::with_capacity(explore.shelves.len() + 1);
        if let ForYouState::Loaded(songs) = &self.for_you {
            shelves.push(HomeShelf::Picks {
                title: "Quick picks".to_string(),
                songs: songs.clone(),
            });
        }
        shelves.extend(explore.shelves.iter().cloned());
        Some(HomeFeed { shelves })
    }

    pub fn can_write_playlists(&self) -> bool {
        self.write_enabled && matches!(self.account, AccountState::Connected { .. })
    }

    pub fn playlists(&self) -> &[PlaylistSummary] {
        match &self.account {
            AccountState::Connected {
                playlists: PlaylistsLoadState::Loaded(items),
                ..
            }
            | AccountState::Connected {
                playlists: PlaylistsLoadState::Loading { items, .. },
                ..
            } => items,
            _ => &[],
        }
    }

    pub fn writable_playlists(&self) -> Vec<&PlaylistSummary> {
        if !self.write_enabled {
            return Vec::new();
        }
        self.playlists().iter().filter(|p| p.writable).collect()
    }

    pub fn playlist_has_pending_edits(&self, id: &PlaylistId) -> bool {
        self.playlist_queues
            .get(id)
            .is_some_and(PlaylistMutationQueue::has_pending)
    }

    pub fn is_playlist_item_removing(
        &self,
        playlist_id: &PlaylistId,
        item_id: &PlaylistItemId,
    ) -> bool {
        self.playlist_queues
            .get(playlist_id)
            .is_some_and(|queue| queue.contains_removing_item(item_id))
    }

    pub fn now_playing(&self) -> Option<&QueueEntry> {
        self.queue.current_entry()
    }

    pub fn can_previous(&self) -> bool {
        self.queue.current_id().is_some()
    }

    pub fn can_next(&self) -> bool {
        self.queue.can_next()
    }

    pub fn window_title_and_subtitle(&self) -> (String, Option<String>) {
        if let Some(view) = self.catalog.last() {
            return (view.title().to_string(), Some(view.request.kind().label().to_string()));
        }
        match &self.sidebar_selection {
            SidebarSelection::Home => ("Home".to_string(), None),
            SidebarSelection::Search => match &self.search {
                SearchState::Idle => ("Search".to_string(), None),
                SearchState::Loading { query }
                | SearchState::Loaded { query, .. }
                | SearchState::Error { query, .. } => {
                    ("Songs".to_string(), Some(format!("Results for \"{query}\"")))
                }
            },
            SidebarSelection::Playlist(playlist_id) => {
                if let Some(summary) = self.playlists().iter().find(|p| &p.id == playlist_id) {
                    let count = match self.playlist_content() {
                        Some(PlaylistContentState::Loaded {
                            entries,
                            next_page_token: None,
                            ..
                        }) => Some(entries.len() as u64),
                        _ => summary.item_count,
                    };
                    let mut parts = vec![summary.privacy.label().to_string()];
                    if let Some(n) = count {
                        let unit = if n == 1 { "video" } else { "videos" };
                        parts.push(format!("{n} {unit}"));
                    }
                    if !summary.writable {
                        parts.push("Read-only".to_string());
                    }
                    (summary.title.clone(), Some(parts.join(" · ")))
                } else {
                    ("Playlist".to_string(), None)
                }
            }
        }
    }

    pub fn update(&mut self, message: Message) -> Vec<Effect> {
        let mut effects = Vec::new();
        match message {
            Message::SelectSidebar(selection) => {
                // before the first search the search view has nothing to show, so Home stands in
                let selection = match selection {
                    SidebarSelection::Search if matches!(self.search, SearchState::Idle) => {
                        SidebarSelection::Home
                    }
                    other => other,
                };
                if self.sidebar_selection == selection {
                    self.catalog.clear();
                    return effects;
                }
                self.catalog.clear();
                self.sidebar_selection = selection.clone();
                if let SidebarSelection::Playlist(id) = selection {
                    self.open_playlist(id, &mut effects);
                } else if self.sidebar_selection == SidebarSelection::Home
                    && matches!(self.home, HomeState::Idle | HomeState::Error(_))
                {
                    self.start_home_load(&mut effects);
                }
            }

            Message::UpdateSearchInput(text) => {
                self.search_input = text;
            }

            Message::ClearSearchInput => {
                self.search_input.clear();
            }

            Message::SubmitSearch(raw_query) => {
                let query = raw_query.trim().to_string();
                self.search_input = raw_query;
                if query.is_empty() {
                    return effects;
                }
                self.sidebar_selection = SidebarSelection::Search;
                self.catalog.clear();
                self.start_search(query, &mut effects);
            }

            Message::RetrySearch => {
                let query = match &self.search {
                    SearchState::Error { query, .. } | SearchState::Loaded { query, .. } => {
                        Some(query.clone())
                    }
                    _ => None,
                };
                if let Some(query) = query {
                    self.sidebar_selection = SidebarSelection::Search;
                    self.catalog.clear();
                    self.start_search(query, &mut effects);
                }
            }

            Message::Reload if !self.catalog.is_empty() => {
                self.reload_catalog(&mut effects);
            }

            Message::Reload => match self.sidebar_selection.clone() {
                SidebarSelection::Home => {
                    self.start_home_load(&mut effects);
                    if matches!(self.account, AccountState::Connected { .. }) {
                        self.start_for_you(&mut effects);
                    }
                }
                SidebarSelection::Search => {
                    let query = match &self.search {
                        SearchState::Loading { query }
                        | SearchState::Loaded { query, .. }
                        | SearchState::Error { query, .. } => Some(query.clone()),
                        SearchState::Idle => None,
                    };
                    if let Some(query) = query {
                        self.start_search(query, &mut effects);
                    }
                }
                SidebarSelection::Playlist(playlist_id) => {
                    if matches!(self.account, AccountState::Connected { .. }) {
                        self.start_playlist_load(playlist_id, &mut effects);
                    }
                }
            },

            Message::LoadHome => self.start_home_load(&mut effects),

            Message::HomeLoaded { generation, feed } => {
                if generation == self.home_gen && matches!(self.home, HomeState::Loading) {
                    self.home_expanded.clear();
                    self.home = HomeState::Loaded(feed);
                }
            }

            Message::HomeFailed { generation, kind } => {
                if generation == self.home_gen && matches!(self.home, HomeState::Loading) {
                    self.home = HomeState::Error(kind);
                    let title = match kind {
                        SearchErrorKind::Network => "Can't reach YouTube Music",
                        SearchErrorKind::UnreadableResponse => "Home isn't working right now",
                    };
                    effects.push(Effect::Announce(title.to_string()));
                }
            }

            Message::SetHomeShelfExpanded { index, expanded } => {
                if expanded {
                    self.home_expanded.insert(index);
                } else {
                    self.home_expanded.remove(&index);
                }
            }

            Message::ForYouLoaded { generation, songs } => {
                if generation == self.account_gen && self.for_you == ForYouState::Loading {
                    // Quick picks takes the first slot, so expanded shelf indices no longer line up
                    self.home_expanded.clear();
                    self.for_you = ForYouState::Loaded(songs);
                }
            }

            Message::ForYouUnavailable { generation } => {
                if generation == self.account_gen && self.for_you == ForYouState::Loading {
                    self.for_you = ForYouState::Unavailable;
                }
            }

            Message::RequestSearchContinuation | Message::RetrySearchContinuation => {
                let is_retry = matches!(message, Message::RetrySearchContinuation);
                if let SearchState::Loaded {
                    next_page_token: Some(token),
                    continuation,
                    ..
                } = &mut self.search
                {
                    let can_start = if is_retry {
                        matches!(continuation, ContinuationState::Failed)
                    } else {
                        matches!(continuation, ContinuationState::Idle)
                    };
                    if can_start {
                        let token = token.clone();
                        *continuation = ContinuationState::Loading {
                            token: token.clone(),
                        };
                        effects.push(Effect::FetchSearchContinuation {
                            generation: self.search_gen,
                            token,
                        });
                    }
                }
            }

            Message::SearchFirstPageLoaded { generation, page } => {
                if generation != self.search_gen {
                    return effects;
                }
                if let SearchState::Loading { query } = &self.search {
                    let query = query.clone();
                    let announcement = if page.items.is_empty() {
                        "No songs found".to_string()
                    } else {
                        format!("{} songs", page.items.len())
                    };
                    self.search = SearchState::Loaded {
                        query,
                        results: page.items,
                        next_page_token: page.next_page_token,
                        continuation: ContinuationState::Idle,
                    };
                    effects.push(Effect::Announce(announcement));
                }
            }

            Message::SearchFirstPageFailed { generation, kind } => {
                if generation != self.search_gen {
                    return effects;
                }
                if let SearchState::Loading { query } = &self.search {
                    let query = query.clone();
                    self.search = SearchState::Error { query, kind };
                    let title = match kind {
                        SearchErrorKind::Network => "Can't reach YouTube Music",
                        SearchErrorKind::UnreadableResponse => "Search isn't working right now",
                    };
                    effects.push(Effect::Announce(title.to_string()));
                }
            }

            Message::SearchContinuationLoaded {
                generation,
                requested_token,
                page,
            } => {
                if generation != self.search_gen {
                    return effects;
                }
                if let SearchState::Loaded {
                    results,
                    next_page_token,
                    continuation,
                    ..
                } = &mut self.search
                {
                    if matches!(continuation, ContinuationState::Loading { token } if token == &requested_token)
                    {
                        results.extend(page.items);
                        *next_page_token = page.next_page_token;
                        *continuation = ContinuationState::Idle;
                    }
                }
            }

            Message::SearchContinuationFailed {
                generation,
                requested_token,
            } => {
                if generation != self.search_gen {
                    return effects;
                }
                if let SearchState::Loaded { continuation, .. } = &mut self.search {
                    if matches!(continuation, ContinuationState::Loading { token } if token == &requested_token)
                    {
                        *continuation = ContinuationState::Failed;
                    }
                }
            }

            Message::SearchMatchesLoaded { generation, matches } => {
                if generation == self.search_gen {
                    self.search_matches = matches;
                }
            }

            Message::OpenCatalog(request) => {
                if self.catalog.last().is_some_and(|view| view.shows(&request)) {
                    return effects;
                }
                self.catalog_gen.0 += 1;
                self.catalog.push(CatalogView {
                    generation: self.catalog_gen,
                    request: request.clone(),
                    content: CatalogContent::Loading,
                });
                effects.push(Effect::FetchCatalog { generation: self.catalog_gen, request });
            }

            Message::CatalogBack => {
                self.catalog.pop();
            }

            Message::RetryCatalog => {
                if matches!(self.catalog.last(), Some(CatalogView { content: CatalogContent::Error(_), .. })) {
                    self.reload_catalog(&mut effects);
                }
            }

            Message::PlayCatalog => {
                if let Some(CatalogView { content: CatalogContent::Loaded(page), .. }) = self.catalog.last()
                    && !page.songs.is_empty()
                {
                    let songs = page.songs.clone();
                    return self.update(Message::PlayNow(songs));
                }
            }

            Message::CatalogLoaded { generation, page } => {
                let is_top = self.catalog.last().is_some_and(|v| v.generation == generation);
                let Some(view) = self.catalog.iter_mut().find(|v| v.generation == generation) else {
                    return effects;
                };
                if view.content != CatalogContent::Loading {
                    return effects;
                }
                if is_top {
                    let count = page.songs.len();
                    let unit = if count == 1 { "song" } else { "songs" };
                    effects.push(Effect::Announce(format!("{}, {count} {unit}", page.target.title)));
                }
                view.content = CatalogContent::Loaded(page);
            }

            Message::CatalogFailed { generation, kind } => {
                if let Some(view) = self.catalog.iter_mut().find(|v| v.generation == generation)
                    && view.content == CatalogContent::Loading
                {
                    view.content = CatalogContent::Error(kind);
                }
            }

            Message::StartSignIn => {
                if matches!(self.account, AccountState::SigningIn) {
                    return effects;
                }
                self.clear_account_state();
                self.account = AccountState::SigningIn;
                effects.push(Effect::StartBrowserSignIn {
                    generation: self.account_gen,
                });
            }

            Message::CancelSignIn => {
                if matches!(self.account, AccountState::SigningIn) {
                    let canceled_gen = self.account_gen;
                    self.account_gen.0 += 1;
                    self.account = AccountState::SignedOut;
                    effects.push(Effect::CancelBrowserSignIn {
                        generation: canceled_gen,
                    });
                }
            }

            Message::RestoreSession { channel_name } => {
                if self.account_gen != AccountGeneration(0) {
                    return effects;
                }
                self.account_gen.0 += 1;
                self.connect_and_fetch_playlists(channel_name, &mut effects);
            }

            Message::SignInCompleted {
                generation,
                channel_name,
            } => {
                if generation != self.account_gen || !matches!(self.account, AccountState::SigningIn) {
                    return effects;
                }
                self.connect_and_fetch_playlists(channel_name, &mut effects);
            }

            Message::SignInTimedOut { generation } => {
                if generation != self.account_gen || !matches!(self.account, AccountState::SigningIn) {
                    return effects;
                }
                self.account = AccountState::TimedOut;
            }

            Message::SignInFailed {
                generation,
                message,
            } => {
                if generation != self.account_gen || !matches!(self.account, AccountState::SigningIn) {
                    return effects;
                }
                self.account = AccountState::SignedOut;
                self.set_banner(BannerKind::Error, message, None);
            }

            Message::AuthExpired { generation } => {
                if generation != self.account_gen {
                    return effects;
                }
                self.handle_auth_expired();
            }

            Message::QuotaExceeded { generation } => {
                if generation != self.account_gen {
                    return effects;
                }
                self.handle_quota_exceeded(&mut effects);
            }

            Message::Disconnect => {
                self.clear_account_state();
                self.account = AccountState::SignedOut;
                self.banner = None;
                effects.push(Effect::RevokeAndClearAccount);
            }

            Message::RetryLoadPlaylists => {
                if let AccountState::Connected { playlists, .. } = &mut self.account {
                    if matches!(playlists, PlaylistsLoadState::Failed) {
                        *playlists = PlaylistsLoadState::Loading {
                            items: Vec::new(),
                            next_page_token: None,
                        };
                        effects.push(Effect::FetchPlaylistsPage {
                            generation: self.account_gen,
                            page_token: None,
                        });
                    }
                }
            }

            Message::PlaylistsPageLoaded { generation, page } => {
                if generation != self.account_gen {
                    return effects;
                }
                if let AccountState::Connected { playlists, .. } = &mut self.account {
                    if let PlaylistsLoadState::Loading {
                        items,
                        next_page_token,
                    } = playlists
                    {
                        items.extend(page.items);
                        *next_page_token = page.next_page_token.clone();
                        if let Some(token) = page.next_page_token {
                            effects.push(Effect::FetchPlaylistsPage {
                                generation: self.account_gen,
                                page_token: Some(token),
                            });
                        } else {
                            let finished = std::mem::take(items);
                            *playlists = PlaylistsLoadState::Loaded(finished);
                        }
                    }
                }
            }

            Message::PlaylistsLoadFailed { generation } => {
                if generation != self.account_gen {
                    return effects;
                }
                if let AccountState::Connected { playlists, .. } = &mut self.account {
                    *playlists = PlaylistsLoadState::Failed;
                    effects.push(Effect::Announce("Couldn't load your playlists.".to_string()));
                }
            }

            Message::RequestPlaylistContinuation | Message::RetryPlaylistContinuation => {
                let is_retry = matches!(message, Message::RetryPlaylistContinuation);
                let SidebarSelection::Playlist(playlist_id) = &self.sidebar_selection else {
                    return effects;
                };
                let Some(cached) = self
                    .playlist_cache
                    .iter_mut()
                    .find(|p| &p.id == playlist_id)
                else {
                    return effects;
                };
                if cached.fetching {
                    return effects;
                }
                if let PlaylistContentState::Loaded {
                    next_page_token: Some(token),
                    continuation,
                    ..
                } = &mut cached.content
                {
                    let can_start = if is_retry {
                        matches!(continuation, ContinuationState::Failed)
                    } else {
                        matches!(continuation, ContinuationState::Idle)
                    };
                    if can_start {
                        let token = token.clone();
                        *continuation = ContinuationState::Loading {
                            token: token.clone(),
                        };
                        effects.push(Effect::FetchPlaylistEntries {
                            account_gen: self.account_gen,
                            view_gen: self.playlist_view_gen,
                            playlist_id: playlist_id.clone(),
                            page_token: Some(token),
                            min_items: 0,
                        });
                    }
                }
            }

            Message::PlaylistEntriesLoaded {
                account_gen,
                view_gen,
                playlist_id,
                page,
            } => {
                if account_gen != self.account_gen {
                    return effects;
                }

                let is_timeout_reload = self
                    .timed_out_reloads
                    .get(&playlist_id)
                    .is_some_and(|reload| reload.view_gen == view_gen);
                if is_timeout_reload {
                    if let Some(reload) = self.timed_out_reloads.remove(&playlist_id) {
                        let title = self.playlist_title(&playlist_id);
                        self.retryable_mutations
                            .insert(playlist_id.clone(), reload.mutation);
                        self.set_banner(
                            BannerKind::Warning,
                            format!(
                                "Couldn't confirm the change to \"{title}\". Check the reloaded playlist before trying again."
                            ),
                            Some(BannerAction::RetryPlaylistMutation {
                                playlist_id: playlist_id.clone(),
                            }),
                        );
                    }
                }

                if let Some(cached) = self
                    .playlist_cache
                    .iter_mut()
                    .find(|p| p.id == playlist_id && p.generation == view_gen)
                {
                    let complete = page.next_page_token.is_none();
                    let count = page.items.len();
                    cached.content = PlaylistContentState::Loaded {
                        entries: page.items,
                        next_page_token: page.next_page_token,
                        continuation: ContinuationState::Idle,
                    };
                    cached.last_read = Some(Instant::now());
                    cached.fetching = false;
                    if complete {
                        self.set_playlist_count(&playlist_id, count);
                    }
                }
            }

            Message::PlaylistEntriesFailed {
                account_gen,
                view_gen,
                playlist_id,
                error,
            } => {
                if account_gen != self.account_gen {
                    return effects;
                }
                if error == PlaylistLoadError::AuthExpired {
                    self.handle_auth_expired();
                    return effects;
                }
                if error == PlaylistLoadError::QuotaExceeded {
                    self.handle_quota_exceeded(&mut effects);
                }
                if self
                    .timed_out_reloads
                    .get(&playlist_id)
                    .is_some_and(|r| r.view_gen == view_gen)
                {
                    self.timed_out_reloads.remove(&playlist_id);
                }
                if let Some(cached) = self
                    .playlist_cache
                    .iter_mut()
                    .find(|p| p.id == playlist_id && p.generation == view_gen)
                {
                    cached.fetching = false;
                    cached.last_read = None;
                    if !matches!(cached.content, PlaylistContentState::Loaded { .. })
                        || error == PlaylistLoadError::NotFound
                    {
                        cached.content = PlaylistContentState::Error(error);
                    } else if error != PlaylistLoadError::QuotaExceeded
                        && self.sidebar_selection == SidebarSelection::Playlist(playlist_id)
                    {
                        self.set_banner(
                            BannerKind::Warning,
                            "Couldn't refresh this playlist. It still shows the last loaded songs.".into(),
                            None,
                        );
                    }
                }
            }

            Message::PlaylistContinuationLoaded {
                account_gen, view_gen, playlist_id, requested_token, page,
            } => {
                if account_gen != self.account_gen {
                    return effects;
                }
                let batch_page = self.playlist_playback.as_ref().is_some_and(|batch|
                    batch.view_gen == view_gen && batch.playlist_id == playlist_id && batch.token == requested_token
                );
                if batch_page {
                    let mut batch = self.playlist_playback.take().unwrap();
                    let songs = playable_songs(&page.items);
                    let anchor_removed = batch.after.is_some_and(|id| self.queue.entry(id).is_none());
                    if !anchor_removed {
                        batch.after = match batch.after {
                            Some(anchor) => self.queue.insert_after(anchor, songs),
                            None => self.start_playlist_batch(songs, &mut effects),
                        };
                        if let Some(next) = &page.next_page_token {
                            if batch.requested.insert(next.clone()) {
                                batch.token = next.clone();
                                self.playlist_playback = Some(batch);
                            }
                        }
                    }
                }
                if let Some(cached) = self
                    .playlist_cache
                    .iter_mut()
                    .find(|p| p.id == playlist_id && p.generation == view_gen)
                    && let PlaylistContentState::Loaded {
                        entries,
                        next_page_token,
                        continuation,
                    } = &mut cached.content
                    && next_page_token.as_ref() == Some(&requested_token)
                    && matches!(continuation, ContinuationState::Loading { token } if token == &requested_token)
                {
                    entries.extend(page.items);
                    *next_page_token = page.next_page_token;
                    *continuation = ContinuationState::Idle;
                    if next_page_token.is_none() {
                        let count = entries.len();
                        self.set_playlist_count(&playlist_id, count);
                    }
                }
                if batch_page {
                    self.fetch_next_playback_page(&mut effects);
                }
            }

            Message::PlaylistContinuationFailed {
                account_gen,
                view_gen,
                playlist_id,
                requested_token,
            } => {
                if account_gen == self.account_gen && self.playlist_playback.as_ref().is_some_and(|batch|
                    batch.view_gen == view_gen && batch.playlist_id == playlist_id && batch.token == requested_token)
                {
                    self.playlist_playback = None;
                    self.set_banner(BannerKind::Warning, "Couldn't queue the rest of this playlist. Try again later.".into(), None);
                }
                if account_gen == self.account_gen
                    && let Some(cached) = self
                        .playlist_cache
                        .iter_mut()
                        .find(|p| p.id == playlist_id && p.generation == view_gen)
                    && let PlaylistContentState::Loaded { continuation, .. } = &mut cached.content
                {
                    if matches!(continuation, ContinuationState::Loading { token } if token == &requested_token)
                    {
                        *continuation = ContinuationState::Failed;
                    }
                }
            }

            Message::OpenNewPlaylistSheet { source } => {
                if !self.can_write_playlists() {
                    return effects;
                }
                self.new_playlist_sheet = Some(NewPlaylistSheetState {
                    source,
                    name: String::new(),
                    submitting: false,
                    error: None,
                });
            }

            Message::UpdateNewPlaylistName(name) => {
                if let Some(sheet) = &mut self.new_playlist_sheet {
                    if !sheet.submitting {
                        sheet.name = name;
                        sheet.error = None;
                    }
                }
            }

            Message::CancelNewPlaylistSheet => {
                if self
                    .new_playlist_sheet
                    .as_ref()
                    .is_some_and(|sheet| !sheet.submitting)
                {
                    self.new_playlist_sheet = None;
                }
            }

            Message::SubmitNewPlaylist => {
                if !self.can_write_playlists() {
                    return effects;
                }
                let Some(sheet) = &mut self.new_playlist_sheet else {
                    return effects;
                };
                if sheet.submitting {
                    return effects;
                }
                let trimmed = sheet.name.trim().to_string();
                if trimmed.is_empty() {
                    sheet.error = Some("Enter a playlist name.".to_string());
                    return effects;
                }
                if trimmed.chars().count() > 150 {
                    sheet.error =
                        Some("The playlist name must be 150 characters or fewer.".to_string());
                    return effects;
                }
                sheet.submitting = true;
                sheet.error = None;
                effects.push(Effect::CreatePlaylist {
                    account_gen: self.account_gen,
                    title: trimmed,
                });
            }

            Message::CreatePlaylistSucceeded {
                account_gen,
                playlist,
            } => {
                if account_gen != self.account_gen {
                    return effects;
                }
                let source = self
                    .new_playlist_sheet
                    .take()
                    .map(|sheet| sheet.source)
                    .unwrap_or(NewPlaylistSource::Standalone);

                if let AccountState::Connected { playlists, .. } = &mut self.account {
                    match playlists {
                        PlaylistsLoadState::Loaded(list) => list.push(playlist.clone()),
                        PlaylistsLoadState::Loading { items, .. } => items.push(playlist.clone()),
                        PlaylistsLoadState::Failed => {
                            *playlists = PlaylistsLoadState::Loaded(vec![playlist.clone()]);
                        }
                    }
                }

                match source {
                    NewPlaylistSource::Standalone => {
                        self.sidebar_selection = SidebarSelection::Playlist(playlist.id.clone());
                        self.open_playlist(playlist.id, &mut effects);
                    }
                    NewPlaylistSource::AddSongs(songs) => {
                        if !songs.is_empty() {
                            self.enqueue_playlist_mutation(
                                playlist.id,
                                PlaylistMutationKind::AddVideos { songs },
                                &mut effects,
                            );
                        }
                    }
                }
            }

            Message::CreatePlaylistFailed { account_gen, error } => {
                if account_gen != self.account_gen {
                    return effects;
                }
                if error == CreatePlaylistError::AuthExpired {
                    self.new_playlist_sheet = None;
                    self.handle_auth_expired();
                    return effects;
                }
                if error == CreatePlaylistError::QuotaExceeded {
                    self.handle_quota_exceeded(&mut effects);
                }
                if let Some(sheet) = &mut self.new_playlist_sheet {
                    sheet.submitting = false;
                    sheet.error = Some(match error {
                        CreatePlaylistError::Network => {
                            "Couldn't create the playlist. Check your connection and try again."
                                .to_string()
                        }
                        CreatePlaylistError::QuotaExceeded => {
                            "yt-rust reached YouTube's daily request limit. Try again later."
                                .to_string()
                        }
                        CreatePlaylistError::Validation(msg) | CreatePlaylistError::Other(msg) => {
                            msg
                        }
                        CreatePlaylistError::AuthExpired => unreachable!(),
                    });
                }
            }

            Message::AddSongsToPlaylist { playlist_id, songs } => {
                if !self.can_write_playlists() || songs.is_empty() {
                    return effects;
                }
                self.enqueue_playlist_mutation(
                    playlist_id,
                    PlaylistMutationKind::AddVideos { songs },
                    &mut effects,
                );
            }

            Message::RemovePlaylistItems {
                playlist_id,
                item_ids,
            } => {
                if !self.can_write_playlists() || item_ids.is_empty() {
                    return effects;
                }
                self.enqueue_playlist_mutation(
                    playlist_id,
                    PlaylistMutationKind::RemoveItems { item_ids },
                    &mut effects,
                );
            }

            Message::PlaylistMutationSucceeded {
                added_entries,
                account_gen,
                mutation_id,
                playlist_id,
            } => {
                if account_gen != self.account_gen {
                    return effects;
                }
                let Some(completed) = self.finish_in_flight_mutation(&playlist_id, mutation_id)
                else {
                    return effects;
                };
                self.start_next_playlist_mutation(&playlist_id, &mut effects);

                match completed.kind {
                    PlaylistMutationKind::AddVideos { songs } => {
                        let count = songs.len();
                        let unit = if count == 1 { "song" } else { "songs" };
                        let title = self.playlist_title(&playlist_id);
                        effects.push(Effect::Announce(format!(
                            "Added {count} {unit} to \"{title}\""
                        )));
                        if let Some(entries) = self.complete_entries_mut(&playlist_id)
                            && added_entries.len() == count
                            && added_entries
                                .iter()
                                .enumerate()
                                .all(|(i, entry)| entry.position == entries.len() + i + 1)
                        {
                            entries.extend(added_entries);
                            let total = entries.len();
                            self.set_playlist_count(&playlist_id, total);
                        } else {
                            self.adjust_playlist_count(&playlist_id, count as i64);
                            self.invalidate_playlist(&playlist_id, &mut effects);
                        }
                    }
                    PlaylistMutationKind::RemoveItems { item_ids } => {
                        let removed_set: HashSet<PlaylistItemId> = item_ids.into_iter().collect();
                        let title = self.playlist_title(&playlist_id);
                        if let Some(entries) = self.complete_entries_mut(&playlist_id) {
                            entries.retain(|entry| !removed_set.contains(&entry.item_id));
                            for (idx, entry) in entries.iter_mut().enumerate() {
                                entry.position = idx + 1;
                            }
                            let total = entries.len();
                            self.set_playlist_count(&playlist_id, total);
                        } else {
                            self.adjust_playlist_count(&playlist_id, -(removed_set.len() as i64));
                            self.invalidate_playlist(&playlist_id, &mut effects);
                        }
                        let unit = if removed_set.len() == 1 {
                            "song"
                        } else {
                            "songs"
                        };
                        effects.push(Effect::Announce(format!(
                            "Removed {} {unit} from \"{title}\"",
                            removed_set.len()
                        )));
                    }
                }
            }

            Message::PlaylistMutationFailed {
                account_gen,
                mutation_id,
                playlist_id,
                error,
            } => {
                if account_gen != self.account_gen {
                    return effects;
                }
                let Some(failed) = self.finish_in_flight_mutation(&playlist_id, mutation_id) else {
                    return effects;
                };

                match error {
                    PlaylistMutationError::AuthExpired => {
                        self.handle_auth_expired();
                    }
                    PlaylistMutationError::QuotaExceeded => {
                        self.start_next_playlist_mutation(&playlist_id, &mut effects);
                        self.handle_quota_exceeded(&mut effects);
                    }
                    PlaylistMutationError::TimeoutAfterSubmit => {
                        self.start_next_playlist_mutation(&playlist_id, &mut effects);
                        let title = self.playlist_title(&playlist_id);
                        self.set_banner(BannerKind::Warning, format!("Checking \"{title}\"…"), None);

                        let view_gen = self.start_playlist_load(playlist_id.clone(), &mut effects);
                        self.timed_out_reloads.insert(
                            playlist_id.clone(),
                            TimedOutReload {
                                view_gen,
                                mutation: failed.kind,
                            },
                        );
                    }
                    PlaylistMutationError::Network | PlaylistMutationError::Other(_) => {
                        self.start_next_playlist_mutation(&playlist_id, &mut effects);
                        let title = self.playlist_title(&playlist_id);
                        let msg = match error {
                            PlaylistMutationError::Network => {
                                format!("Couldn't update \"{title}\". Check your connection and try again.")
                            }
                            PlaylistMutationError::Other(m) => m,
                            _ => unreachable!(),
                        };
                        self.set_banner(BannerKind::Error, msg, None);
                    }
                }
            }

            Message::PlaylistChanged {
                account_gen,
                playlist_id,
            } => {
                if account_gen == self.account_gen {
                    self.invalidate_playlist(&playlist_id, &mut effects);
                }
            }

            Message::RetryTimedOutPlaylistMutation { playlist_id } => {
                if !self.can_write_playlists() {
                    return effects;
                }
                if let Some(kind) = self.retryable_mutations.remove(&playlist_id) {
                    self.banner = None;
                    self.enqueue_playlist_mutation(playlist_id, kind, &mut effects);
                }
            }

            Message::PlayPlaylist => {
                let SidebarSelection::Playlist(id) = &self.sidebar_selection else {
                    return effects;
                };
                let Some(PlaylistContentState::Loaded { entries, next_page_token, continuation }) =
                    self.playlist_content() else {
                    return effects;
                };
                let id = id.clone();
                let next = next_page_token.clone();
                let loading = matches!(continuation, ContinuationState::Loading { .. });
                let songs = playable_songs(entries);
                let after = self.start_playlist_batch(songs, &mut effects);
                self.playlist_playback = next.map(|token| PlaylistPlayback {
                    playlist_id: id,
                    view_gen: self.playlist_view_gen,
                    after,
                    requested: HashSet::from([token.clone()]),
                    token,
                });
                if !loading {
                    self.fetch_next_playback_page(&mut effects);
                }
            }

            Message::PlayNow(songs) => {
                self.playlist_playback = None;
                let Some(entry_id) = self.queue.play_now(songs) else {
                    return effects;
                };
                self.load_and_play_entry(entry_id, &mut effects);
            }

            Message::PlayFromRow(row) => {
                self.playlist_playback = None;
                let (songs, start) = match (self.catalog.last(), &self.sidebar_selection) {
                    // an open artist or album page covers the sidebar view, so its rows win
                    (Some(view), _) => {
                        let CatalogContent::Loaded(page) = &view.content else {
                            return effects;
                        };
                        if row >= page.songs.len() {
                            return effects;
                        }
                        (page.songs.clone(), row)
                    }
                    (None, SidebarSelection::Home) => return effects,
                    (None, SidebarSelection::Search) => {
                        let SearchState::Loaded { results, .. } = &self.search else {
                            return effects;
                        };
                        if row >= results.len() {
                            return effects;
                        }
                        (results.clone(), row)
                    }
                    (None, SidebarSelection::Playlist(_)) => {
                        let Some(PlaylistContentState::Loaded { entries, .. }) = self.playlist_content()
                        else {
                            return effects;
                        };
                        let Some(entry) = entries.get(row) else {
                            return effects;
                        };
                        if !matches!(entry.kind, PlaylistItemKind::Playable(_)) {
                            return effects;
                        }
                        let start = entries[..row]
                            .iter()
                            .filter(|e| matches!(e.kind, PlaylistItemKind::Playable(_)))
                            .count();
                        (playable_songs(entries), start)
                    }
                };
                let Some(entry_id) = self.queue.replace_all(songs, start) else {
                    return effects;
                };
                self.load_and_play_entry(entry_id, &mut effects);
            }

            Message::PlayNext(songs) => {
                let was_empty = self.queue.is_empty();
                let added = self.queue.play_next(songs);
                if added.is_empty() {
                    return effects;
                }
                if was_empty {
                    self.player.status = PlaybackStatus::Stopped;
                    self.player.room_open = false;
                    self.player.position_secs = 0.0;
                    self.player.duration_secs = None;
                }
            }

            Message::AddToQueue(songs) => {
                let was_empty = self.queue.is_empty();
                let added = self.queue.add(songs);
                if added.is_empty() {
                    return effects;
                }
                if was_empty {
                    self.player.status = PlaybackStatus::Stopped;
                    self.player.room_open = false;
                    self.player.position_secs = 0.0;
                    self.player.duration_secs = None;
                }
            }

            Message::PlayQueueEntry(entry_id) => {
                if self.queue.select(entry_id).is_some() {
                    self.load_and_play_entry(entry_id, &mut effects);
                }
            }

            Message::MoveQueueEntry { id, to_index } => {
                self.queue.move_entry(id, to_index);
            }

            Message::RemoveFromQueue(ids) => {
                let was_active = matches!(
                    self.player.status,
                    PlaybackStatus::Playing | PlaybackStatus::Buffering
                );
                let outcome = self.queue.remove(&ids);
                if outcome.queue_became_empty {
                    self.player.load_gen.0 += 1;
                    self.player.active_load_ended = true;
                    self.player.status = PlaybackStatus::Stopped;
                    self.player.room_open = false;
                    self.player.position_secs = 0.0;
                    self.player.duration_secs = None;
                    self.player.notice = None;
                    if self.player.loaded {
                        effects.push(Effect::StopPlayer);
                    }
                } else if outcome.removed_current {
                    if let Some(new_id) = outcome.new_current {
                        self.player.notice = None;
                        if outcome.should_continue_playback && was_active {
                            self.load_and_play_entry(new_id, &mut effects);
                        } else if self.player.loaded {
                            self.cue_entry(new_id, false, &mut effects);
                        } else {
                            self.player.status = PlaybackStatus::Stopped;
                            self.player.room_open = false;
                            self.player.position_secs = 0.0;
                            self.player.duration_secs = None;
                        }
                    }
                }
            }

            Message::ClearQueue => {
                self.playlist_playback = None;
                self.queue.clear();
                self.player.load_gen.0 += 1;
                self.player.active_load_ended = true;
                self.player.status = PlaybackStatus::Stopped;
                self.player.room_open = false;
                self.player.position_secs = 0.0;
                self.player.duration_secs = None;
                self.player.notice = None;
                if self.player.loaded {
                    effects.push(Effect::StopPlayer);
                }
            }

            Message::OpenOnYouTube(video_id) => {
                if self
                    .queue
                    .current_entry()
                    .is_some_and(|entry| entry.song.video_id == video_id)
                    && matches!(
                        self.player.status,
                        PlaybackStatus::Playing | PlaybackStatus::Buffering
                    )
                {
                    self.player.status = PlaybackStatus::Paused;
                    effects.push(Effect::PausePlayer);
                }
                effects.push(Effect::OpenExternalUrl(format!(
                    "https://www.youtube.com/watch?v={}",
                    video_id.0
                )));
            }

            Message::PlayPause => {
                let Some(current) = self.queue.current_entry().cloned() else {
                    return effects;
                };
                match self.player.status {
                    PlaybackStatus::Playing | PlaybackStatus::Buffering => {
                        self.player.status = PlaybackStatus::Paused;
                        effects.push(Effect::PausePlayer);
                    }
                    PlaybackStatus::Paused => {
                        if !self.player.loaded || self.player.active_load_ended {
                            self.load_and_play_entry(current.id, &mut effects);
                        } else {
                            self.player.status = PlaybackStatus::Playing;
                            effects.push(Effect::PlayPlayer);
                        }
                    }
                    PlaybackStatus::Stopped => {
                        self.load_and_play_entry(current.id, &mut effects);
                    }
                }
            }

            Message::Next => {
                if let Some(next_id) = self.queue.advance(AdvanceCause::ExplicitNext) {
                    self.load_and_play_entry(next_id, &mut effects);
                }
            }

            Message::Previous => {
                // Like Spotify: a few seconds in, Previous restarts the track instead of going back.
                let restart = self.player.position_secs > 3.0 || self.queue.history().is_empty();
                if restart && self.queue.current_id().is_some() {
                    return self.update(Message::SeekTo(0.0));
                }
                if let Some(prev_id) = self.queue.previous() {
                    self.load_and_play_entry(prev_id, &mut effects);
                }
            }

            Message::ToggleShuffle => {
                self.queue.toggle_shuffle();
            }

            Message::SetShuffle(enabled) => {
                self.queue.set_shuffle(enabled);
            }

            Message::CycleRepeat => {
                self.queue.cycle_repeat();
            }

            Message::SetRepeat(mode) => {
                self.queue.set_repeat(mode);
            }

            Message::BeginSeek => {
                self.player.is_seeking = true;
            }

            Message::SeekTo(secs) => {
                let clamped = self.clamp_seek(secs);
                self.player.position_secs = clamped;
                if self.player.loaded {
                    effects.push(Effect::SeekPlayer { secs: clamped });
                }
            }

            Message::EndSeek(secs) => {
                self.player.is_seeking = false;
                let clamped = self.clamp_seek(secs);
                self.player.position_secs = clamped;
                if self.player.loaded {
                    effects.push(Effect::SeekPlayer { secs: clamped });
                }
            }

            Message::SeekBy(delta_secs) => {
                let clamped = self.clamp_seek(self.player.position_secs + delta_secs);
                self.player.position_secs = clamped;
                if self.player.loaded {
                    effects.push(Effect::SeekPlayer { secs: clamped });
                }
            }

            Message::SetVolume(vol) => {
                let clamped = vol.clamp(0.0, 1.0);
                self.player.volume = clamped;
                if self.player.loaded {
                    effects.push(Effect::SetPlayerVolume(clamped));
                }
            }

            Message::AdjustVolume(delta) => {
                let clamped = (self.player.volume + delta).clamp(0.0, 1.0);
                self.player.volume = clamped;
                if self.player.loaded {
                    effects.push(Effect::SetPlayerVolume(clamped));
                }
            }

            Message::ToggleQueue => {
                let target = !self.player.queue_open;
                self.set_queue_open(target, &mut effects);
            }

            Message::SetQueueOpen(visible) => {
                self.set_queue_open(visible, &mut effects);
            }

            Message::ToggleRoom => {
                let target = !self.player.room_open;
                self.set_room_open(target);
            }

            Message::SetRoomOpen(open) => {
                self.set_room_open(open);
            }

            Message::PlayerStateChanged { load_gen, status } => {
                if load_gen != self.player.load_gen {
                    return effects;
                }
                self.player.status = status;
                if status == PlaybackStatus::Playing {
                    self.player.active_load_ended = false;
                } else if status == PlaybackStatus::Stopped {
                    self.player.room_open = false;
                }
            }

            Message::PlayerProgress {
                load_gen,
                position_secs,
                duration_secs,
            } => {
                if load_gen != self.player.load_gen {
                    return effects;
                }
                if let Some(duration) = duration_secs {
                    self.player.duration_secs = Some(duration.max(0.0));
                }
                if !self.player.is_seeking {
                    self.player.position_secs = position_secs.max(0.0);
                }
            }

            Message::PlayerEnded { load_gen } => {
                if load_gen != self.player.load_gen || self.player.active_load_ended {
                    return effects;
                }
                self.player.active_load_ended = true;
                if let Some(next_id) = self.queue.advance(AdvanceCause::NaturalEnd) {
                    self.load_and_play_entry(next_id, &mut effects);
                } else {
                    self.player.status = PlaybackStatus::Stopped;
                    self.player.room_open = false;
                    self.player.position_secs = 0.0;
                }
            }

            Message::PlayerStreamResolved { load_gen, label } => {
                if load_gen == self.player.load_gen {
                    self.player.stream_label = Some(label);
                }
            }

            Message::PlayerFailed { load_gen, message } => {
                if load_gen != self.player.load_gen {
                    return effects;
                }
                if let Some(entry) = self.queue.current_entry() {
                    self.player.status = PlaybackStatus::Stopped;
                    self.player.room_open = false;
                    self.player.active_load_ended = true;
                    self.player.stream_label = None;
                    self.player.notice = Some(PlayerNotice::Unplayable {
                        video_id: entry.song.video_id.clone(),
                        message,
                    });
                }
            }

            Message::DismissBanner => {
                if let Some(Banner {
                    action: Some(BannerAction::RetryPlaylistMutation { playlist_id }),
                    ..
                }) = &self.banner
                {
                    self.retryable_mutations.remove(playlist_id);
                }
                self.banner = None;
            }
        }
        effects
    }

    fn start_playlist_batch(&mut self, songs: Vec<Song>, effects: &mut Vec<Effect>) -> Option<EntryId> {
        let count = songs.len();
        let first = self.queue.play_now(songs)?;
        let last = self.queue.entries()[self.queue.current_index()? + count - 1].id;
        self.load_and_play_entry(first, effects);
        Some(last)
    }

    fn fetch_next_playback_page(&mut self, effects: &mut Vec<Effect>) {
        let Some(batch) = &self.playlist_playback else { return };
        if let Some(cached) = self.playlist_cache.iter_mut().find(|p| p.id == batch.playlist_id && p.generation == batch.view_gen)
            && !cached.fetching
            && let PlaylistContentState::Loaded {
                continuation,
                next_page_token,
                ..
            } = &mut cached.content
            && next_page_token.as_ref() == Some(&batch.token)
        {
            if matches!(continuation, ContinuationState::Loading { .. }) {
                return;
            }
            *continuation = ContinuationState::Loading {
                token: batch.token.clone(),
            };
        }
        effects.push(Effect::FetchPlaylistEntries {
            account_gen: self.account_gen, view_gen: batch.view_gen,
            min_items: 0, playlist_id: batch.playlist_id.clone(), page_token: Some(batch.token.clone()),
        });
    }

    fn start_home_load(&mut self, effects: &mut Vec<Effect>) {
        self.home_gen.0 += 1;
        self.home = HomeState::Loading;
        effects.push(Effect::FetchHome {
            generation: self.home_gen,
        });
    }

    fn start_for_you(&mut self, effects: &mut Vec<Effect>) {
        self.for_you = ForYouState::Loading;
        effects.push(Effect::FetchForYou {
            generation: self.account_gen,
        });
    }

    fn start_search(&mut self, query: String, effects: &mut Vec<Effect>) {
        self.search_gen.0 += 1;
        self.search = SearchState::Loading {
            query: query.clone(),
        };
        self.search_matches.clear();
        effects.push(Effect::FetchSearchFirstPage {
            generation: self.search_gen,
            query: query.clone(),
        });
        effects.push(Effect::FetchSearchMatches {
            generation: self.search_gen,
            query,
        });
    }

    fn reload_catalog(&mut self, effects: &mut Vec<Effect>) {
        let Some(view) = self.catalog.last_mut() else {
            return;
        };
        self.catalog_gen.0 += 1;
        view.generation = self.catalog_gen;
        view.content = CatalogContent::Loading;
        effects.push(Effect::FetchCatalog {
            generation: self.catalog_gen,
            request: view.request.clone(),
        });
    }

    fn connect_and_fetch_playlists(
        &mut self,
        channel_name: Option<String>,
        effects: &mut Vec<Effect>,
    ) {
        self.account = AccountState::Connected {
            channel_name,
            playlists: PlaylistsLoadState::Loading {
                items: Vec::new(),
                next_page_token: None,
            },
        };
        if matches!(
            &self.banner,
            Some(Banner {
                action: Some(BannerAction::ReconnectAccount),
                ..
            })
        ) {
            self.banner = None;
        }
        effects.push(Effect::FetchPlaylistsPage {
            generation: self.account_gen,
            page_token: None,
        });
        self.start_for_you(effects);
    }

    pub fn playlist_content(&self) -> Option<&PlaylistContentState> {
        let SidebarSelection::Playlist(id) = &self.sidebar_selection else {
            return None;
        };
        self.playlist_cache
            .iter()
            .find(|p| &p.id == id)
            .map(|p| &p.content)
    }

    pub fn loaded_playlists(&self) -> impl Iterator<Item = &PlaylistContentState> {
        self.playlist_cache.iter().map(|p| &p.content)
    }

    fn complete_entries_mut(&mut self, id: &PlaylistId) -> Option<&mut Vec<PlaylistEntry>> {
        // a partial list still has a page token issued before the edit
        let cached = self
            .playlist_cache
            .iter_mut()
            .find(|p| &p.id == id && !p.fetching)?;
        match &mut cached.content {
            PlaylistContentState::Loaded {
                entries,
                next_page_token: None,
                ..
            } => Some(entries),
            _ => None,
        }
    }

    fn open_playlist(&mut self, id: PlaylistId, effects: &mut Vec<Effect>) {
        if let Some(index) = self.playlist_cache.iter().position(|p| p.id == id) {
            let cached = self.playlist_cache.remove(index).unwrap();
            let fresh = cached.fetching
                || cached
                    .last_read
                    .is_some_and(|t| t.elapsed() < PLAYLIST_FRESHNESS);
            self.playlist_view_gen = cached.generation;
            self.playlist_cache.push_front(cached);
            if fresh {
                return;
            }
        }
        self.start_playlist_load(id, effects);
    }

    fn invalidate_playlist(&mut self, id: &PlaylistId, effects: &mut Vec<Effect>) {
        if self.sidebar_selection == SidebarSelection::Playlist(id.clone()) {
            self.start_playlist_load(id.clone(), effects);
        } else {
            self.playlist_cache.retain(|p| &p.id != id);
        }
    }

    fn start_playlist_load(
        &mut self,
        id: PlaylistId,
        effects: &mut Vec<Effect>,
    ) -> PlaylistViewGeneration {
        self.next_playlist_generation += 1;
        let generation = PlaylistViewGeneration(self.next_playlist_generation);
        let mut min_items = 0;
        if let Some(cached) = self.playlist_cache.iter_mut().find(|p| p.id == id) {
            if let PlaylistContentState::Loaded {
                entries,
                continuation,
                ..
            } = &mut cached.content
            {
                min_items = entries.len();
                *continuation = ContinuationState::Idle;
            } else {
                cached.content = PlaylistContentState::Loading;
            }
            cached.generation = generation;
            cached.fetching = true;
        } else {
            if self.playlist_cache.len() == CACHED_PLAYLISTS {
                let oldest = self.playlist_cache.iter().rposition(|p| {
                    !matches!(&self.sidebar_selection, SidebarSelection::Playlist(id) if id == &p.id)
                }).expect("only one playlist can be selected");
                self.playlist_cache.remove(oldest);
            }
            self.playlist_cache.push_front(CachedPlaylist {
                id: id.clone(),
                generation,
                content: PlaylistContentState::Loading,
                last_read: None,
                fetching: true,
            });
        }
        if self.sidebar_selection == SidebarSelection::Playlist(id.clone()) {
            self.playlist_view_gen = generation;
        }
        effects.push(Effect::FetchPlaylistEntries {
            account_gen: self.account_gen,
            view_gen: generation,
            playlist_id: id,
            page_token: None,
            min_items,
        });
        generation
    }

    fn clear_account_state(&mut self) {
        self.playlist_playback = None;
        self.account_gen.0 += 1;
        if matches!(self.sidebar_selection, SidebarSelection::Playlist(_)) {
            self.sidebar_selection = SidebarSelection::Home;
        }
        self.playlist_cache.clear();
        self.new_playlist_sheet = None;
        self.for_you = ForYouState::SignedOut;
        self.playlist_queues.clear();
        self.timed_out_reloads.clear();
        self.retryable_mutations.clear();
    }

    fn handle_auth_expired(&mut self) {
        self.clear_account_state();
        self.account = AccountState::ReconnectRequired;
        self.set_banner(
            BannerKind::Error,
            "Reconnect your Google account to see your playlists.".to_string(),
            Some(BannerAction::ReconnectAccount),
        );
    }

    fn handle_quota_exceeded(&mut self, effects: &mut Vec<Effect>) {
        let message =
            "yt-rust reached YouTube's daily request limit. Try again later.".to_string();
        self.set_banner(BannerKind::Error, message.clone(), None);
        effects.push(Effect::Announce(message));
    }

    fn set_banner(&mut self, kind: BannerKind, message: String, action: Option<BannerAction>) {
        self.banner = Some(Banner {
            kind,
            message,
            action,
        });
    }

    fn playlist_title(&self, playlist_id: &PlaylistId) -> String {
        self.playlists()
            .iter()
            .find(|p| &p.id == playlist_id)
            .map(|p| p.title.clone())
            .unwrap_or_else(|| "Playlist".to_string())
    }

    fn playlist_summary_mut(&mut self, id: &PlaylistId) -> Option<&mut PlaylistSummary> {
        let AccountState::Connected { playlists, .. } = &mut self.account else {
            return None;
        };
        match playlists {
            PlaylistsLoadState::Loaded(items) | PlaylistsLoadState::Loading { items, .. } => {
                items.iter_mut().find(|p| &p.id == id)
            }
            PlaylistsLoadState::Failed => None,
        }
    }

    fn set_playlist_count(&mut self, id: &PlaylistId, total: usize) {
        if let Some(summary) = self.playlist_summary_mut(id) {
            summary.item_count = Some(total as u64);
        }
    }

    fn adjust_playlist_count(&mut self, id: &PlaylistId, delta: i64) {
        if let Some(count) = self
            .playlist_summary_mut(id)
            .and_then(|p| p.item_count.as_mut())
        {
            *count = count.saturating_add_signed(delta);
        }
    }

    fn enqueue_playlist_mutation(
        &mut self,
        playlist_id: PlaylistId,
        kind: PlaylistMutationKind,
        effects: &mut Vec<Effect>,
    ) {
        if !self.playlists().iter().any(|p| p.id == playlist_id && p.writable) {
            return;
        }
        // Each Data API write changes one occurrence. Track its outcome separately so a
        // retry of a multi-selection never resubmits the edits that already succeeded.
        let queue = self.playlist_queues.entry(playlist_id.clone()).or_default();
        let mut enqueue = |kind| {
            queue.pending.push_back(PendingPlaylistMutation {
                id: MutationId(self.next_mutation_id),
                kind,
            });
            self.next_mutation_id += 1;
        };
        match kind {
            PlaylistMutationKind::AddVideos { songs } => {
                for song in songs {
                    enqueue(PlaylistMutationKind::AddVideos { songs: vec![song] });
                }
            }
            PlaylistMutationKind::RemoveItems { item_ids } => {
                for item in item_ids {
                    enqueue(PlaylistMutationKind::RemoveItems { item_ids: vec![item] });
                }
            }
        }
        self.start_next_playlist_mutation(&playlist_id, effects);
    }

    fn finish_in_flight_mutation(
        &mut self,
        playlist_id: &PlaylistId,
        mutation_id: MutationId,
    ) -> Option<PendingPlaylistMutation> {
        let queue = self.playlist_queues.get_mut(playlist_id)?;
        if queue.in_flight.as_ref().is_some_and(|m| m.id == mutation_id) {
            queue.in_flight.take()
        } else {
            None
        }
    }

    fn start_next_playlist_mutation(
        &mut self,
        playlist_id: &PlaylistId,
        effects: &mut Vec<Effect>,
    ) {
        let started = if let Some(queue) = self.playlist_queues.get_mut(playlist_id) {
            if queue.in_flight.is_none() {
                queue.in_flight = queue.pending.pop_front();
                queue.in_flight.is_some()
            } else {
                false
            }
        } else {
            false
        };
        if started {
            self.emit_in_flight_mutation(playlist_id, effects);
        }
    }

    fn emit_in_flight_mutation(&self, playlist_id: &PlaylistId, effects: &mut Vec<Effect>) {
        let Some(mutation) = self
            .playlist_queues
            .get(playlist_id)
            .and_then(|queue| queue.in_flight.as_ref())
        else {
            return;
        };
        match &mutation.kind {
            PlaylistMutationKind::AddVideos { songs } => {
                effects.push(Effect::AddVideosToPlaylist {
                    account_gen: self.account_gen,
                    mutation_id: mutation.id,
                    playlist_id: playlist_id.clone(),
                    video_ids: songs.iter().map(|s| s.video_id.clone()).collect(),
                });
            }
            PlaylistMutationKind::RemoveItems { item_ids } => {
                effects.push(Effect::RemovePlaylistItems {
                    account_gen: self.account_gen,
                    mutation_id: mutation.id,
                    playlist_id: playlist_id.clone(),
                    item_ids: item_ids.clone(),
                });
            }
        }
    }

    fn set_queue_open(&mut self, visible: bool, effects: &mut Vec<Effect>) {
        if self.player.queue_open == visible {
            return;
        }
        self.player.queue_open = visible;
        effects.push(Effect::SetQueueOpen(visible));
    }

    fn set_room_open(&mut self, open: bool) {
        let allowed = open
            && self.queue.current_entry().is_some()
            && self.player.status != PlaybackStatus::Stopped;
        self.player.room_open = allowed;
    }

    fn load_and_play_entry(&mut self, entry_id: EntryId, effects: &mut Vec<Effect>) {
        self.cue_entry(entry_id, true, effects);
        if let Some(entry) = self.queue.entry(entry_id) {
            effects.push(Effect::Announce(format!("Playing \"{}\"", entry.song.title)));
        }
    }

    fn cue_entry(&mut self, entry_id: EntryId, autoplay: bool, effects: &mut Vec<Effect>) {
        let Some(entry) = self.queue.entry(entry_id).cloned() else {
            return;
        };
        self.player.load_gen.0 += 1;
        self.player.active_load_ended = false;
        self.player.loaded = true;
        self.player.notice = None;
        self.player.stream_label = None;
        self.player.position_secs = 0.0;
        self.player.duration_secs = entry.song.duration_secs.map(|d| d as f64);
        self.player.status = if autoplay {
            PlaybackStatus::Buffering
        } else {
            PlaybackStatus::Paused
        };
        effects.push(Effect::LoadVideo {
            load_gen: self.player.load_gen,
            entry_id: entry.id,
            video_id: entry.song.video_id,
            start_secs: 0,
            autoplay,
        });
    }

    fn clamp_seek(&self, secs: f64) -> f64 {
        let secs = secs.max(0.0);
        match self.player.duration_secs {
            Some(dur) => secs.min(dur.max(0.0)),
            None => secs,
        }
    }
}

fn playable_songs(entries: &[PlaylistEntry]) -> Vec<Song> {
    entries.iter().filter_map(|entry| match &entry.kind {
        PlaylistItemKind::Playable(song) => Some(song.clone()),
        PlaylistItemKind::Unavailable { .. } => None,
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BrowseId, CatalogKind, Credit};

    #[test]
    fn audio_keeps_playing_and_advances_with_the_now_playing_column_hidden() {
        let mut app = App::new(true);
        app.update(Message::PlayNow(vec![song("one", "First"), song("two", "Second")]));
        let load_gen = app.player.load_gen;
        assert!(app
            .update(Message::PlayerStateChanged { load_gen, status: PlaybackStatus::Playing })
            .is_empty());
        assert_eq!(
            app.update(Message::SetQueueOpen(false)),
            vec![]
        );
        assert_eq!(app.player.status, PlaybackStatus::Playing);

        let eff = app.update(Message::PlayerEnded { load_gen });
        assert_eq!(app.queue.current_entry().unwrap().song.title, "Second");
        assert!(matches!(eff[0], Effect::LoadVideo { autoplay: true, .. }));
    }

    #[test]
    fn home_load_drops_stale_replies_and_resets_expanded_shelves() {
        let mut app = App::new(true);
        assert_eq!(
            app.update(Message::LoadHome),
            vec![Effect::FetchHome { generation: HomeGeneration(1) }]
        );
        assert_eq!(app.home, HomeState::Loading);

        app.update(Message::LoadHome);
        app.update(Message::HomeLoaded { generation: HomeGeneration(1), feed: home_feed("Old") });
        assert_eq!(app.home, HomeState::Loading);

        app.update(Message::HomeLoaded { generation: HomeGeneration(2), feed: home_feed("Trending") });
        assert_eq!(app.home, HomeState::Loaded(home_feed("Trending")));

        app.update(Message::SetHomeShelfExpanded { index: 0, expanded: true });
        assert!(app.home_expanded.contains(&0));
        app.update(Message::SetHomeShelfExpanded { index: 0, expanded: false });
        assert!(app.home_expanded.is_empty());

        app.update(Message::SetHomeShelfExpanded { index: 1, expanded: true });
        app.update(Message::LoadHome);
        app.update(Message::HomeLoaded { generation: HomeGeneration(3), feed: home_feed("Trending") });
        assert!(app.home_expanded.is_empty());
    }

    #[test]
    fn home_failure_sets_error_once_and_ignores_late_replies() {
        let mut app = App::new(true);
        app.update(Message::LoadHome);
        let effects = app.update(Message::HomeFailed {
            generation: HomeGeneration(1),
            kind: SearchErrorKind::Network,
        });
        assert_eq!(app.home, HomeState::Error(SearchErrorKind::Network));
        assert_eq!(effects, vec![Effect::Announce("Can't reach YouTube Music".into())]);

        let late = app.update(Message::HomeFailed {
            generation: HomeGeneration(1),
            kind: SearchErrorKind::UnreadableResponse,
        });
        assert!(late.is_empty());
        app.update(Message::HomeLoaded { generation: HomeGeneration(1), feed: home_feed("Late") });
        assert_eq!(app.home, HomeState::Error(SearchErrorKind::Network));
    }

    #[test]
    fn launch_opens_home_and_an_idle_search_resolves_to_home() {
        let mut app = App::new(true);
        assert_eq!(app.sidebar_selection, SidebarSelection::Home);
        assert_eq!(app.window_title_and_subtitle(), ("Home".to_string(), None));

        assert!(app.update(Message::SelectSidebar(SidebarSelection::Search)).is_empty());
        assert_eq!(app.sidebar_selection, SidebarSelection::Home);

        app.update(Message::SubmitSearch("daft punk".into()));
        assert_eq!(app.sidebar_selection, SidebarSelection::Search);
        assert_eq!(
            app.update(Message::SelectSidebar(SidebarSelection::Home)),
            vec![Effect::FetchHome { generation: HomeGeneration(1) }]
        );
        app.update(Message::SelectSidebar(SidebarSelection::Search));
        assert_eq!(app.sidebar_selection, SidebarSelection::Search);
    }

    #[test]
    fn home_reloads_and_refetches_after_an_error_when_selected_again() {
        let mut app = App::new(true);
        app.update(Message::LoadHome);
        app.update(Message::HomeLoaded { generation: HomeGeneration(1), feed: home_feed("Trending") });
        assert_eq!(
            app.update(Message::Reload),
            vec![Effect::FetchHome { generation: HomeGeneration(2) }]
        );
        app.update(Message::HomeFailed {
            generation: HomeGeneration(2),
            kind: SearchErrorKind::Network,
        });
        app.update(Message::SubmitSearch("daft punk".into()));
        assert_eq!(
            app.update(Message::SelectSidebar(SidebarSelection::Home)),
            vec![Effect::FetchHome { generation: HomeGeneration(3) }]
        );
    }

    #[test]
    fn quick_picks_load_with_the_account_and_lead_the_home_feed() {
        let mut app = App::new(true);
        app.update(Message::LoadHome);
        app.update(Message::HomeLoaded { generation: HomeGeneration(1), feed: home_feed("Trending") });
        assert_eq!(app.for_you, ForYouState::SignedOut);

        let effects = app.update(Message::RestoreSession { channel_name: None });
        let generation = app.account_gen;
        assert!(effects.contains(&Effect::FetchForYou { generation }));
        assert_eq!(app.for_you, ForYouState::Loading);

        let picks = vec![ShelfSong { song: song("mix1", "Mix One"), detail: None }];
        app.update(Message::ForYouLoaded {
            generation: AccountGeneration(generation.0 + 1),
            songs: picks.clone(),
        });
        assert_eq!(app.for_you, ForYouState::Loading);

        app.update(Message::SetHomeShelfExpanded { index: 0, expanded: true });
        app.update(Message::ForYouLoaded { generation, songs: picks.clone() });
        assert!(app.home_expanded.is_empty());
        let feed = app.home_feed().expect("home is loaded");
        assert_eq!(
            feed.shelves[0],
            HomeShelf::Picks { title: "Quick picks".into(), songs: picks }
        );
        assert_eq!(feed.shelves[1].title(), "Trending");

        app.update(Message::Disconnect);
        assert_eq!(app.for_you, ForYouState::SignedOut);
        assert_eq!(app.home_feed().expect("home is loaded").shelves.len(), 1);
    }

    #[test]
    fn quick_picks_failure_leaves_explore_alone_and_reload_retries_it() {
        let mut app = App::new(true);
        app.update(Message::RestoreSession { channel_name: None });
        let generation = app.account_gen;
        app.update(Message::LoadHome);
        app.update(Message::HomeLoaded { generation: HomeGeneration(1), feed: home_feed("Trending") });
        assert!(app.update(Message::ForYouUnavailable { generation }).is_empty());
        assert_eq!(app.for_you, ForYouState::Unavailable);
        assert_eq!(app.home_feed().expect("home is loaded").shelves.len(), 1);

        let effects = app.update(Message::Reload);
        assert!(effects.contains(&Effect::FetchHome { generation: HomeGeneration(2) }));
        assert!(effects.contains(&Effect::FetchForYou { generation }));
    }

    fn home_feed(title: &str) -> HomeFeed {
        HomeFeed {
            shelves: vec![crate::model::HomeShelf::Ranked {
                title: title.to_string(),
                songs: vec![crate::model::ShelfSong { song: song("a", "A"), detail: None }],
            }],
        }
    }

    #[test]
    fn stream_label_tracks_the_current_load_only() {
        let mut app = App::new(true);
        app.update(Message::PlayNow(vec![song("one", "First"), song("two", "Second")]));
        let first = app.player.load_gen;
        app.update(Message::PlayerStreamResolved { load_gen: first, label: "Opus · 256 kbps · Premium".into() });
        assert_eq!(app.player.stream_label.as_deref(), Some("Opus · 256 kbps · Premium"));

        app.update(Message::Next);
        assert_eq!(app.player.stream_label, None);
        app.update(Message::PlayerStreamResolved { load_gen: first, label: "stale".into() });
        assert_eq!(app.player.stream_label, None);
    }

    fn song(id: &str, title: &str) -> Song {
        Song {
            video_id: VideoId(id.to_string()),
            title: title.to_string(),
            artists: vec![Credit::unlinked("Daft Punk")],
            thumbnail_url: None,
            album: Some(Credit::unlinked("Discovery")),
            duration_secs: Some(320),
        }
    }

    fn playlist(id: &str, title: &str, writable: bool) -> PlaylistSummary {
        PlaylistSummary {
            id: PlaylistId(id.to_string()),
            title: title.to_string(),
            privacy: PlaylistPrivacy::Private,
            thumbnail_url: None,
            item_count: Some(1),
            writable,
        }
    }

    #[test]
    fn play_from_search_row_queues_all_results_and_starts_at_the_row() {
        let mut app = App::default();
        app.update(Message::SubmitSearch("q".into()));
        app.search = SearchState::Loaded {
            query: "q".into(),
            results: vec![song("v1", "One"), song("v2", "Two"), song("v3", "Three")],
            next_page_token: None,
            continuation: ContinuationState::Idle,
        };

        let eff = app.update(Message::PlayFromRow(1));
        assert_eq!(app.queue.entries().len(), 3);
        assert_eq!(app.queue.current_entry().unwrap().song.title, "Two");
        assert!(!app.player.queue_open);
        assert!(!app.player.room_open);
        assert!(eff.iter().any(|e| matches!(e, Effect::LoadVideo { autoplay: true, .. })));
        assert!(app.queue.can_next());
        assert!(app.can_previous());

        assert!(app.update(Message::PlayFromRow(9)).is_empty());
        assert_eq!(app.queue.entries().len(), 3);
    }

    #[test]
    fn play_from_playlist_row_skips_unavailable_entries_when_picking_the_start() {
        let mut app = App::default();
        let playlist_id = PlaylistId("pl".into());
        app.update(Message::SelectSidebar(SidebarSelection::Playlist(
            playlist_id.clone(),
        )));
        app.update(Message::PlaylistEntriesLoaded {
            account_gen: app.account_gen,
            view_gen: app.playlist_view_gen,
            playlist_id,
            page: Page {
                items: vec![
                    playlist_entry("i1", "a", 1),
                    PlaylistEntry {
                        item_id: PlaylistItemId("i2".into()),
                        position: 2,
                        kind: PlaylistItemKind::Unavailable {
                            title: "Gone".into(),
                            reason: UnavailableReason::Deleted,
                            video_id: None,
                        },
                    },
                    playlist_entry("i3", "c", 3),
                    playlist_entry("i4", "d", 4),
                ],
                next_page_token: None,
            },
        });

        // Unavailable row is not playable, so nothing changes.
        assert!(app.update(Message::PlayFromRow(1)).is_empty());
        assert!(app.queue.is_empty());

        app.update(Message::PlayFromRow(2));
        assert_eq!(
            app.queue.entries().iter().map(|e| e.song.video_id.0.as_str()).collect::<Vec<_>>(),
            ["a", "c", "d"],
        );
        assert_eq!(app.queue.current_entry().unwrap().song.video_id.0, "c");
    }

    #[test]
    fn previous_restarts_past_three_seconds_and_seeks_without_reloading() {
        let mut app = App::default();
        app.update(Message::PlayNow(vec![song("v1", "One"), song("v2", "Two")]));
        app.update(Message::Next);
        app.player.position_secs = 10.0;

        let eff = app.update(Message::Previous);
        assert_eq!(eff, vec![Effect::SeekPlayer { secs: 0.0 }]);
        assert_eq!(app.queue.current_entry().unwrap().song.title, "Two");
        assert_eq!(app.player.position_secs, 0.0);
    }

    #[test]
    fn previous_within_three_seconds_goes_back_and_restarts_with_no_history() {
        let mut app = App::default();
        app.update(Message::PlayNow(vec![song("v1", "One"), song("v2", "Two")]));
        app.update(Message::Next);
        app.player.position_secs = 1.0;

        let eff = app.update(Message::Previous);
        assert_eq!(app.queue.current_entry().unwrap().song.title, "One");
        assert!(eff.iter().any(|e| matches!(e, Effect::LoadVideo { .. })));

        // Nothing to go back to, so Previous just restarts the first track.
        app.player.position_secs = 0.5;
        let eff = app.update(Message::Previous);
        assert_eq!(app.queue.current_entry().unwrap().song.title, "One");
        assert_eq!(eff, vec![Effect::SeekPlayer { secs: 0.0 }]);
    }

    fn playlist_entry(item_id: &str, video_id: &str, position: usize) -> PlaylistEntry {
        PlaylistEntry {
            item_id: PlaylistItemId(item_id.to_string()),
            position,
            kind: PlaylistItemKind::Playable(song(video_id, "Track")),
        }
    }

    #[test]
    fn search_generation_ignores_stale_first_page_and_continuation_replies() {
        let mut app = App::default();

        let eff1 = app.update(Message::SubmitSearch("first".to_string()));
        let gen1 = match &eff1[0] {
            Effect::FetchSearchFirstPage { generation, .. } => *generation,
            other => panic!("unexpected effect: {other:?}"),
        };

        // Load first page for gen1 and start its continuation.
        app.update(Message::SearchFirstPageLoaded {
            generation: gen1,
            page: Page {
                items: vec![song("v1", "First Page")],
                next_page_token: Some("tok1".to_string()),
            },
        });
        app.update(Message::RequestSearchContinuation);

        // Submit a new query before gen1's continuation returns.
        let eff2 = app.update(Message::SubmitSearch("second".to_string()));
        let gen2 = match &eff2[0] {
            Effect::FetchSearchFirstPage { generation, .. } => *generation,
            other => panic!("unexpected effect: {other:?}"),
        };
        assert_ne!(gen1, gen2);
        assert!(matches!(app.search, SearchState::Loading { .. }));

        // Late continuation from gen1 is ignored.
        let stale_cont = app.update(Message::SearchContinuationLoaded {
            generation: gen1,
            requested_token: "tok1".to_string(),
            page: Page {
                items: vec![song("v_old", "Stale Continuation")],
                next_page_token: None,
            },
        });
        assert!(stale_cont.is_empty());
        assert!(matches!(app.search, SearchState::Loading { .. }));

        // First page from gen2 arrives, then late first page from gen1 is ignored.
        app.update(Message::SearchFirstPageLoaded {
            generation: gen2,
            page: Page {
                items: vec![song("v2", "Second Query")],
                next_page_token: None,
            },
        });
        app.update(Message::SearchFirstPageLoaded {
            generation: gen1,
            page: Page {
                items: vec![song("v_old2", "Late First")],
                next_page_token: None,
            },
        });

        match &app.search {
            SearchState::Loaded { query, results, .. } => {
                assert_eq!(query, "second");
                assert_eq!(results.len(), 1);
                assert_eq!(results[0].video_id, VideoId("v2".to_string()));
            }
            other => panic!("unexpected search state: {other:?}"),
        }
    }

    fn catalog_target(kind: CatalogKind, id: &str, title: &str) -> CatalogTarget {
        CatalogTarget {
            kind,
            browse_id: BrowseId(id.to_string()),
            title: title.to_string(),
            subtitle: None,
            thumbnail_url: None,
        }
    }

    fn fetched_catalog(effects: &[Effect]) -> (CatalogGeneration, CatalogRequest) {
        match effects {
            [Effect::FetchCatalog { generation, request }] => (*generation, request.clone()),
            other => panic!("expected one catalog fetch, got {other:?}"),
        }
    }

    #[test]
    fn search_matches_arrive_beside_songs_and_drop_when_stale() {
        let mut app = App::default();
        let effects = app.update(Message::SubmitSearch("daft punk".to_string()));
        let first = app.search_gen;
        assert!(effects.contains(&Effect::FetchSearchMatches { generation: first, query: "daft punk".to_string() }));

        let artist = catalog_target(CatalogKind::Artist, "UC_daft", "Daft Punk");
        app.update(Message::SearchMatchesLoaded { generation: first, matches: vec![artist.clone()] });
        assert_eq!(app.search_matches, vec![artist.clone()]);

        app.update(Message::SubmitSearch("discovery".to_string()));
        assert!(app.search_matches.is_empty());
        app.update(Message::SearchMatchesLoaded { generation: first, matches: vec![artist] });
        assert!(app.search_matches.is_empty());
    }

    #[test]
    fn catalog_pages_stack_over_search_and_back_restores_the_results() {
        let mut app = App::default();
        app.update(Message::SubmitSearch("daft punk".to_string()));
        app.update(Message::SearchFirstPageLoaded {
            generation: app.search_gen,
            page: Page { items: vec![song("v1", "One More Time")], next_page_token: Some("tok".to_string()) },
        });
        let search_before = app.search.clone();

        let artist = CatalogRequest::Browse(catalog_target(CatalogKind::Artist, "UC_daft", "Daft Punk"));
        let (artist_gen, request) = fetched_catalog(&app.update(Message::OpenCatalog(artist.clone())));
        assert_eq!(request, artist);
        assert_eq!(app.window_title_and_subtitle(), ("Daft Punk".to_string(), Some("Artist".to_string())));

        let album = CatalogRequest::Lookup {
            kind: CatalogKind::Album,
            name: "Discovery".to_string(),
            artist: Some("Daft Punk".to_string()),
        };
        let (album_gen, _) = fetched_catalog(&app.update(Message::OpenCatalog(album)));
        let tracks = vec![song("a1", "One More Time"), song("a2", "Aerodynamic"), song("a3", "Digital Love")];
        let page = CatalogPage {
            target: catalog_target(CatalogKind::Album, "MPREb_discovery", "Discovery"),
            songs: tracks.clone(),
        };
        app.update(Message::CatalogLoaded { generation: album_gen, page: page.clone() });
        assert_eq!(app.catalog.len(), 2);
        assert_eq!(app.catalog[1].content, CatalogContent::Loaded(page));

        let same = CatalogRequest::Browse(catalog_target(CatalogKind::Album, "MPREb_discovery", "Discovery"));
        assert!(app.update(Message::OpenCatalog(same)).is_empty());

        app.update(Message::PlayCatalog);
        let queued: Vec<&str> = app.queue.entries().iter().map(|e| e.song.video_id.0.as_str()).collect();
        assert_eq!(queued, ["a1", "a2", "a3"]);

        app.update(Message::CatalogFailed { generation: artist_gen, kind: CatalogErrorKind::Network });
        assert_eq!(app.catalog[0].content, CatalogContent::Error(CatalogErrorKind::Network));

        app.update(Message::CatalogBack);
        let (retry_gen, _) = fetched_catalog(&app.update(Message::RetryCatalog));
        assert_ne!(retry_gen, artist_gen);
        app.update(Message::CatalogLoaded {
            generation: artist_gen,
            page: CatalogPage { target: catalog_target(CatalogKind::Artist, "UC_daft", "Daft Punk"), songs: Vec::new() },
        });
        assert_eq!(app.catalog[0].content, CatalogContent::Loading);

        app.update(Message::CatalogBack);
        assert!(app.catalog.is_empty());
        assert_eq!(app.search, search_before);
        assert_eq!(app.window_title_and_subtitle().0, "Songs");
    }

    #[test]
    fn playing_a_row_on_a_catalog_page_ignores_the_list_behind_it() {
        let mut app = App::default();
        app.update(Message::SubmitSearch("daft punk".to_string()));
        app.update(Message::SearchFirstPageLoaded {
            generation: app.search_gen,
            page: Page { items: vec![song("v1", "Search One"), song("v2", "Search Two")], next_page_token: None },
        });
        let album = catalog_target(CatalogKind::Album, "MPREb_discovery", "Discovery");
        app.update(Message::OpenCatalog(CatalogRequest::Browse(album.clone())));
        assert!(app.update(Message::PlayFromRow(1)).is_empty());
        assert!(app.queue.is_empty());

        let songs = vec![song("a1", "One More Time"), song("a2", "Aerodynamic"), song("a3", "Digital Love")];
        app.update(Message::CatalogLoaded { generation: app.catalog_gen, page: CatalogPage { target: album, songs } });
        app.update(Message::PlayFromRow(1));
        let queued: Vec<&str> = app.queue.entries().iter().map(|e| e.song.video_id.0.as_str()).collect();
        assert_eq!(queued, ["a1", "a2", "a3"]);
        assert_eq!(app.queue.current_entry().unwrap().song.video_id.0, "a2");
        assert!(app.update(Message::PlayFromRow(3)).is_empty());

        app.update(Message::CatalogBack);
        app.update(Message::PlayFromRow(1));
        assert_eq!(app.queue.current_entry().unwrap().song.video_id.0, "v2");
    }

    #[test]
    fn new_search_or_sidebar_pick_closes_catalog_pages() {
        let mut app = App::default();
        let artist = CatalogRequest::Browse(catalog_target(CatalogKind::Artist, "UC_daft", "Daft Punk"));
        app.update(Message::OpenCatalog(artist.clone()));
        app.update(Message::SelectSidebar(SidebarSelection::Search));
        assert!(app.catalog.is_empty());

        app.update(Message::OpenCatalog(artist));
        let effects = app.update(Message::SubmitSearch("justice".to_string()));
        assert!(app.catalog.is_empty());
        assert!(matches!(effects[0], Effect::FetchSearchFirstPage { .. }));
    }

    #[test]
    fn search_continuation_allows_only_one_in_flight_and_checks_token() {
        let mut app = App::default();
        app.update(Message::SubmitSearch("daft".to_string()));
        let generation = app.search_gen;
        app.update(Message::SearchFirstPageLoaded {
            generation,
            page: Page {
                items: vec![song("v1", "One")],
                next_page_token: Some("page2".to_string()),
            },
        });

        let eff1 = app.update(Message::RequestSearchContinuation);
        assert_eq!(
            eff1,
            vec![Effect::FetchSearchContinuation {
                generation,
                token: "page2".to_string()
            }]
        );
        // Duplicate scroll-to-bottom request while in flight is ignored.
        let eff2 = app.update(Message::RequestSearchContinuation);
        assert!(eff2.is_empty());

        // Mismatched token is ignored.
        app.update(Message::SearchContinuationLoaded {
            generation,
            requested_token: "wrong_token".to_string(),
            page: Page {
                items: vec![song("v99", "Wrong")],
                next_page_token: None,
            },
        });
        match &app.search {
            SearchState::Loaded { results, .. } => assert_eq!(results.len(), 1),
            other => panic!("unexpected search state: {other:?}"),
        }

        // Matching token appends in order.
        app.update(Message::SearchContinuationLoaded {
            generation,
            requested_token: "page2".to_string(),
            page: Page {
                items: vec![song("v2", "Two")],
                next_page_token: None,
            },
        });
        match &app.search {
            SearchState::Loaded {
                results,
                next_page_token,
                continuation,
                ..
            } => {
                assert_eq!(results.len(), 2);
                assert_eq!(results[1].video_id, VideoId("v2".to_string()));
                assert_eq!(*next_page_token, None);
                assert_eq!(*continuation, ContinuationState::Idle);
            }
            other => panic!("unexpected search state: {other:?}"),
        }
    }

    #[test]
    fn rapid_next_ignores_late_end_event_and_deduplicates_end_events() {
        let mut app = App::default();
        let s1 = song("v1", "Track 1");
        let s2 = song("v2", "Track 2");
        app.update(Message::PlayNow(vec![s1]));
        app.update(Message::AddToQueue(vec![s2]));

        let load_gen_1 = app.player.load_gen;
        assert_eq!(app.queue.current_entry().unwrap().song.title, "Track 1");

        // Rapid Next moves to Track 2 with a new LoadGeneration.
        app.update(Message::Next);
        let load_gen_2 = app.player.load_gen;
        assert_ne!(load_gen_1, load_gen_2);
        assert_eq!(app.queue.current_entry().unwrap().song.title, "Track 2");

        // Late PlayerEnded for Track 1 must be ignored.
        let late = app.update(Message::PlayerEnded {
            load_gen: load_gen_1,
        });
        assert!(late.is_empty());
        assert_eq!(app.queue.current_entry().unwrap().song.title, "Track 2");

        // Natural end for Track 2 at end of queue stops playback, keeping Track 2 current.
        app.update(Message::PlayerEnded {
            load_gen: load_gen_2,
        });
        assert_eq!(app.player.status, PlaybackStatus::Stopped);
        assert_eq!(app.queue.current_entry().unwrap().song.title, "Track 2");

        // Duplicate PlayerEnded for load_gen_2 is deduplicated even though Repeat One is turned on after.
        app.update(Message::SetRepeat(RepeatMode::One));
        let dup = app.update(Message::PlayerEnded {
            load_gen: load_gen_2,
        });
        assert!(dup.is_empty());
        assert_eq!(app.player.status, PlaybackStatus::Stopped);
    }

    #[test]
    fn empty_queue_play_next_and_add_open_nothing_without_loading_audio() {
        let mut app = App::default();
        assert!(!app.player.queue_open);
        assert!(!app.player.room_open);
        assert!(!app.player.loaded);

        let eff = app.update(Message::AddToQueue(vec![song("v1", "First")]));
        assert!(!app.player.queue_open);
        assert!(!app.player.room_open);
        assert!(!app.player.loaded);
        assert_eq!(app.player.status, PlaybackStatus::Stopped);
        assert_eq!(app.queue.current_entry().unwrap().song.title, "First");
        assert!(eff.is_empty());

        // Play loads the current entry without opening the queue or room.
        let play_eff = app.update(Message::PlayPause);
        assert!(app.player.loaded);
        assert!(!app.player.queue_open);
        assert!(!app.player.room_open);
        assert_eq!(app.player.status, PlaybackStatus::Buffering);
        assert!(matches!(play_eff[0], Effect::LoadVideo { autoplay: true, .. }));
    }

    #[test]
    fn playlist_navigation_shares_inflight_pages_and_refreshes_the_visible_prefix() {
        let mut app = App::default();
        app.update(Message::RestoreSession { channel_name: None });
        let account_gen = app.account_gen;
        let id = PlaylistId("drive".into());
        let select = Message::SelectSidebar(SidebarSelection::Playlist(id.clone()));
        let first = playlist_entry("first", "duplicate", 1);
        let second = playlist_entry("second", "duplicate", 2);
        assert!(matches!(
            app.update(select.clone()).as_slice(),
            [Effect::FetchPlaylistEntries { .. }]
        ));
        let cold = app.playlist_view_gen;
        app.update(Message::SelectSidebar(SidebarSelection::Search));
        assert!(app.update(select.clone()).is_empty());
        app.update(Message::PlaylistEntriesLoaded {
            account_gen,
            view_gen: cold,
            playlist_id: id.clone(),
            page: Page {
                items: vec![first.clone()],
                next_page_token: Some("next".into()),
            },
        });
        assert_eq!(app.update(Message::RequestPlaylistContinuation).len(), 1);
        app.update(Message::SelectSidebar(SidebarSelection::Search));
        app.update(Message::PlaylistContinuationLoaded {
            account_gen,
            view_gen: cold,
            playlist_id: id.clone(),
            requested_token: "next".into(),
            page: Page {
                items: vec![second.clone()],
                next_page_token: None,
            },
        });
        assert!(app.update(select.clone()).is_empty());
        let loaded = app.playlist_content().cloned();
        assert!(
            matches!(&loaded, Some(PlaylistContentState::Loaded { entries, .. }) if entries == &[first.clone(), second.clone()])
        );

        app.update(Message::SelectSidebar(SidebarSelection::Search));
        app.playlist_cache.front_mut().unwrap().last_read =
            Some(Instant::now() - PLAYLIST_FRESHNESS);
        assert!(matches!(
            app.update(select).as_slice(),
            [Effect::FetchPlaylistEntries { min_items: 2, .. }]
        ));
        assert_eq!(app.playlist_content(), loaded.as_ref());
        let refresh = app.playlist_view_gen;
        app.update(Message::PlaylistEntriesFailed {
            account_gen,
            view_gen: refresh,
            playlist_id: id.clone(),
            error: PlaylistLoadError::Network,
        });
        assert_eq!(app.playlist_content(), loaded.as_ref());
        app.update(Message::Reload);
        let reordered = vec![
            playlist_entry("second", "duplicate", 1),
            playlist_entry("first", "duplicate", 2),
        ];
        app.update(Message::PlaylistEntriesLoaded {
            account_gen,
            view_gen: app.playlist_view_gen,
            playlist_id: id.clone(),
            page: Page {
                items: reordered.clone(),
                next_page_token: None,
            },
        });
        app.update(Message::PlaylistEntriesLoaded {
            account_gen,
            view_gen: refresh,
            playlist_id: id,
            page: Page {
                items: vec![],
                next_page_token: None,
            },
        });
        assert!(
            matches!(app.playlist_content(), Some(PlaylistContentState::Loaded { entries, .. }) if entries == &reordered)
        );
    }

    #[test]
    fn confirmed_edit_patches_an_inactive_playlist_and_disconnect_forgets_it() {
        let mut app = App::default();
        app.update(Message::RestoreSession { channel_name: None });
        let account_gen = app.account_gen;
        let id = PlaylistId("drive".into());
        app.update(Message::PlaylistsPageLoaded {
            generation: account_gen,
            page: Page {
                items: vec![playlist("drive", "Drive", true)],
                next_page_token: None,
            },
        });
        let select = Message::SelectSidebar(SidebarSelection::Playlist(id.clone()));
        app.update(select.clone());
        let first = playlist_entry("one", "dup", 1);
        let second = playlist_entry("two", "dup", 2);
        app.update(Message::PlaylistEntriesLoaded {
            account_gen,
            view_gen: app.playlist_view_gen,
            playlist_id: id.clone(),
            page: Page {
                items: vec![first],
                next_page_token: None,
            },
        });
        app.update(Message::SelectSidebar(SidebarSelection::Search));
        let effects = app.update(Message::AddSongsToPlaylist {
            playlist_id: id.clone(),
            songs: vec![song("dup", "Duplicate")],
        });
        let [Effect::AddVideosToPlaylist { mutation_id, .. }] = effects.as_slice() else {
            panic!("missing add")
        };
        let effects = app.update(Message::PlaylistMutationSucceeded {
            account_gen,
            mutation_id: *mutation_id,
            playlist_id: id.clone(),
            added_entries: vec![second.clone()],
        });
        assert!(matches!(effects.as_slice(), [Effect::Announce(_)]));
        assert!(app.update(select.clone()).is_empty());
        assert!(
            matches!(app.playlist_content(), Some(PlaylistContentState::Loaded { entries, .. }) if entries.len() == 2 && entries[1] == second)
        );
        app.update(Message::Disconnect);
        assert!(app.playlist_cache.is_empty());
        assert!(matches!(
            app.update(select).as_slice(),
            [Effect::FetchPlaylistEntries { .. }]
        ));
    }

    #[test]
    fn playlist_play_continues_after_navigation_and_keeps_the_existing_queue_tail() {
        let mut app = App::default();
        let playlist_id = PlaylistId("drive".into());
        app.update(Message::PlayNow(vec![song("one", "Current"), song("tail", "Tail")]));
        app.update(Message::SelectSidebar(SidebarSelection::Playlist(playlist_id.clone())));
        let view_gen = app.playlist_view_gen;
        app.update(Message::PlaylistEntriesLoaded {
            playlist_id: playlist_id.clone(),
            account_gen: app.account_gen,
            view_gen,
            page: Page {
                items: vec![playlist_entry("first", "duplicate", 1)],
                next_page_token: Some("page2".into()),
            },
        });
        let effects = app.update(Message::PlayPlaylist);
        assert!(effects.iter().any(|effect| matches!(effect, Effect::LoadVideo { autoplay:true, .. })));
        assert!(effects.iter().any(|effect| matches!(effect, Effect::FetchPlaylistEntries { page_token: Some(t), .. } if t == "page2")));
        app.update(Message::SelectSidebar(SidebarSelection::Search));
        app.update(Message::PlaylistContinuationLoaded {
            playlist_id, account_gen: app.account_gen, view_gen, requested_token: "page2".into(),
            page: Page { items: vec![playlist_entry("second", "duplicate", 2)], next_page_token: None },
        });
        assert_eq!(
            app.queue.entries().iter().map(|entry| entry.song.video_id.0.as_str()).collect::<Vec<_>>(),
            ["one", "duplicate", "duplicate", "tail"],
        );
        assert!(app.playlist_content().is_none());
    }

    #[test]
    fn toggling_queue_keeps_playing_and_play_leaves_queue_and_room_alone() {
        let mut app = App::default();
        app.update(Message::PlayNow(vec![song("v1", "One")]));
        let load_gen = app.player.load_gen;
        app.update(Message::PlayerStateChanged {
            load_gen,
            status: PlaybackStatus::Playing,
        });
        assert!(!app.player.queue_open);
        assert!(!app.player.room_open);

        let open_eff = app.update(Message::ToggleQueue);
        assert!(app.player.queue_open);
        assert_eq!(open_eff, vec![Effect::SetQueueOpen(true)]);

        let hide_eff = app.update(Message::ToggleQueue);
        assert!(!app.player.queue_open);
        assert_eq!(app.player.status, PlaybackStatus::Playing);
        assert_eq!(hide_eff, vec![Effect::SetQueueOpen(false)]);

        app.update(Message::PlayPause);
        assert_eq!(app.player.status, PlaybackStatus::Paused);
        let resume_eff = app.update(Message::PlayPause);
        assert!(!app.player.queue_open);
        assert!(!app.player.room_open);
        assert_eq!(app.player.status, PlaybackStatus::Playing);
        assert_eq!(resume_eff, vec![Effect::PlayPlayer]);
    }

    #[test]
    fn room_requires_active_entry_and_closes_when_queue_empties_or_stops() {
        let mut app = App::default();
        app.update(Message::ToggleRoom);
        assert!(!app.player.room_open);

        app.update(Message::AddToQueue(vec![song("v1", "One")]));
        app.update(Message::SetRoomOpen(true));
        assert!(!app.player.room_open);

        app.update(Message::PlayNow(vec![song("v1", "One"), song("v2", "Two")]));
        let load_gen = app.player.load_gen;
        app.update(Message::ToggleRoom);
        assert!(app.player.room_open);

        app.update(Message::PlayerStateChanged {
            load_gen,
            status: PlaybackStatus::Paused,
        });
        assert!(app.player.room_open);

        app.update(Message::PlayerStateChanged {
            load_gen,
            status: PlaybackStatus::Stopped,
        });
        assert!(!app.player.room_open);

        app.update(Message::PlayerStateChanged {
            load_gen,
            status: PlaybackStatus::Playing,
        });
        app.update(Message::SetRoomOpen(true));
        assert!(app.player.room_open);
        app.update(Message::ClearQueue);
        assert!(!app.player.room_open);

        app.update(Message::PlayNow(vec![song("v3", "Three")]));
        let lg2 = app.player.load_gen;
        app.update(Message::SetRoomOpen(true));
        app.update(Message::PlayerFailed {
            load_gen: lg2,
            message: "blocked".into(),
        });
        assert!(!app.player.room_open);

        app.update(Message::ClearQueue);
        app.update(Message::PlayNow(vec![song("v4", "Four")]));
        let lg3 = app.player.load_gen;
        app.update(Message::SetRoomOpen(true));
        app.update(Message::PlayerEnded { load_gen: lg3 });
        assert!(!app.player.room_open);

        app.update(Message::ClearQueue);
        app.update(Message::PlayNow(vec![song("v5", "Five")]));
        let id = app.queue.current_id().unwrap();
        app.update(Message::SetRoomOpen(true));
        app.update(Message::RemoveFromQueue(vec![id]));
        assert!(!app.player.room_open);
    }

    #[test]
    fn move_queue_entry_reorders_without_changing_playback_or_current() {
        let mut app = App::default();
        app.update(Message::PlayNow(vec![
            song("v1", "One"),
            song("v2", "Two"),
            song("v3", "Three"),
        ]));
        let lg = app.player.load_gen;
        app.update(Message::PlayerStateChanged {
            load_gen: lg,
            status: PlaybackStatus::Playing,
        });
        app.update(Message::SetShuffle(true));
        let current_before = app.queue.current_id();
        let third_id = app.queue.entries()[2].id;

        let eff = app.update(Message::MoveQueueEntry {
            id: third_id,
            to_index: 1,
        });
        assert!(eff.is_empty());
        assert_eq!(app.queue.current_id(), current_before);
        assert_eq!(app.player.status, PlaybackStatus::Playing);
        assert!(app.queue.shuffle());
        assert_eq!(app.queue.entries()[1].id, third_id);
        assert_eq!(app.queue.entries()[2].song.title, "Two");
    }

    #[test]
    fn account_generation_drops_stale_replies_after_disconnect_and_keeps_queue() {
        let mut app = App::default();
        app.update(Message::PlayNow(vec![song("v1", "Playing Song")]));

        let sign_in_eff = app.update(Message::StartSignIn);
        let gen1 = match &sign_in_eff[0] {
            Effect::StartBrowserSignIn { generation } => *generation,
            other => panic!("unexpected effect: {other:?}"),
        };
        app.update(Message::SignInCompleted {
            generation: gen1,
            channel_name: Some("Andrew".to_string()),
        });
        app.update(Message::PlaylistsPageLoaded {
            generation: gen1,
            page: Page {
                items: vec![playlist("pl1", "Drive", true)],
                next_page_token: None,
            },
        });
        app.update(Message::SelectSidebar(SidebarSelection::Playlist(
            PlaylistId("pl1".to_string()),
        )));
        let view_gen = app.playlist_view_gen;

        // Disconnect invalidates account_gen, leaves the playlist for Home, and preserves queue.
        let disc_eff = app.update(Message::Disconnect);
        assert_eq!(disc_eff, vec![Effect::RevokeAndClearAccount]);
        assert_eq!(app.account, AccountState::SignedOut);
        assert_eq!(app.sidebar_selection, SidebarSelection::Home);
        assert_eq!(app.queue.len(), 1);

        // Stale playlist load from gen1 is ignored.
        let stale = app.update(Message::PlaylistEntriesLoaded {
            account_gen: gen1,
            view_gen,
            playlist_id: PlaylistId("pl1".to_string()),
            page: Page {
                items: vec![playlist_entry("item1", "v2", 1)],
                next_page_token: None,
            },
        });
        assert!(stale.is_empty());
        assert!(app.playlist_content().is_none());
    }

    #[test]
    fn playlist_edits_serialize_per_playlist_and_timeout_reloads_before_retry() {
        let mut app = App::default();
        app.update(Message::RestoreSession {
            channel_name: Some("Tester".to_string()),
        });
        let account_gen = app.account_gen;
        let pl_id = PlaylistId("pl1".to_string());
        app.update(Message::PlaylistsPageLoaded {
            generation: account_gen,
            page: Page {
                items: vec![playlist("pl1", "Drive", true)],
                next_page_token: None,
            },
        });

        // Enqueue two edits on the same playlist: only the first runs immediately.
        let eff1 = app.update(Message::AddSongsToPlaylist {
            playlist_id: pl_id.clone(),
            songs: vec![song("v1", "First")],
        });
        let m1 = match &eff1[0] {
            Effect::AddVideosToPlaylist { mutation_id, .. } => *mutation_id,
            other => panic!("unexpected effect: {other:?}"),
        };
        let eff2 = app.update(Message::AddSongsToPlaylist {
            playlist_id: pl_id.clone(),
            songs: vec![song("v2", "Second")],
        });
        assert!(eff2.is_empty());
        assert!(app.playlist_has_pending_edits(&pl_id));

        // First edit times out after submission -> starts second edit AND reloads playlist before offering retry.
        let fail_eff = app.update(Message::PlaylistMutationFailed {
            account_gen,
            mutation_id: m1,
            playlist_id: pl_id.clone(),
            error: PlaylistMutationError::TimeoutAfterSubmit,
        });
        assert!(matches!(
            &app.banner,
            Some(Banner {
                message,
                action: None,
                ..
            }) if message.contains("Checking \"Drive\"")
        ));
        let (m2, reload_view_gen) = match fail_eff.as_slice() {
            [
                Effect::AddVideosToPlaylist { mutation_id, .. },
                Effect::FetchPlaylistEntries { view_gen, .. },
            ] => (*mutation_id, *view_gen),
            other => panic!("unexpected effects: {other:?}"),
        };

        // Reload completes -> banner offers Retry.
        app.update(Message::PlaylistEntriesLoaded {
            account_gen,
            view_gen: reload_view_gen,
            playlist_id: pl_id.clone(),
            page: Page {
                items: vec![],
                next_page_token: None,
            },
        });
        assert!(matches!(
            &app.banner,
            Some(Banner {
                action: Some(BannerAction::RetryPlaylistMutation { .. }),
                ..
            })
        ));

        // Second edit finishes cleanly.
        app.update(Message::PlaylistMutationSucceeded {
            added_entries: vec![],
            account_gen,
            mutation_id: m2,
            playlist_id: pl_id.clone(),
        });
        assert!(!app.playlist_has_pending_edits(&pl_id));

        // Retry re-submits the timed-out mutation.
        let retry_eff = app.update(Message::RetryTimedOutPlaylistMutation { playlist_id: pl_id });
        assert!(matches!(
            retry_eff.as_slice(),
            [Effect::AddVideosToPlaylist { .. }]
        ));
    }

    #[test]
    fn unplayable_song_keeps_entry_current_and_open_on_youtube_pauses_current_only() {
        let mut app = App::default();
        app.update(Message::PlayNow(vec![song("v1", "Blocked Track")]));
        app.update(Message::AddToQueue(vec![song("v2", "Second Track")]));
        let gen1 = app.player.load_gen;

        app.update(Message::PlayerFailed {
            load_gen: gen1,
            message: "LOGIN_REQUIRED: Sign in to confirm your age".to_string(),
        });
        assert_eq!(app.player.status, PlaybackStatus::Stopped);
        assert_eq!(
            app.player.notice,
            Some(PlayerNotice::Unplayable {
                video_id: VideoId("v1".to_string()),
                message: "LOGIN_REQUIRED: Sign in to confirm your age".to_string(),
            })
        );
        assert_eq!(app.queue.current_entry().unwrap().song.title, "Blocked Track");

        // Skip clears the notice and plays the next entry.
        let next_eff = app.update(Message::Next);
        assert_eq!(app.player.notice, None);
        assert_eq!(app.queue.current_entry().unwrap().song.title, "Second Track");
        assert!(matches!(next_eff[0], Effect::LoadVideo { .. }));

        let gen2 = app.player.load_gen;
        app.update(Message::PlayerStateChanged {
            load_gen: gen2,
            status: PlaybackStatus::Playing,
        });

        // Opening another video does not pause current playback.
        let other_eff = app.update(Message::OpenOnYouTube(VideoId("v99".to_string())));
        assert_eq!(app.player.status, PlaybackStatus::Playing);
        assert_eq!(
            other_eff,
            vec![Effect::OpenExternalUrl(
                "https://www.youtube.com/watch?v=v99".to_string()
            )]
        );

        // Opening the currently playing video pauses first.
        let cur_eff = app.update(Message::OpenOnYouTube(VideoId("v2".to_string())));
        assert_eq!(app.player.status, PlaybackStatus::Paused);
        assert_eq!(
            cur_eff,
            vec![
                Effect::PausePlayer,
                Effect::OpenExternalUrl("https://www.youtube.com/watch?v=v2".to_string())
            ]
        );
    }

    #[test]
    fn seek_dragging_suppresses_progress_overwrite_until_end_seek() {
        let mut app = App::default();
        app.update(Message::PlayNow(vec![song("v1", "Track")]));
        let load_gen = app.player.load_gen;

        app.update(Message::BeginSeek);
        app.update(Message::SeekTo(120.0));
        // Late progress tick from before seek completed must not snap slider back.
        app.update(Message::PlayerProgress {
            load_gen,
            position_secs: 15.0,
            duration_secs: Some(320.0),
        });
        assert_eq!(app.player.position_secs, 120.0);

        app.update(Message::EndSeek(125.0));
        app.update(Message::PlayerProgress {
            load_gen,
            position_secs: 126.0,
            duration_secs: None,
        });
        assert_eq!(app.player.position_secs, 126.0);
    }

    #[test]
    fn read_only_build_disables_playlist_writes_and_auth_expired_sets_reconnect_banner() {
        let mut app = App::new(false);
        app.update(Message::RestoreSession {
            channel_name: Some("Reader".to_string()),
        });
        let account_gen = app.account_gen;
        app.update(Message::PlaylistsPageLoaded {
            generation: account_gen,
            page: Page {
                items: vec![playlist("pl1", "Drive", true)],
                next_page_token: None,
            },
        });
        assert!(!app.can_write_playlists());
        assert!(app.writable_playlists().is_empty());
        assert!(
            app.update(Message::OpenNewPlaylistSheet {
                source: NewPlaylistSource::Standalone
            })
            .is_empty()
        );
        assert!(
            app.update(Message::AddSongsToPlaylist {
                playlist_id: PlaylistId("pl1".to_string()),
                songs: vec![song("v1", "Song")],
            })
            .is_empty()
        );

        app.update(Message::SelectSidebar(SidebarSelection::Playlist(
            PlaylistId("pl1".to_owned()),
        )));
        app.update(Message::AuthExpired {
            generation: account_gen,
        });
        assert_eq!(app.sidebar_selection, SidebarSelection::Home);
        assert!(app.playlist_content().is_none());
        assert_eq!(app.account, AccountState::ReconnectRequired);
        assert!(matches!(
            &app.banner,
            Some(Banner {
                action: Some(BannerAction::ReconnectAccount),
                ..
            })
        ));
    }
}
