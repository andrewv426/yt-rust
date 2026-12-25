use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use crate::app::{
    CatalogErrorKind, CreatePlaylistError, Effect, LoadGeneration, Message, PlaylistEntry,
    PlaylistItemKind, PlaylistLoadError, PlaylistPrivacy, PlaylistSummary, SearchErrorKind,
    UnavailableReason,
};
use crate::audio::{ObservedPlaybackState, PlayerError, PlayerEvent, PlayerGeneration};
use crate::catalog;
use crate::macos::runtime::player_event_message;
use crate::model::{CatalogPage, CatalogRequest, Credit, Page, PlaylistId, PlaylistItemId, Song, VideoId};
use crate::song_search;

const SEARCH_FIRST_PAGE_JSON: &str = include_str!("../../../fixtures/search/first_page.json");
const SEARCH_CONTINUATION_JSON: &str = include_str!("../../../fixtures/search/continuation.json");
const SEARCH_EMPTY_JSON: &str = include_str!("../../../fixtures/search/empty.json");
const CATALOG_ARTIST_SEARCH_JSON: &str = include_str!("../../../fixtures/catalog/search_artist.json");
const CATALOG_ALBUM_SEARCH_JSON: &str = include_str!("../../../fixtures/catalog/search_album.json");
const CATALOG_ARTIST_JSON: &str = include_str!("../../../fixtures/catalog/artist_page.json");
const CATALOG_ARTIST_SONGS_JSON: &str = include_str!("../../../fixtures/catalog/artist_songs.json");
const CATALOG_ALBUM_JSON: &str = include_str!("../../../fixtures/catalog/album_page.json");
const EXPLORE_JSON: &str = include_str!("../../../fixtures/explore/explore.json");
const MY_MIX_JSON: &str = include_str!("../../../fixtures/mix/my_mix.json");

struct FixtureStore {
    error_once_failed: bool,
    mock_player: bool,
    sign_in_attempts: usize,
    next_playlist_seq: u64,
    next_item_seq: u64,
    first_page_reads: usize,
    playlists: Vec<PlaylistSummary>,
    playlist_entries: HashMap<PlaylistId, Vec<PlaylistEntry>>,
    song_catalog: HashMap<VideoId, Song>,
    home_pending: bool,
    home_error: Option<SearchErrorKind>,
    playlist_load_error: Option<(PlaylistId, PlaylistLoadError)>,
}

impl FixtureStore {
    fn new() -> Self {
        let mut song_catalog = HashMap::new();
        for song in playable_test_songs() {
            song_catalog.insert(song.video_id.clone(), song);
        }
        if let Ok(page) = song_search::parse_first_page(SEARCH_FIRST_PAGE_JSON) {
            for song in page.items {
                song_catalog.insert(song.video_id.clone(), song);
            }
        }
        if let Ok(page) = song_search::parse_continuation_page(SEARCH_CONTINUATION_JSON) {
            for song in page.items {
                song_catalog.insert(song.video_id.clone(), song);
            }
        }

        let drive_id = PlaylistId("PL_DRIVE_001".to_string());
        let focus_id = PlaylistId("PL_FOCUS_002".to_string());
        let liked_id = PlaylistId("LL".to_string());

        let playlists = vec![
            PlaylistSummary {
                id: drive_id.clone(),
                title: "Drive".to_string(),
                privacy: PlaylistPrivacy::Private,
                thumbnail_url: None,
                item_count: Some(4),
                writable: true,
            },
            PlaylistSummary {
                id: focus_id.clone(),
                title: "Focus".to_string(),
                privacy: PlaylistPrivacy::Unlisted,
                thumbnail_url: None,
                item_count: Some(0),
                writable: true,
            },
            PlaylistSummary {
                id: liked_id.clone(),
                title: "Liked videos".to_string(),
                privacy: PlaylistPrivacy::Private,
                thumbnail_url: None,
                item_count: Some(1),
                writable: false,
            },
        ];

        let mut playlist_entries = HashMap::new();
        playlist_entries.insert(drive_id, initial_drive_entries());
        playlist_entries.insert(focus_id, Vec::new());
        playlist_entries.insert(
            liked_id,
            vec![PlaylistEntry {
                item_id: PlaylistItemId("PLI_LIKED_1".to_string()),
                position: 1,
                kind: PlaylistItemKind::Playable(playable_test_songs()[0].clone()),
            }],
        );

        Self {
            error_once_failed: false,
            mock_player: false,
            sign_in_attempts: 0,
            next_playlist_seq: 999,
            next_item_seq: 500,
            first_page_reads: 0,
            playlists,
            playlist_entries,
            song_catalog,
            home_pending: false,
            home_error: None,
            playlist_load_error: None,
        }
    }
}

