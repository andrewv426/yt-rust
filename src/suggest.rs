use std::borrow::Cow;

use crate::app::{PlaylistContentState, PlaylistItemKind, PlaylistSummary};
use crate::model::Song;

pub const MAX_SONGS: usize = 4;
pub const MAX_PLAYLISTS: usize = 4;

#[derive(Debug, PartialEq, Eq)]
pub struct Suggestions<'a> {
    pub songs: Vec<&'a Song>,
    pub playlists: Vec<&'a PlaylistSummary>,
}

/// Returns up to 4 matching songs and 4 matching playlists from memory.
/// Blank queries return no songs and the first 4 playlists.
pub fn suggest<'a>(
    query: &str,
    playlists: &'a [PlaylistSummary],
    loaded_playlists: impl IntoIterator<Item = &'a PlaylistContentState>,
) -> Suggestions<'a> {
    if query.trim().is_empty() {
        return Suggestions {
            songs: Vec::new(),
            playlists: playlists.iter().take(MAX_PLAYLISTS).collect(),
        };
    }

    let folded_query = fold_owned(query);
    let terms: Vec<&str> = folded_query
        .split(is_separator)
        .filter(|word| !word.is_empty())
        .collect();
    if terms.is_empty() {
        return Suggestions {
            songs: Vec::new(),
            playlists: Vec::new(),
        };
    }

    let mut matched = vec![false; terms.len()];

    let mut matched_playlists = Vec::with_capacity(MAX_PLAYLISTS);
    for playlist in playlists {
        matched.fill(false);
        if mark_matches(&playlist.title, &terms, &mut matched) {
            matched_playlists.push(playlist);
            if matched_playlists.len() == MAX_PLAYLISTS {
                break;
            }
        }
    }

    let mut title_matches: Vec<&'a Song> = Vec::with_capacity(MAX_SONGS);
    let mut artist_matches: Vec<&'a Song> = Vec::with_capacity(MAX_SONGS);

    'playlists: for content in loaded_playlists {
        let PlaylistContentState::Loaded { entries, .. } = content else {
            continue;
        };
        for entry in entries {
            let PlaylistItemKind::Playable(song) = &entry.kind else {
                continue;
            };
            if title_matches.iter().any(|s| s.video_id == song.video_id) {
                continue;
            }
            // skip artists once we already have 4 non-title matches ahead of this song
            let check_artists = artist_matches.len() < MAX_SONGS;
            match match_song(song, &terms, check_artists, &mut matched) {
                SongMatch::None => {}
                SongMatch::Title => {
                    if let Some(pos) = artist_matches
                        .iter()
                        .position(|s| s.video_id == song.video_id)
                    {
                        artist_matches.remove(pos);
                    }
                    title_matches.push(song);
                    if title_matches.len() == MAX_SONGS {
                        break 'playlists;
                    }
                }
                SongMatch::Artist => {
                    if artist_matches.iter().any(|s| s.video_id == song.video_id) {
                        continue;
                    }
                    artist_matches.push(song);
                }
            }
        }
    }

    let room = MAX_SONGS - title_matches.len();
    title_matches.extend(artist_matches.into_iter().take(room));

    Suggestions {
        songs: title_matches,
        playlists: matched_playlists,
    }
}

enum SongMatch {
    None,
    Title,
    Artist,
}

fn match_song(song: &Song, terms: &[&str], check_artists: bool, matched: &mut [bool]) -> SongMatch {
    matched.fill(false);
    if mark_matches(&song.title, terms, matched) {
        return SongMatch::Title;
    }
    if !check_artists {
        return SongMatch::None;
    }
    for artist in &song.artists {
        if mark_matches(&artist.name, terms, matched) {
            return SongMatch::Artist;
        }
    }
    SongMatch::None
}

