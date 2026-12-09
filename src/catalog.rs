use serde_json::Value;

use crate::model::{
    BrowseId, CatalogKind, CatalogPage, CatalogRequest, CatalogTarget, Credit, Song,
};
use crate::song_search::{
    SearchError, SongSearchClient, best_thumbnail, extract_plain_text, parse_song_item,
    reject_top_level_error,
};

pub const MAX_SEARCH_MATCHES: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CatalogError {
    #[error(transparent)]
    Search(#[from] SearchError),

    #[error("no catalog match for that name")]
    NotFound,
}

/// Top artist and album matches for a query, in server order.
pub async fn search_matches(
    client: &SongSearchClient,
    query: &str,
) -> Result<Vec<CatalogTarget>, SearchError> {
    let body = client.search_all(query).await?;
    let mut matches = parse_search_matches(&body)?;
    matches.truncate(MAX_SEARCH_MATCHES);
    Ok(matches)
}

pub async fn load_page(
    client: &SongSearchClient,
    request: &CatalogRequest,
) -> Result<CatalogPage, CatalogError> {
    let target = match request {
        CatalogRequest::Browse(target) => target.clone(),
        CatalogRequest::Lookup { kind, name, artist } => {
            //youtube data api credits the auto-generated "Name - Topic" channel
            let name = name.trim_end_matches(" - Topic");
            let artist = artist.as_deref().map(|a| a.trim_end_matches(" - Topic"));
            let query = match (kind, artist) {
                (CatalogKind::Album, Some(artist)) => format!("{name} {artist}"),
                _ => name.to_string(),
            };
            let matches = parse_search_matches(&client.search_all(&query).await?)?;
            pick_match(&matches, *kind, name, artist).ok_or(CatalogError::NotFound)?
        }
    };

    let body = client.browse(&target.browse_id.0).await?;
    match target.kind {
        CatalogKind::Album => Ok(parse_album_page(&body, &target)?),
        CatalogKind::Artist => {
            let artist = parse_artist_page(&body)?;
            //the shelf only has the top five, its link has the full list
            let mut full_list = None;
            if let Some(all_songs) = &artist.all_songs {
                match client
                    .browse(&all_songs.0)
                    .await
                    .and_then(|body| parse_song_list(&body))
                {
                    Ok(list) => full_list = Some(list),
                    Err(err) => eprintln!("artist song list failed, keeping top songs: {err}"),
                }
            }
            Ok(artist.into_page(target, full_list))
        }
    }
}

pub(crate) fn pick_match(
    matches: &[CatalogTarget],
    kind: CatalogKind,
    name: &str,
    artist: Option<&str>,
) -> Option<CatalogTarget> {
    let name = name.trim().to_lowercase();
    let artist = artist.map(|artist| artist.trim().to_lowercase());
    matches
        .iter()
        .find(|target| {
            target.kind == kind
                && target.title.trim().to_lowercase() == name
                && artist.as_deref().is_none_or(|artist| {
                    target.subtitle.as_deref().is_some_and(|subtitle| {
                        subtitle
                            .split('•')
                            .any(|part| part.trim().to_lowercase() == artist)
                    })
                })
        })
        .cloned()
}

/// Artist and album matches from an unfiltered search: the top card first, then rows in order.
pub fn parse_search_matches(body: &str) -> Result<Vec<CatalogTarget>, SearchError> {
    let root = parse_root(body)?;
    let sections = root
        .pointer("/contents/tabbedSearchResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents")
        .and_then(Value::as_array)
        .ok_or_else(|| incompatible("missing search sections"))?;

    let mut matches: Vec<CatalogTarget> = Vec::new();
    for section in sections {
        if let Some(card) = section.get("musicCardShelfRenderer") {
            let title_run = card.pointer("/title/runs/0");
            let target = title_run.and_then(|run| {
                target_from_endpoint(
                    run.pointer("/navigationEndpoint/browseEndpoint")?,
                    extract_plain_text(card.get("title")?),
                    card.get("subtitle").map(extract_plain_text),
                    best_thumbnail(card.get("thumbnail")),
                )
            });
            matches.extend(target);
            continue;
        }
        let rows = section
            .pointer("/itemSectionRenderer/contents")
            .or_else(|| section.pointer("/musicShelfRenderer/contents"))
            .and_then(Value::as_array);
        for row in rows.into_iter().flatten() {
            let Some(item) = row.get("musicResponsiveListItemRenderer") else {
                continue;
            };
            let column = |i: usize| {
                item.pointer(&format!(
                    "/flexColumns/{i}/musicResponsiveListItemFlexColumnRenderer/text"
                ))
                .map(extract_plain_text)
            };
            let target = item
                .pointer("/navigationEndpoint/browseEndpoint")
                .and_then(|endpoint| {
                    target_from_endpoint(
                        endpoint,
                        column(0)?,
                        column(1),
                        best_thumbnail(item.get("thumbnail")),
                    )
                });
            matches.extend(target);
        }
    }

    let mut seen = Vec::new();
    matches.retain(|m| {
        let fresh = !seen.contains(&m.browse_id);
        seen.push(m.browse_id.clone());
        fresh
    });
    Ok(matches)
}

pub struct ArtistPage {
    title: Option<String>,
    subtitle: Option<String>,
    thumbnail_url: Option<String>,
    songs: Vec<Song>,
    pub all_songs: Option<BrowseId>,
}

impl ArtistPage {
    pub fn into_page(self, target: CatalogTarget, full_list: Option<Vec<Song>>) -> CatalogPage {
        CatalogPage {
            songs: full_list
                .filter(|list| !list.is_empty())
                .unwrap_or(self.songs),
            target: CatalogTarget {
                title: self.title.unwrap_or(target.title),
                subtitle: self.subtitle.or(target.subtitle),
                thumbnail_url: self.thumbnail_url.or(target.thumbnail_url),
                ..target
            },
        }
    }
}

pub fn parse_artist_page(body: &str) -> Result<ArtistPage, SearchError> {
    let root = parse_root(body)?;
    let sections = root
        .pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents")
        .and_then(Value::as_array)
        .ok_or_else(|| incompatible("missing artist sections"))?;
    //header renderer name varies by artist (immersive, visual)
    let header = root
        .get("header")
        .and_then(Value::as_object)
        .and_then(|h| h.values().next());

    let shelf = sections.iter().find_map(|s| s.get("musicShelfRenderer"));
    let songs = match shelf
        .and_then(|s| s.get("contents"))
        .and_then(Value::as_array)
    {
        Some(rows) => parse_playable_rows(rows)?,
        None => Vec::new(),
    };
    let all_songs = shelf
        .and_then(|s| {
            s.pointer("/bottomEndpoint/browseEndpoint/browseId")
                .or_else(|| s.pointer("/title/runs/0/navigationEndpoint/browseEndpoint/browseId"))
        })
        .and_then(Value::as_str)
        .map(|id| BrowseId(id.to_string()));

    Ok(ArtistPage {
        title: header
            .and_then(|h| h.get("title"))
            .map(extract_plain_text)
            .filter(|t| !t.is_empty()),
        subtitle: header
            .and_then(|h| h.get("monthlyListenerCount"))
            .map(extract_plain_text)
            .filter(|t| !t.is_empty()),
        thumbnail_url: header.and_then(|h| best_thumbnail(h.get("thumbnail"))),
        songs,
        all_songs,
    })
}

/// Rows from a playlist-style browse page, like an artist's full song list.
pub fn parse_song_list(body: &str) -> Result<Vec<Song>, SearchError> {
    let root = parse_root(body)?;
    let rows = secondary_sections(&root)?
        .iter()
        .find_map(|s| {
            s.pointer("/musicPlaylistShelfRenderer/contents")
                .or_else(|| s.pointer("/musicShelfRenderer/contents"))
        })
        .and_then(Value::as_array)
        .ok_or_else(|| incompatible("missing song list shelf"))?;
    parse_playable_rows(rows)
}

pub fn parse_album_page(body: &str, target: &CatalogTarget) -> Result<CatalogPage, SearchError> {
    let root = parse_root(body)?;
    let header = root
        .pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents")
        .and_then(Value::as_array)
        .and_then(|sections| sections.iter().find_map(|s| s.get("musicResponsiveHeaderRenderer")))
        .ok_or_else(|| incompatible("missing album header"))?;
    let rows = secondary_sections(&root)?
        .iter()
        .find_map(|s| s.pointer("/musicShelfRenderer/contents"))
        .and_then(Value::as_array)
        .ok_or_else(|| incompatible("missing album track shelf"))?;

    let title = header
        .get("title")
        .map(extract_plain_text)
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| target.title.clone());
    let artists: Vec<Credit> = header
        .pointer("/straplineTextOne/runs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|run| {
            let name = run.get("text")?.as_str()?.trim();
            let id = run
                .pointer("/navigationEndpoint/browseEndpoint/browseId")
                .and_then(Value::as_str);
            match id {
                Some(id) => Some(Credit::linked(name, id)),
                None if matches!(name, "" | "," | "&" | "•") => None,
                None => Some(Credit::unlinked(name)),
            }
        })
        .collect();
    let thumbnail_url =
        best_thumbnail(header.get("thumbnail")).or_else(|| target.thumbnail_url.clone());
    let artist_line: Vec<&str> = artists.iter().map(|a| a.name.as_str()).collect();
    let subtitle = [
        artist_line.join(", "),
        header
            .get("subtitle")
            .map(extract_plain_text)
            .unwrap_or_default(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" • ");

    //album rows leave artist, album and art to the header
    let album = Credit {
        name: title.clone(),
        browse_id: Some(target.browse_id.clone()),
    };
    let mut songs = parse_playable_rows(rows)?;
    for song in &mut songs {
        if song.artists.is_empty() {
            song.artists = artists.clone();
        }
        song.album.get_or_insert_with(|| album.clone());
        if song.thumbnail_url.is_none() {
            song.thumbnail_url = thumbnail_url.clone();
        }
    }

    Ok(CatalogPage {
        target: CatalogTarget {
            kind: CatalogKind::Album,
            browse_id: target.browse_id.clone(),
            title,
            subtitle: Some(subtitle).filter(|s| !s.is_empty()),
            thumbnail_url,
        },
        songs,
    })
}