fn store() -> &'static Mutex<FixtureStore> {
    static STORE: OnceLock<Mutex<FixtureStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(FixtureStore::new()))
}

#[derive(Debug, Clone)]
pub enum FixturePlayback {
    Buffering,
    Playing,
    Paused,
    Error(PlayerError),
}

pub fn set_mock_player(active: bool) -> bool {
    let mut guard = store().lock().expect("selftest fixture store poisoned");
    std::mem::replace(&mut guard.mock_player, active)
}

#[allow(dead_code)]
pub fn fixture_song() -> Song {
    Song {
        video_id: VideoId("FIXTURE_STRIP_01".to_string()),
        title: "Midnight City".to_string(),
        thumbnail_url: None,
        artists: vec![Credit::unlinked("M83")],
        album: Some(Credit::unlinked("Hurry Up, We're Dreaming")),
        duration_secs: Some(243),
    }
}

/// put the player in `state` via `player_event_message`, without starting a real download
pub fn apply_player_state(
    dispatch: &dyn Fn(Message),
    current_load_gen: &dyn Fn() -> LoadGeneration,
    song: Song,
    state: FixturePlayback,
    position_secs: f64,
    duration_secs: f64,
) -> LoadGeneration {
    let was_mock = store()
        .lock()
        .expect("selftest fixture store poisoned")
        .mock_player;
    if !was_mock {
        // stop any earlier real load before we start intercepting player effects
        dispatch(Message::ClearQueue);
        set_mock_player(true);
    }
    dispatch(Message::PlayNow(vec![song]));
    let load_gen = current_load_gen();
    let generation = PlayerGeneration(load_gen.0);
    dispatch(player_event_message(PlayerEvent::Progress {
        generation,
        position_secs,
        duration_secs,
    }));
    let event = match state {
        FixturePlayback::Buffering => PlayerEvent::StateChanged {
            generation,
            state: ObservedPlaybackState::Buffering,
        },
        FixturePlayback::Playing => PlayerEvent::StateChanged {
            generation,
            state: ObservedPlaybackState::Playing,
        },
        FixturePlayback::Paused => PlayerEvent::StateChanged {
            generation,
            state: ObservedPlaybackState::Paused,
        },
        FixturePlayback::Error(error) => PlayerEvent::Error { generation, error },
    };
    dispatch(player_event_message(event));
    load_gen
}

pub fn first_page_reads() -> usize {
    store().lock().expect("selftest fixture store poisoned").first_page_reads
}

pub fn swap_drive_duplicates() {
    let mut guard = store().lock().expect("selftest fixture store poisoned");
    let entries = guard.playlist_entries.get_mut(&PlaylistId("PL_DRIVE_001".into())).unwrap();
    entries.swap(0, 1);
    entries[0].position = 1;
    entries[1].position = 2;
}

pub fn set_home_pending(pending: bool) {
    store().lock().expect("selftest fixture store poisoned").home_pending = pending;
}

pub fn set_home_error(error: Option<SearchErrorKind>) {
    store().lock().expect("selftest fixture store poisoned").home_error = error;
}

pub fn set_playlist_load_error(error: Option<(PlaylistId, PlaylistLoadError)>) {
    store().lock().expect("selftest fixture store poisoned").playlist_load_error = error;
}

pub fn add_extra_playlists() {
    let mut guard = store().lock().expect("selftest fixture store poisoned");
    for (idx, title) in ["Running", "Sunday", "Dinner", "Study", "Party", "Rain", "Archive"]
        .iter()
        .enumerate()
    {
        let id = PlaylistId(format!("PL_EXTRA_{idx}"));
        if guard.playlists.iter().any(|p| p.id == id) {
            continue;
        }
        guard.playlists.push(PlaylistSummary {
            id: id.clone(),
            title: (*title).to_string(),
            privacy: PlaylistPrivacy::Private,
            thumbnail_url: None,
            item_count: Some(0),
            writable: true,
        });
        guard.playlist_entries.insert(id, Vec::new());
    }
}