fn mark_matches(text: &str, terms: &[&str], matched: &mut [bool]) -> bool {
    // fold before splitting so combining marks stay attached to their word
    let folded = fold(text);
    let ascii = matches!(folded, Cow::Borrowed(_));
    for word in folded.split(is_separator).filter(|w| !w.is_empty()) {
        let mut all_done = true;
        for (term, done) in terms.iter().zip(matched.iter_mut()) {
            if !*done {
                if word_starts_with(word, term, ascii) {
                    *done = true;
                } else {
                    all_done = false;
                }
            }
        }
        if all_done {
            return true;
        }
    }
    false
}

fn is_separator(c: char) -> bool {
    !c.is_alphanumeric()
}

fn word_starts_with(word: &str, term: &str, ascii_haystack: bool) -> bool {
    if ascii_haystack {
        term.is_ascii()
            && word.len() >= term.len()
            && word.as_bytes()[..term.len()].eq_ignore_ascii_case(term.as_bytes())
    } else {
        word.starts_with(term)
    }
}

fn fold(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(fold_non_ascii(s))
    }
}

fn fold_owned(s: &str) -> String {
    if s.is_ascii() {
        s.to_ascii_lowercase()
    } else {
        fold_non_ascii(s)
    }
}

#[cfg(target_os = "macos")]
fn fold_non_ascii(s: &str) -> String {
    use objc2_foundation::{NSString, NSStringCompareOptions};
    let options = NSStringCompareOptions::CaseInsensitiveSearch
        | NSStringCompareOptions::DiacriticInsensitiveSearch;
    NSString::from_str(s)
        .stringByFoldingWithOptions_locale(options, None)
        .to_string()
}