fn parse_root(body: &str) -> Result<Value, SearchError> {
    let root: Value =
        serde_json::from_str(body).map_err(|err| incompatible(&format!("invalid JSON: {err}")))?;
    reject_top_level_error(&root)?;
    Ok(root)
}

fn secondary_sections(root: &Value) -> Result<&Vec<Value>, SearchError> {
    root.pointer(
        "/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents",
    )
    .and_then(Value::as_array)
    .ok_or_else(|| incompatible("missing secondary contents"))
}

fn parse_playable_rows(rows: &[Value]) -> Result<Vec<Song>, SearchError> {
    let items: Vec<&Value> = rows
        .iter()
        .filter_map(|row| row.get("musicResponsiveListItemRenderer"))
        .collect();
    let songs: Vec<Song> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| parse_song_item(item, index).ok())
        .collect();
    if songs.is_empty() && !items.is_empty() {
        return Err(incompatible("no playable rows in catalog list"));
    }
    Ok(songs)
}

fn target_from_endpoint(
    endpoint: &Value,
    title: String,
    subtitle: Option<String>,
    thumbnail_url: Option<String>,
) -> Option<CatalogTarget> {
    let page_type = endpoint
        .pointer("/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
        .and_then(Value::as_str)?;
    let kind = match page_type {
        "MUSIC_PAGE_TYPE_ARTIST" => CatalogKind::Artist,
        "MUSIC_PAGE_TYPE_ALBUM" => CatalogKind::Album,
        _ => return None,
    };
    let browse_id = endpoint.get("browseId")?.as_str()?;
    if title.is_empty() || browse_id.is_empty() {
        return None;
    }
    Some(CatalogTarget {
        kind,
        browse_id: BrowseId(browse_id.to_string()),
        title,
        subtitle: subtitle.filter(|s| !s.is_empty()),
        thumbnail_url,
    })
}

fn incompatible(message: &str) -> SearchError {
    SearchError::IncompatibleResponse(message.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH_ARTIST: &str = include_str!("../fixtures/catalog/search_artist.json");
    const SEARCH_ALBUM: &str = include_str!("../fixtures/catalog/search_album.json");
    const ARTIST_PAGE: &str = include_str!("../fixtures/catalog/artist_page.json");
    const ARTIST_SONGS: &str = include_str!("../fixtures/catalog/artist_songs.json");
    const ALBUM_PAGE: &str = include_str!("../fixtures/catalog/album_page.json");

    fn target(kind: CatalogKind, id: &str, title: &str) -> CatalogTarget {
        CatalogTarget {
            kind,
            browse_id: BrowseId(id.to_string()),
            title: title.to_string(),
            subtitle: None,
            thumbnail_url: None,
        }
    }

    fn summary(matches: &[CatalogTarget]) -> Vec<(CatalogKind, &str, &str)> {
        matches
            .iter()
            .map(|m| (m.kind, m.browse_id.0.as_str(), m.title.as_str()))
            .collect()
    }

    #[test]
    fn search_matches_put_the_top_card_first_and_skip_songs_playlists_and_profiles() {
        let matches = parse_search_matches(SEARCH_ARTIST).unwrap();
        assert_eq!(
            summary(&matches)[..4],
            [
                (CatalogKind::Artist, "UCRr1xG_2WIDs18a6cIiCxeA", "Daft Punk"),
                (
                    CatalogKind::Album,
                    "MPREb_K8qWMWVqXGi",
                    "Random Access Memories"
                ),
                (
                    CatalogKind::Artist,
                    "UClYV6hHlupm_S_ObS1W-DYw",
                    "The Weeknd"
                ),
                (CatalogKind::Album, "MPREb_7ltM34kr0mH", "Discovery"),
            ]
        );
        assert!(matches.iter().all(|m| !m.browse_id.0.starts_with("VL")));
        assert_eq!(
            matches[0].subtitle.as_deref(),
            Some("Artist • 68.5M monthly audience")
        );
        assert!(
            matches[0]
                .thumbnail_url
                .as_deref()
                .is_some_and(|u| u.starts_with("https://"))
        );

        let albums = parse_search_matches(SEARCH_ALBUM).unwrap();
        assert_eq!(
            summary(&albums)[..2],
            [
                (CatalogKind::Album, "MPREb_7ltM34kr0mH", "Discovery"),
                (CatalogKind::Artist, "UCRr1xG_2WIDs18a6cIiCxeA", "Daft Punk"),
            ]
        );
    }

    #[test]
    fn lookups_prefer_the_exact_name_and_use_the_artist_to_pick_between_albums() {
        let matches = parse_search_matches(SEARCH_ALBUM).unwrap();
        let elo = pick_match(
            &matches,
            CatalogKind::Album,
            "Discovery",
            Some("Electric Light Orchestra"),
        );
        assert_eq!(
            elo.map(|m| m.browse_id.0),
            Some("MPREb_MOw9hK1LmDc".to_string())
        );
        let daft = pick_match(&matches, CatalogKind::Album, "discovery", Some("Daft Punk"));
        assert_eq!(
            daft.map(|m| m.browse_id.0),
            Some("MPREb_7ltM34kr0mH".to_string())
        );
        let artist = pick_match(&matches, CatalogKind::Artist, "daft punk", None);
        assert_eq!(
            artist.map(|m| m.browse_id.0),
            Some("UCRr1xG_2WIDs18a6cIiCxeA".to_string())
        );
        assert_eq!(
            pick_match(&matches, CatalogKind::Album, "Discovery (Remastered)", None),
            None
        );
        assert_eq!(
            pick_match(&matches, CatalogKind::Album, "Discovery", Some("Other Artist")),
            None
        );
        assert_eq!(pick_match(&[], CatalogKind::Artist, "Nobody", None), None);
    }

    #[test]
    fn artist_page_reads_header_top_songs_and_the_full_song_list_link() {
        let page = parse_artist_page(ARTIST_PAGE).unwrap();
        assert_eq!(page.title.as_deref(), Some("Daft Punk"));
        assert!(page.thumbnail_url.is_some());
        assert_eq!(
            page.all_songs,
            Some(BrowseId(
                "VLOLAK5uy_lNVBcjNtiCwq-n95uoxJ-Gd4vsfMkyZNs".to_string()
            ))
        );
        assert_eq!(page.songs.len(), 5);
        assert_eq!(
            page.songs[0].title,
            "Instant Crush (feat. Julian Casablancas)"
        );
    }

    #[test]
    fn artist_song_list_keeps_order_and_links_every_credit_and_album() {
        let songs = parse_song_list(ARTIST_SONGS).unwrap();
        let ids: Vec<&str> = songs.iter().map(|s| s.video_id.0.as_str()).collect();
        assert_eq!(
            ids,
            [
                "khnokW3Mw24",
                "Rgrt_8mXrK8",
                "wU26xVT_vBU",
                "Jb6gcoR266U",
                "qe8Q7mjxjig",
                "JhulBGMA7G4",
                "URzOGF_QGls",
                "iU7oF4OXZSE"
            ]
        );
        assert_eq!(
            songs[0].artists,
            vec![
                Credit::linked("Daft Punk", "UCRr1xG_2WIDs18a6cIiCxeA"),
                Credit::linked("Julian Casablancas", "UCWhpbdGLnR8XtXLr0yl2nYA"),
            ]
        );
        assert_eq!(
            songs[0].album,
            Some(Credit::linked(
                "Random Access Memories",
                "MPREb_K8qWMWVqXGi"
            ))
        );
        assert_eq!(songs[0].duration_secs, Some(5 * 60 + 38));
        assert_eq!(
            songs[3].album.as_ref().map(|a| a.name.as_str()),
            Some("Homework")
        );
    }

    #[test]
    fn album_page_lists_every_track_in_order_with_header_credits() {
        let page = parse_album_page(
            ALBUM_PAGE,
            &target(CatalogKind::Album, "MPREb_7ltM34kr0mH", "Discovery"),
        )
        .unwrap();
        assert_eq!(page.target.title, "Discovery");
        assert_eq!(
            page.target.subtitle.as_deref(),
            Some("Daft Punk • Album • 2001")
        );
        let titles: Vec<&str> = page.songs.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "One More Time",
                "Aerodynamic",
                "Digital Love",
                "Harder, Better, Faster, Stronger",
                "Crescendolls",
                "Nightvision",
                "Superheroes",
                "High Life",
                "Something About Us",
                "Voyager",
                "Veridis Quo",
                "Short Circuit",
                "Face to Face",
                "Too Long",
            ]
        );
        let first = &page.songs[0];
        assert_eq!(first.video_id.0, "FGBhQbmPwH8");
        assert_eq!(
            first.artists,
            vec![Credit::linked("Daft Punk", "UCRr1xG_2WIDs18a6cIiCxeA")]
        );
        assert_eq!(
            first.album,
            Some(Credit::linked("Discovery", "MPREb_7ltM34kr0mH"))
        );
        assert_eq!(first.duration_secs, Some(5 * 60 + 21));
        assert_eq!(first.thumbnail_url, page.target.thumbnail_url);
    }

    #[test]
    fn catalog_parsers_reject_unrecognized_pages() {
        let unrecognized = include_str!("../fixtures/search/unrecognized.json");
        assert!(matches!(
            parse_search_matches(unrecognized),
            Err(SearchError::IncompatibleResponse(_))
        ));
        assert!(matches!(
            parse_artist_page(unrecognized),
            Err(SearchError::IncompatibleResponse(_))
        ));
        assert!(matches!(
            parse_song_list(unrecognized),
            Err(SearchError::IncompatibleResponse(_))
        ));
        let album = target(CatalogKind::Album, "MPREb_x", "X");
        assert!(matches!(
            parse_album_page(unrecognized, &album),
            Err(SearchError::IncompatibleResponse(_))
        ));
    }

    #[test]
    fn song_requests_link_by_id_and_fall_back_to_a_name_lookup_with_the_album_artist() {
        let songs = parse_song_list(ARTIST_SONGS).unwrap();
        let instant_crush = &songs[0];
        assert_eq!(
            instant_crush.artist_request(1),
            Some(CatalogRequest::Browse(target(
                CatalogKind::Artist,
                "UCWhpbdGLnR8XtXLr0yl2nYA",
                "Julian Casablancas"
            )))
        );
        assert_eq!(
            instant_crush.album_request(),
            Some(CatalogRequest::Browse(target(
                CatalogKind::Album,
                "MPREb_K8qWMWVqXGi",
                "Random Access Memories"
            )))
        );

        let mut bare = instant_crush.clone();
        bare.artists = vec![Credit::unlinked("Daft Punk - Topic")];
        bare.album = Some(Credit::unlinked("Discovery"));
        assert_eq!(
            bare.album_request(),
            Some(CatalogRequest::Lookup {
                kind: CatalogKind::Album,
                name: "Discovery".to_string(),
                artist: Some("Daft Punk - Topic".to_string()),
            })
        );
        assert_eq!(bare.artist_request(1), None);
    }

    #[tokio::test]
    #[ignore = "live network check against public music.youtube.com"]
    async fn live_matches_artist_songs_and_album_lookup() {
        let client = SongSearchClient::new().unwrap();
        let matches = search_matches(&client, "daft punk").await.unwrap();
        let artist = matches
            .iter()
            .find(|m| m.kind == CatalogKind::Artist)
            .expect("an artist match");

        let page = load_page(&client, &CatalogRequest::Browse(artist.clone()))
            .await
            .unwrap();
        assert!(
            page.songs.len() > 5,
            "full song list should beat the five-song shelf"
        );

        let album = CatalogRequest::Lookup {
            kind: CatalogKind::Album,
            name: "Discovery".to_string(),
            artist: Some("Daft Punk - Topic".to_string()),
        };
        let page = load_page(&client, &album).await.unwrap();
        assert_eq!(page.target.title, "Discovery");
        assert_eq!(
            page.songs.first().map(|s| s.title.as_str()),
            Some("One More Time")
        );
        assert_eq!(page.songs.len(), 14);
    }
}