fn playable_test_songs() -> Vec<Song> {
    vec![
        Song {
            video_id: VideoId("M7lc1UVf-VE".to_string()),
            title: "YouTube Developers Live".to_string(),
            thumbnail_url: None,
            artists: vec![Credit::unlinked("Google Developers")],
            album: Some(Credit::unlinked("Dev Talks")),
            duration_secs: Some(1344),
        },
        Song {
            video_id: VideoId("FGBhQbmPwH8".to_string()),
            title: "One More Time".to_string(),
            thumbnail_url: None,
            artists: vec![Credit::unlinked("Daft Punk")],
            album: Some(Credit::unlinked("Discovery")),
            duration_secs: Some(320),
        },
        Song {
            video_id: VideoId("K0HSD_i2DvA".to_string()),
            title: "Around the World".to_string(),
            thumbnail_url: None,
            artists: vec![Credit::unlinked("Daft Punk")],
            album: Some(Credit::unlinked("Homework")),
            duration_secs: Some(241),
        },
        Song {
            video_id: VideoId("pAgnJDJN4VA".to_string()),
            title: "Back In Black".to_string(),
            thumbnail_url: None,
            artists: vec![Credit::unlinked("AC/DC")],
            album: Some(Credit::unlinked("Back In Black")),
            duration_secs: Some(255),
        },
    ]
}

fn initial_drive_entries() -> Vec<PlaylistEntry> {
    let one_more_time = Song {
        video_id: VideoId("FGBhQbmPwH8".to_string()),
        title: "One More Time".to_string(),
        thumbnail_url: None,
        artists: vec![Credit::unlinked("Daft Punk")],
        album: Some(Credit::unlinked("Discovery")),
        duration_secs: Some(320),
    };
    vec![
        PlaylistEntry {
            item_id: PlaylistItemId("PLI_OCCURRENCE_1".to_string()),
            position: 1,
            kind: PlaylistItemKind::Playable(one_more_time.clone()),
        },
        PlaylistEntry {
            item_id: PlaylistItemId("PLI_OCCURRENCE_2_DUP".to_string()),
            position: 2,
            kind: PlaylistItemKind::Playable(one_more_time),
        },
        PlaylistEntry {
            item_id: PlaylistItemId("PLI_OCCURRENCE_3_PRIVATE".to_string()),
            position: 3,
            kind: PlaylistItemKind::Unavailable {
                title: "Private video".to_string(),
                reason: UnavailableReason::Private,
                video_id: Some(VideoId("PRIV_VID_001".to_string())),
            },
        },
        PlaylistEntry {
            item_id: PlaylistItemId("PLI_OCCURRENCE_4_DELETED".to_string()),
            position: 4,
            kind: PlaylistItemKind::Unavailable {
                title: "Deleted video".to_string(),
                reason: UnavailableReason::Deleted,
                video_id: Some(VideoId("DEL_VID_001".to_string())),
            },
        },
    ]
}

fn catalog_page(request: &CatalogRequest) -> Option<CatalogPage> {
    let target = match request {
        CatalogRequest::Browse(target) => target.clone(),
        CatalogRequest::Lookup { kind, name, artist } => {
            let matches = catalog::parse_search_matches(CATALOG_ARTIST_SEARCH_JSON).ok()?;
            catalog::pick_match(&matches, *kind, name, artist.as_deref())?
        }
    };
    match target.browse_id.0.as_str() {
        "MPREb_7ltM34kr0mH" => catalog::parse_album_page(CATALOG_ALBUM_JSON, &target).ok(),
        "UCRr1xG_2WIDs18a6cIiCxeA" => {
            let artist = catalog::parse_artist_page(CATALOG_ARTIST_JSON).ok()?;
            let songs = catalog::parse_song_list(CATALOG_ARTIST_SONGS_JSON).ok();
            Some(artist.into_page(target, songs))
        }
        _ => None,
    }
}