#[cfg(not(target_os = "macos"))]
fn fold_non_ascii(s: &str) -> String {
    s.to_lowercase()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::app::{ContinuationState, PlaylistEntry, PlaylistLoadError, PlaylistPrivacy, UnavailableReason};
    use crate::model::{Credit, PlaylistId, PlaylistItemId, VideoId};

    fn playlist(id: &str, title: &str) -> PlaylistSummary {
        PlaylistSummary {
            id: PlaylistId(id.to_string()),
            title: title.to_string(),
            privacy: PlaylistPrivacy::Private,
            thumbnail_url: None,
            item_count: None,
            writable: true,
        }
    }

    fn song(id: &str, title: &str, artists: &[&str]) -> Song {
        Song {
            video_id: VideoId(id.to_string()),
            title: title.to_string(),
            thumbnail_url: None,
            artists: artists.iter().map(|a| Credit::unlinked(*a)).collect(),
            album: None,
            duration_secs: Some(180),
        }
    }

    fn loaded(songs: Vec<Song>) -> PlaylistContentState {
        let entries = songs
            .into_iter()
            .enumerate()
            .map(|(i, s)| PlaylistEntry {
                item_id: PlaylistItemId(format!("item-{i}")),
                position: i + 1,
                kind: PlaylistItemKind::Playable(s),
            })
            .collect();
        PlaylistContentState::Loaded {
            entries,
            next_page_token: None,
            continuation: ContinuationState::Idle,
        }
    }

    fn song_ids<'a>(res: &Suggestions<'a>) -> Vec<&'a str> {
        res.songs.iter().map(|s| s.video_id.0.as_str()).collect()
    }

    fn playlist_ids<'a>(res: &Suggestions<'a>) -> Vec<&'a str> {
        res.playlists.iter().map(|p| p.id.0.as_str()).collect()
    }

    #[test]
    fn blank_query_returns_no_songs_and_first_four_playlists() {
        let playlists = vec![
            playlist("p1", "One"),
            playlist("p2", "Two"),
            playlist("p3", "Three"),
            playlist("p4", "Four"),
            playlist("p5", "Five"),
        ];
        let content = [loaded(vec![song("v1", "Song", &["Artist"])])];
        let inspected = Cell::new(0);

        for q in ["", "   ", "\t\n"] {
            let res = suggest(
                q,
                &playlists,
                content.iter().inspect(|_| inspected.set(inspected.get() + 1)),
            );
            assert!(res.songs.is_empty());
            assert_eq!(playlist_ids(&res), vec!["p1", "p2", "p3", "p4"]);
        }
        assert_eq!(inspected.get(), 0);
    }

    #[test]
    fn punctuation_only_query_matches_nothing() {
        let playlists = vec![playlist("p1", "Drive")];
        let content = [loaded(vec![song("v1", "Song", &["Artist"])])];
        let res = suggest("---", &playlists, &content);
        assert!(res.songs.is_empty());
        assert!(res.playlists.is_empty());
    }

    #[test]
    fn ignores_case_and_accents_in_songs_and_playlists() {
        let playlists = vec![
            playlist("p1", "Café Classics"),
            playlist("p2", "Björk Mix"),
            playlist("p3", "Måneskin"),
        ];
        let content = [loaded(vec![
            song("v1", "Halo", &["Beyoncé"]),
            song("v2", "Naïve", &["The Kooks"]),
            song("v3", "Beyonce\u{0301} Intro", &["Someone"]),
            song("v4", "Façade", &["Sigur Rós"]),
            song("v5", "Corazón", &["João"]),
            song("v6", "Cafe", &["ASCII"]),
        ])];

        assert_eq!(song_ids(&suggest("beyonce", &playlists, &content)), vec!["v3", "v1"]);
        assert_eq!(song_ids(&suggest("BEYONCÉ", &playlists, &content)), vec!["v3", "v1"]);
        assert_eq!(song_ids(&suggest("café", &playlists, &content)), vec!["v6"]);
        assert_eq!(song_ids(&suggest("naive", &playlists, &content)), vec!["v2"]);
        assert_eq!(song_ids(&suggest("facade", &playlists, &content)), vec!["v4"]);
        assert_eq!(song_ids(&suggest("sigur ros", &playlists, &content)), vec!["v4"]);
        assert_eq!(song_ids(&suggest("joao corazon", &playlists, &content)), vec!["v5"]);
        assert_eq!(
            playlist_ids(&suggest("cafe", &playlists, &content)),
            vec!["p1"]
        );
        assert_eq!(
            playlist_ids(&suggest("bjork", &playlists, &content)),
            vec!["p2"]
        );
        assert_eq!(
            playlist_ids(&suggest("maneskin", &playlists, &content)),
            vec!["p3"]
        );
    }

    #[test]
    fn matches_word_prefixes_in_any_order_and_rejects_mid_word() {
        let playlists = vec![
            playlist("p1", "Late Night Drive"),
            playlist("p2", "Nightly"),
        ];
        let content = [loaded(vec![
            song("v1", "Get Lucky (feat. Pharrell)", &["Daft Punk"]),
            song("v2", "Unlucky", &["Someone"]),
            song("v3", "Don't Stop", &["Fleetwood Mac"]),
            song("v4", "Barfoo", &["Baz"]),
        ])];

        assert_eq!(song_ids(&suggest("punk get", &playlists, &content)), vec!["v1"]);
        assert_eq!(song_ids(&suggest("luck daft", &playlists, &content)), vec!["v1"]);
        assert_eq!(song_ids(&suggest("phar", &playlists, &content)), vec!["v1"]);
        assert_eq!(song_ids(&suggest("stop don", &playlists, &content)), vec!["v3"]);
        assert!(suggest("foo", &playlists, &content).songs.is_empty());
        assert_eq!(playlist_ids(&suggest("drive late", &playlists, &content)), vec!["p1"]);
        assert!(suggest("ight", &playlists, &content).playlists.is_empty());
    }

    #[test]
    fn ranks_title_matches_above_artist_matches_and_keeps_original_order() {
        let content = [loaded(vec![
            song("a1", "One", &["Love Band"]),
            song("a2", "Two", &["Courtney Love"]),
            song("a3", "Three", &["Love Story"]),
            song("a4", "Four", &["Love"]),
            song("t1", "Love Story", &["Taylor Swift"]),
            song("t2", "Lovely Day", &["Bill Withers"]),
        ])];

        let res = suggest("love", &[], &content);
        assert_eq!(song_ids(&res), vec!["t1", "t2", "a1", "a2"]);
    }

    #[test]
    fn multi_word_title_match_ranks_above_split_title_and_artist_match() {
        let content = [loaded(vec![
            song("split", "Get Lucky", &["Daft Punk"]),
            song("title", "Daft Get", &["Other"]),
        ])];

        let res = suggest("daft get", &[], &content);
        assert_eq!(song_ids(&res), vec!["title", "split"]);
    }

    #[test]
    fn deduplicates_same_song_across_playlists() {
        let p1 = loaded(vec![
            song("dup", "Starlight", &["Muse"]),
            song("u1", "Starry", &["A"]),
        ]);
        let p2 = loaded(vec![
            song("dup", "Starlight", &["Muse"]),
            song("u2", "Stars", &["B"]),
        ]);
        let p3 = loaded(vec![
            song("dup_upgrade", "Intro", &["Star Artist"]),
            song("u3", "Start", &["C"]),
        ]);
        let p4 = loaded(vec![song("dup_upgrade", "Star Intro", &["Other"])]);

        let res = suggest("star", &[], [&p1, &p2, &p3, &p4]);
        assert_eq!(song_ids(&res), vec!["dup", "u1", "u2", "u3"]);

        // if a duplicate later matches by title, it upgrades and still appears once
        let upgraded = suggest("star", &[], [&p3, &p4]);
        assert_eq!(song_ids(&upgraded), vec!["u3", "dup_upgrade"]);
    }

    #[test]
    fn skips_unloaded_playlists_and_unavailable_entries() {
        let p1 = PlaylistContentState::Loading;
        let p2 = PlaylistContentState::Error(PlaylistLoadError::Network);
        let p3 = PlaylistContentState::Loaded {
            entries: vec![
                PlaylistEntry {
                    item_id: PlaylistItemId("x1".to_string()),
                    position: 1,
                    kind: PlaylistItemKind::Unavailable {
                        title: "Gone Song".to_string(),
                        reason: UnavailableReason::Deleted,
                        video_id: None,
                    },
                },
                PlaylistEntry {
                    item_id: PlaylistItemId("x2".to_string()),
                    position: 2,
                    kind: PlaylistItemKind::Playable(song("v1", "Gone Away", &["Band"])),
                },
            ],
            next_page_token: None,
            continuation: ContinuationState::Idle,
        };

        let res = suggest("gone", &[], [&p1, &p2, &p3]);
        assert_eq!(song_ids(&res), vec!["v1"]);
    }

    #[test]
    fn caps_playlists_and_songs_at_four_and_stops_early_on_title_matches() {
        let playlists: Vec<_> = (0..10)
            .map(|i| playlist(&format!("p{i}"), &format!("Rock {i}")))
            .collect();
        let contents: Vec<_> = (0..10)
            .map(|i| loaded(vec![song(&format!("v{i}"), &format!("Rock {i}"), &["Band"])]))
            .collect();
        let seen = Cell::new(0);

        let res = suggest(
            "rock",
            &playlists,
            contents.iter().inspect(|_| seen.set(seen.get() + 1)),
        );
        assert_eq!(playlist_ids(&res), vec!["p0", "p1", "p2", "p3"]);
        assert_eq!(song_ids(&res), vec!["v0", "v1", "v2", "v3"]);
        assert_eq!(seen.get(), MAX_SONGS);
    }

    #[test]
    fn non_ascii_query_against_ascii_haystack_does_not_match_or_panic() {
        let content = [loaded(vec![song("v1", "Daft Punk", &["Artist"])])];
        assert!(suggest("김", &[], &content).songs.is_empty());
    }
}