/// Provide deterministic fixture replies for provider and external-browser effects during `YTRUST_SELFTEST`.
/// Returns `None` for player, window, and accessibility effects so the real AppKit and audio paths execute.
pub fn fixture(effect: &Effect) -> Option<Vec<Message>> {
    let mut guard = store().lock().expect("selftest fixture store poisoned");
    match effect {
        Effect::FetchSearchFirstPage { generation, query } => {
            let trimmed = query.trim();
            if trimmed == "error-once" && !guard.error_once_failed {
                guard.error_once_failed = true;
                return Some(vec![Message::SearchFirstPageFailed {
                    generation: *generation,
                    kind: SearchErrorKind::Network,
                }]);
            }
            if matches!(trimmed, "qqxzv zzkkjw 0000" | "discovery daft punk") {
                let page = song_search::parse_first_page(SEARCH_EMPTY_JSON)
                    .expect("empty search fixture parses");
                return Some(vec![Message::SearchFirstPageLoaded {
                    generation: *generation,
                    page,
                }]);
            }
            if trimmed == "playable" {
                return Some(vec![Message::SearchFirstPageLoaded {
                    generation: *generation,
                    page: Page {
                        items: playable_test_songs(),
                        next_page_token: None,
                    },
                }]);
            }
            if trimmed == "stale-target" {
                return Some(vec![Message::SearchFirstPageLoaded {
                    generation: *generation,
                    page: Page {
                        items: vec![Song {
                            video_id: VideoId("M7lc1UVf-VE".to_string()),
                            title: "Stale Target Track".to_string(),
                            thumbnail_url: None,
                            artists: vec![Credit::unlinked("Test Artist")],
                            album: None,
                            duration_secs: Some(60),
                        }],
                        next_page_token: None,
                    },
                }]);
            }
            let mut page = song_search::parse_first_page(SEARCH_FIRST_PAGE_JSON)
                .expect("first_page search fixture parses");
            if trimmed == "daft punk" {
                page.items = page.items.iter().cycle().take(25).cloned().collect();
            }
            for song in &page.items {
                guard.song_catalog.insert(song.video_id.clone(), song.clone());
            }
            Some(vec![Message::SearchFirstPageLoaded {
                generation: *generation,
                page,
            }])
        }

        Effect::FetchSearchContinuation { generation, token } => {
            let mut page = song_search::parse_continuation_page(SEARCH_CONTINUATION_JSON)
                .expect("continuation search fixture parses");
            page.next_page_token = None;
            for song in &page.items {
                guard.song_catalog.insert(song.video_id.clone(), song.clone());
            }
            Some(vec![Message::SearchContinuationLoaded {
                generation: *generation,
                requested_token: token.clone(),
                page,
            }])
        }

        Effect::FetchSearchMatches { generation, query } => {
            let source = match query.trim() {
                "daft punk" => Some(CATALOG_ARTIST_SEARCH_JSON),
                "discovery daft punk" => Some(CATALOG_ALBUM_SEARCH_JSON),
                _ => None,
            };
            let mut matches = source
                .map(|body| catalog::parse_search_matches(body).expect("catalog search fixture parses"))
                .unwrap_or_default();
            matches.truncate(catalog::MAX_SEARCH_MATCHES);
            Some(vec![Message::SearchMatchesLoaded { generation: *generation, matches }])
        }

        Effect::FetchCatalog { generation, request } => Some(vec![match catalog_page(request) {
            Some(page) => Message::CatalogLoaded { generation: *generation, page },
            None => Message::CatalogFailed { generation: *generation, kind: CatalogErrorKind::NotFound },
        }]),

        Effect::FetchHome { generation } => {
            if guard.home_pending {
                return Some(Vec::new());
            }
            if let Some(kind) = guard.home_error {
                return Some(vec![Message::HomeFailed {
                    generation: *generation,
                    kind,
                }]);
            }
            Some(vec![Message::HomeLoaded {
                generation: *generation,
                feed: crate::explore::parse_explore(EXPLORE_JSON).expect("explore fixture parses"),
            }])
        }

        Effect::FetchForYou { generation } => Some(vec![Message::ForYouLoaded {
            generation: *generation,
            songs: crate::my_mix::parse_mix(MY_MIX_JSON).expect("mix fixture parses"),
        }]),

        Effect::StartBrowserSignIn { .. } if super::oauth_browser_test() => None,
        Effect::StartBrowserSignIn { generation } => {
            guard.sign_in_attempts += 1;
            if guard.sign_in_attempts == 1 {
                // Leave the first attempt pending in SigningIn so the runner can test Cancel.
                Some(Vec::new())
            } else {
                Some(vec![Message::SignInCompleted {
                    generation: *generation,
                    channel_name: Some("Test Listener".to_string()),
                }])
            }
        }

        Effect::CancelBrowserSignIn { .. } | Effect::RevokeAndClearAccount => Some(Vec::new()),

        Effect::FetchPlaylistsPage {
            generation,
            page_token,
        } => {
            let page = match page_token.as_deref() {
                None => Page {
                    items: guard.playlists.iter().take(2).cloned().collect(),
                    next_page_token: Some("CDIQAA".to_string()),
                },
                Some("CDIQAA") => Page {
                    items: guard.playlists.iter().skip(2).cloned().collect(),
                    next_page_token: None,
                },
                Some(_) => Page {
                    items: Vec::new(),
                    next_page_token: None,
                },
            };
            Some(vec![Message::PlaylistsPageLoaded {
                generation: *generation,
                page,
            }])
        }

        Effect::FetchPlaylistEntries {
            account_gen,
            view_gen,
            playlist_id,
            page_token,
            min_items,
        } => {
            if page_token.is_none() {
                if let Some((err_pid, error)) = &guard.playlist_load_error
                    && err_pid == playlist_id
                {
                    return Some(vec![Message::PlaylistEntriesFailed {
                        account_gen: *account_gen,
                        view_gen: *view_gen,
                        playlist_id: playlist_id.clone(),
                        error: error.clone(),
                    }]);
                }
                guard.first_page_reads += 1;
            }
            let entries = guard
                .playlist_entries
                .get(playlist_id)
                .cloned()
                .unwrap_or_default();
            let (page, is_continuation) = if playlist_id.0 == "PL_DRIVE_001" && entries.len() > 3 && *min_items <= 3 {
                match page_token.as_deref() {
                    None => (
                        Page {
                            items: entries[..3].to_vec(),
                            next_page_token: Some("EAAaBlBUOkNBRQ".to_string()),
                        },
                        false,
                    ),
                    Some(token) => (
                        Page {
                            items: entries[3..].to_vec(),
                            next_page_token: None,
                        },
                        !token.is_empty(),
                    ),
                }
            } else {
                (
                    Page {
                        items: if page_token.is_none() {
                            entries
                        } else {
                            Vec::new()
                        },
                        next_page_token: None,
                    },
                    page_token.is_some(),
                )
            };

            let msg = if is_continuation {
                Message::PlaylistContinuationLoaded {
                    account_gen: *account_gen,
                    view_gen: *view_gen,
                    playlist_id: playlist_id.clone(),
                    requested_token: page_token.clone().unwrap_or_default(),
                    page,
                }
            } else {
                Message::PlaylistEntriesLoaded {
                    account_gen: *account_gen,
                    view_gen: *view_gen,
                    playlist_id: playlist_id.clone(),
                    page,
                }
            };
            Some(vec![msg])
        }

        Effect::CreatePlaylist { account_gen, title } => {
            if title == "fail-create" {
                return Some(vec![Message::CreatePlaylistFailed {
                    account_gen: *account_gen,
                    error: CreatePlaylistError::Network,
                }]);
            }
            let id_num = guard.next_playlist_seq;
            guard.next_playlist_seq += 1;
            let id = PlaylistId(format!("PL_CREATED_{id_num}"));
            let summary = PlaylistSummary {
                id: id.clone(),
                title: title.clone(),
                privacy: PlaylistPrivacy::Private,
                thumbnail_url: None,
                item_count: Some(0),
                writable: true,
            };
            guard.playlists.push(summary.clone());
            guard.playlist_entries.insert(id, Vec::new());
            Some(vec![Message::CreatePlaylistSucceeded {
                account_gen: *account_gen,
                playlist: summary,
            }])
        }

        Effect::AddVideosToPlaylist {
            account_gen,
            mutation_id,
            playlist_id,
            video_ids,
        } => {
            let mut new_entries: Vec<PlaylistEntry> = video_ids
                .iter()
                .map(|vid| {
                    let item_num = guard.next_item_seq;
                    guard.next_item_seq += 1;
                    let song = guard.song_catalog.get(vid).cloned().unwrap_or_else(|| Song {
                        video_id: vid.clone(),
                        title: format!("Track {}", vid.0),
                        thumbnail_url: None,
                        artists: vec![Credit::unlinked("Unknown Artist")],
                        album: None,
                        duration_secs: Some(180),
                    });
                    PlaylistEntry {
                        item_id: PlaylistItemId(format!("PLI_MUT_{item_num}")),
                        position: 0,
                        kind: PlaylistItemKind::Playable(song),
                    }
                })
                .collect();

            let list = guard
                .playlist_entries
                .entry(playlist_id.clone())
                .or_default();
            for (i, entry) in new_entries.iter_mut().enumerate() {
                entry.position = list.len() + i + 1;
            }
            list.extend_from_slice(&new_entries);
            for (idx, entry) in list.iter_mut().enumerate() {
                entry.position = idx + 1;
            }
            let new_count = list.len() as u64;
            if let Some(summary) = guard.playlists.iter_mut().find(|p| &p.id == playlist_id) {
                summary.item_count = Some(new_count);
            }

            Some(vec![Message::PlaylistMutationSucceeded {
                added_entries: new_entries,
                account_gen: *account_gen,
                mutation_id: *mutation_id,
                playlist_id: playlist_id.clone(),
            }])
        }

        Effect::RemovePlaylistItems {
            account_gen,
            mutation_id,
            playlist_id,
            item_ids,
        } => {
            let remove_set: HashSet<&PlaylistItemId> = item_ids.iter().collect();
            if let Some(list) = guard.playlist_entries.get_mut(playlist_id) {
                list.retain(|entry| !remove_set.contains(&entry.item_id));
                for (idx, entry) in list.iter_mut().enumerate() {
                    entry.position = idx + 1;
                }
                let new_count = list.len() as u64;
                if let Some(summary) = guard.playlists.iter_mut().find(|p| &p.id == playlist_id) {
                    summary.item_count = Some(new_count);
                }
            }
            Some(vec![Message::PlaylistMutationSucceeded {
                added_entries: vec![],
                account_gen: *account_gen,
                mutation_id: *mutation_id,
                playlist_id: playlist_id.clone(),
            }])
        }

        Effect::OpenExternalUrl(_) => Some(Vec::new()),

        Effect::LoadVideo { .. }
        | Effect::PlayPlayer
        | Effect::PausePlayer
        | Effect::StopPlayer
        | Effect::SeekPlayer { .. }
        | Effect::SetPlayerVolume(_)
            if guard.mock_player =>
        {
            Some(Vec::new())
        }

        Effect::SetPlayerColumnVisible(_)
        | Effect::LoadVideo { .. }
        | Effect::PlayPlayer
        | Effect::PausePlayer
        | Effect::StopPlayer
        | Effect::SeekPlayer { .. }
        | Effect::SetPlayerVolume(_)
        | Effect::Announce(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use crate::app::{App, PlaybackStatus, PlayerNotice};
    use super::*;

    #[test]
    fn apply_player_state_intercepts_loads_and_ignores_stale_generation() {
        let app = RefCell::new(App::new(true));
        let forwarded_loads = RefCell::new(0usize);
        let dispatch = |msg: Message| {
            let effects = app.borrow_mut().update(msg);
            for effect in effects {
                if fixture(&effect).is_none() && matches!(effect, Effect::LoadVideo { .. }) {
                    *forwarded_loads.borrow_mut() += 1;
                }
            }
        };
        let load_gen = || app.borrow().player.load_gen;

        let current_gen = apply_player_state(
            &dispatch,
            &load_gen,
            fixture_song(),
            FixturePlayback::Playing,
            74.0,
            243.0,
        );
        assert_eq!(*forwarded_loads.borrow(), 0);
        assert_eq!(app.borrow().player.status, PlaybackStatus::Playing);
        assert_eq!(app.borrow().player.position_secs, 74.0);
        assert_eq!(app.borrow().player.duration_secs, Some(243.0));

        // late event from an earlier generation must not undo the playing state
        let stale = PlayerGeneration(current_gen.0.saturating_sub(1));
        dispatch(player_event_message(PlayerEvent::Error {
            generation: stale,
            error: PlayerError::Unplayable { reason: "old".into() },
        }));
        assert_eq!(app.borrow().player.status, PlaybackStatus::Playing);
        assert!(app.borrow().player.notice.is_none());

        apply_player_state(
            &dispatch,
            &load_gen,
            fixture_song(),
            FixturePlayback::Error(PlayerError::Unplayable { reason: "blocked".into() }),
            0.0,
            243.0,
        );
        assert_eq!(app.borrow().player.status, PlaybackStatus::Stopped);
        assert!(matches!(app.borrow().player.notice, Some(PlayerNotice::Unplayable { .. })));
        set_mock_player(false);
    }
}
