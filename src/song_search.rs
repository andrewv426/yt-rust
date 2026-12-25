use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::model::{BrowseId, Credit, HomeFeed, Page, Song, VideoId};

const INNERTUBE_BASE_URL: &str = "https://music.youtube.com/youtubei/v1";
const EXPLORE_BROWSE_ID: &str = "FEmusic_explore";
const SONGS_FILTER_PARAMS: &str = "EgWKAQIIAWoKEAMQBBAJEAoQBQ%3D%3D";
const CLIENT_NAME: &str = "WEB_REMIX";
const CLIENT_VERSION: &str = "1.20241201.01.00";
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const ORIGIN: &str = "https://music.youtube.com";
const REFERER: &str = "https://music.youtube.com/";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SearchError {
    #[error("network request failed: {0}")]
    Network(String),

    #[error("YouTube Music returned HTTP {0}")]
    HttpStatus(u16),

    #[error("incompatible YouTube Music response: {0}")]
    IncompatibleResponse(String),

    #[error("continuation token must not be empty")]
    InvalidContinuationToken,
}

#[derive(Debug, Clone)]
pub struct SongSearchClient {
    http: reqwest::Client,
    base_url: String,
}

impl SongSearchClient {
    pub fn new() -> Result<Self, SearchError> {
        Self::with_base_url(INNERTUBE_BASE_URL)
    }

    /// `base_url` is the InnerTube root, e.g. `https://music.youtube.com/youtubei/v1`
    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self, SearchError> {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|err| SearchError::Network(err.to_string()))?;
        Ok(Self {
            http,
            base_url: base_url.into(),
        })
    }

    pub async fn search_songs(&self, query: &str) -> Result<Page<Song>, SearchError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Page {
                items: Vec::new(),
                next_page_token: None,
            });
        }

        let payload = SearchRequest {
            context: InnertubeContext::web_remix(),
            query: trimmed,
            params: SONGS_FILTER_PARAMS,
        };
        let body = self.post_json("search", &payload).await?;
        parse_first_page(&body)
    }

    pub async fn more_songs(&self, token: &str) -> Result<Page<Song>, SearchError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(SearchError::InvalidContinuationToken);
        }

        let payload = ContinuationRequest {
            context: InnertubeContext::web_remix(),
            continuation: trimmed,
        };
        let body = self.post_json("search", &payload).await?;
        parse_continuation_page(&body)
    }

    /// Unfiltered search, the one that carries top artist and album matches.
    pub async fn search_all(&self, query: &str) -> Result<String, SearchError> {
        let payload = UnfilteredSearchRequest {
            context: InnertubeContext::web_remix(),
            query: query.trim(),
        };
        self.post_json("search", &payload).await
    }

    pub async fn browse(&self, browse_id: &str) -> Result<String, SearchError> {
        let payload = BrowseRequest {
            context: InnertubeContext::web_remix(),
            browse_id,
        };
        self.post_json("browse", &payload).await
    }

    pub async fn explore(&self) -> Result<HomeFeed, SearchError> {
        crate::explore::parse_explore(&self.browse(EXPLORE_BROWSE_ID).await?)
    }

    async fn post_json<T: Serialize>(&self, path: &str, payload: &T) -> Result<String, SearchError> {
        let response = self
            .http
            .post(format!("{}/{path}?prettyPrint=false", self.base_url))
            .header(reqwest::header::ORIGIN, ORIGIN)
            .header(reqwest::header::REFERER, REFERER)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .json(payload)
            .send()
            .await
            .map_err(|err| SearchError::Network(err.to_string()))?;

        let status = response.status();
        if !status.is_success() {
            return Err(SearchError::HttpStatus(status.as_u16()));
        }

        response
            .text()
            .await
            .map_err(|err| SearchError::Network(err.to_string()))
    }
}

pub async fn search_songs(query: &str) -> Result<Page<Song>, SearchError> {
    SongSearchClient::new()?.search_songs(query).await
}

pub async fn more_songs(token: &str) -> Result<Page<Song>, SearchError> {
    SongSearchClient::new()?.more_songs(token).await
}

pub fn parse_first_page(body: &str) -> Result<Page<Song>, SearchError> {
    let root: Value = serde_json::from_str(body)
        .map_err(|err| SearchError::IncompatibleResponse(format!("invalid JSON: {err}")))?;
    reject_top_level_error(&root)?;

    let tabs = root
        .get("contents")
        .and_then(|c| c.get("tabbedSearchResultsRenderer"))
        .and_then(|t| t.get("tabs"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            SearchError::IncompatibleResponse(
                "missing contents.tabbedSearchResultsRenderer.tabs".to_string(),
            )
        })?;

    let selected_tab = select_tab(tabs).ok_or_else(|| {
        SearchError::IncompatibleResponse("no usable tabRenderer in tabs".to_string())
    })?;

    let section_contents = selected_tab
        .get("content")
        .and_then(|c| c.get("sectionListRenderer"))
        .and_then(|s| s.get("contents"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            SearchError::IncompatibleResponse(
                "missing tabRenderer.content.sectionListRenderer.contents".to_string(),
            )
        })?;

    let shelves: Vec<&Value> = section_contents
        .iter()
        .filter_map(|section| section.get("musicShelfRenderer"))
        .collect();

    if let Some(shelf) = pick_songs_shelf(&shelves) {
        return parse_shelf(shelf);
    }

    if is_valid_empty_sections(section_contents) {
        return Ok(Page {
            items: Vec::new(),
            next_page_token: None,
        });
    }

    Err(SearchError::IncompatibleResponse(
        "sectionListRenderer had neither musicShelfRenderer nor a recognized empty-state section"
            .to_string(),
    ))
}

pub fn parse_continuation_page(body: &str) -> Result<Page<Song>, SearchError> {
    let root: Value = serde_json::from_str(body)
        .map_err(|err| SearchError::IncompatibleResponse(format!("invalid JSON: {err}")))?;
    reject_top_level_error(&root)?;

    if let Some(shelf) = root.pointer("/continuationContents/musicShelfContinuation") {
        return parse_shelf(shelf);
    }
    if let Some(actions) = root["onResponseReceivedActions"].as_array() {
        for action in actions {
            if let Some(rows) = action.pointer("/appendContinuationItemsAction/continuationItems")
                .and_then(Value::as_array)
            {
                return parse_rows(rows, None);
            }
        }
    }
    Err(SearchError::IncompatibleResponse("missing song continuation rows".into()))
}

#[derive(Serialize)]
struct SearchRequest<'a> {
    context: InnertubeContext<'a>,
    query: &'a str,
    params: &'a str,
}

#[derive(Serialize)]
struct UnfilteredSearchRequest<'a> {
    context: InnertubeContext<'a>,
    query: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowseRequest<'a> {
    context: InnertubeContext<'a>,
    browse_id: &'a str,
}

#[derive(Serialize)]
struct ContinuationRequest<'a> {
    context: InnertubeContext<'a>,
    continuation: &'a str,
}

#[derive(Serialize)]
struct InnertubeContext<'a> {
    client: InnertubeClient<'a>,
}

impl<'a> InnertubeContext<'a> {
    fn web_remix() -> Self {
        Self {
            client: InnertubeClient {
                client_name: CLIENT_NAME,
                client_version: CLIENT_VERSION,
                hl: "en",
                gl: "US",
            },
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InnertubeClient<'a> {
    client_name: &'a str,
    client_version: &'a str,
    hl: &'a str,
    gl: &'a str,
}

pub(crate) fn reject_top_level_error(root: &Value) -> Result<(), SearchError> {
    if !root.is_object() {
        return Err(SearchError::IncompatibleResponse(
            "response root is not a JSON object".to_string(),
        ));
    }
    if let Some(err_obj) = root.get("error") {
        let message = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unspecified API error");
        return Err(SearchError::IncompatibleResponse(format!(
            "API returned error payload: {message}"
        )));
    }
    Ok(())
}

fn select_tab(tabs: &[Value]) -> Option<&Value> {
    let mut first_renderer = None;
    for entry in tabs {
        let Some(renderer) = entry.get("tabRenderer") else {
            continue;
        };
        if renderer.get("selected").and_then(Value::as_bool) == Some(true) {
            return Some(renderer);
        }
        if first_renderer.is_none() {
            first_renderer = Some(renderer);
        }
    }
    first_renderer
}

fn pick_songs_shelf<'a>(shelves: &[&'a Value]) -> Option<&'a Value> {
    for shelf in shelves {
        let title = shelf
            .get("title")
            .map(extract_plain_text)
            .unwrap_or_default();
        if title.eq_ignore_ascii_case("songs") {
            return Some(*shelf);
        }
    }
    shelves.first().copied()
}

fn is_valid_empty_sections(sections: &[Value]) -> bool {
    sections.iter().all(|section| {
        let Some(item_section) = section.get("itemSectionRenderer") else {
            return false;
        };
        let Some(contents) = item_section.get("contents").and_then(Value::as_array) else {
            return false;
        };
        contents.iter().all(|item| {
            item.get("messageRenderer").is_some()
                || item.get("didYouMeanRenderer").is_some()
                || item.get("showingResultsForRenderer").is_some()
                || item.get("backgroundPromoRenderer").is_some()
        })
    })
}

fn parse_shelf(shelf: &Value) -> Result<Page<Song>, SearchError> {
    let contents = shelf
        .get("contents")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            SearchError::IncompatibleResponse("shelf is missing contents array".to_string())
        })?;

    parse_rows(contents, extract_continuation_token(shelf))
}

fn parse_rows(contents: &[Value], mut next_page_token: Option<String>) -> Result<Page<Song>, SearchError> {
    let mut items = Vec::with_capacity(contents.len());

    for (index, entry) in contents.iter().enumerate() {
        if let Some(item_renderer) = entry.get("musicResponsiveListItemRenderer") {
            items.push(parse_song_item(item_renderer, index)?);
        } else if let Some(cont_renderer) = entry.get("continuationItemRenderer") {
            if next_page_token.is_none() {
                next_page_token = cont_renderer
                    .get("continuationEndpoint")
                    .and_then(|e| e.get("continuationCommand"))
                    .and_then(|c| c.get("token"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
        } else {
            return Err(SearchError::IncompatibleResponse(format!(
                "unrecognized shelf item at index {index}"
            )));
        }
    }

    Ok(Page {
        items,
        next_page_token,
    })
}

fn extract_continuation_token(shelf: &Value) -> Option<String> {
    let continuations = shelf.get("continuations")?.as_array()?;
    for entry in continuations {
        let token = entry
            .get("nextContinuationData")
            .and_then(|d| d.get("continuation"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(token) = token {
            return Some(token.to_string());
        }
    }
    None
}

pub(crate) fn parse_song_item(renderer: &Value, index: usize) -> Result<Song, SearchError> {
    let video_id = extract_video_id(renderer).ok_or_else(|| {
        SearchError::IncompatibleResponse(format!("song row {index} is missing a videoId"))
    })?;

    let flex_columns = renderer
        .get("flexColumns")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            SearchError::IncompatibleResponse(format!("song row {index} is missing flexColumns"))
        })?;

    let title_text_obj = flex_columns
        .first()
        .and_then(|c| c.get("musicResponsiveListItemFlexColumnRenderer"))
        .and_then(|r| r.get("text"))
        .ok_or_else(|| {
            SearchError::IncompatibleResponse(format!(
                "song row {index} is missing title column text"
            ))
        })?;

    let title = extract_plain_text(title_text_obj);
    if title.is_empty() {
        return Err(SearchError::IncompatibleResponse(format!(
            "song row {index} has an empty title"
        )));
    }

    let (artists, album, mut duration_secs) = match flex_columns.get(1) {
        Some(col) => {
            let meta_text = col
                .get("musicResponsiveListItemFlexColumnRenderer")
                .and_then(|r| r.get("text"))
                .ok_or_else(|| {
                    SearchError::IncompatibleResponse(format!(
                        "song row {index} has malformed metadata column"
                    ))
                })?;
            parse_metadata_column(meta_text)
        }
        None => (Vec::new(), None, None),
    };

    if duration_secs.is_none() {
        duration_secs = extract_fixed_column_duration(renderer);
    }
    //artist song lists put the album in its own column
    let album = album.or_else(|| {
        flex_columns.iter().skip(2).find_map(|col| {
            let runs = col.pointer("/musicResponsiveListItemFlexColumnRenderer/text/runs")?.as_array()?;
            runs.iter().find_map(|run| {
                let browse = run.pointer("/navigationEndpoint/browseEndpoint")?;
                let id = browse.get("browseId")?.as_str()?;
                let page_type = browse
                    .pointer("/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
                    .and_then(Value::as_str);
                let is_album = page_type == Some("MUSIC_PAGE_TYPE_ALBUM") || id.starts_with("MPREb_");
                if !is_album {
                    return None;
                }
                Some(Credit::linked(run.get("text")?.as_str()?.trim(), id))
            })
        })
    });

    Ok(Song {
        thumbnail_url: best_thumbnail(renderer.get("thumbnail")),
        video_id: VideoId(video_id),
        title,
        artists,
        album,
        duration_secs,
    })
}

/// browse id of a text run that links to the given kind of page
pub(crate) fn run_browse_id(run: &Value, page_type: &str) -> Option<BrowseId> {
    let endpoint = run.pointer("/navigationEndpoint/browseEndpoint")?;
    let actual = endpoint
        .pointer("/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")?
        .as_str()?;
    (actual == page_type)
        .then(|| endpoint.get("browseId")?.as_str().map(|id| BrowseId(id.to_owned())))
        .flatten()
}

/// largest https thumbnail under a `musicThumbnailRenderer`
pub(crate) fn best_thumbnail(thumbnail: Option<&Value>) -> Option<String> {
    thumbnail?
        .pointer("/musicThumbnailRenderer/thumbnail/thumbnails")?
        .as_array()?
        .iter()
        .rev()
        .filter_map(|image| image.get("url")?.as_str())
        .find(|url| url.starts_with("https://"))
        .map(str::to_owned)
}

pub(crate) fn extract_video_id(renderer: &Value) -> Option<String> {
    let from_playlist_item = renderer
        .get("playlistItemData")
        .and_then(|p| p.get("videoId"))
        .and_then(Value::as_str);

    let from_overlay = renderer
        .get("overlay")
        .and_then(|o| o.get("musicItemThumbnailOverlayRenderer"))
        .and_then(|r| r.get("content"))
        .and_then(|c| c.get("musicPlayButtonRenderer"))
        .and_then(|b| b.get("playNavigationEndpoint"))
        .and_then(|n| n.get("watchEndpoint"))
        .and_then(|w| w.get("videoId"))
        .and_then(Value::as_str);

    let from_title_run = renderer
        .get("flexColumns")
        .and_then(Value::as_array)
        .and_then(|cols| cols.first())
        .and_then(|c| c.get("musicResponsiveListItemFlexColumnRenderer"))
        .and_then(|r| r.get("text"))
        .and_then(|t| t.get("runs"))
        .and_then(Value::as_array)
        .and_then(|runs| {
            runs.iter().find_map(|run| {
                run.get("navigationEndpoint")
                    .and_then(|n| n.get("watchEndpoint"))
                    .and_then(|w| w.get("videoId"))
                    .and_then(Value::as_str)
            })
        });

    let from_item_nav = renderer
        .get("navigationEndpoint")
        .and_then(|n| n.get("watchEndpoint"))
        .and_then(|w| w.get("videoId"))
        .and_then(Value::as_str);

    [from_playlist_item, from_overlay, from_title_run, from_item_nav]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|id| !id.is_empty())
        .map(str::to_string)
}

fn extract_fixed_column_duration(renderer: &Value) -> Option<u64> {
    let cols = renderer.get("fixedColumns")?.as_array()?;
    for col in cols {
        let Some(text_obj) = col
            .get("musicResponsiveListItemFixedColumnRenderer")
            .and_then(|r| r.get("text"))
        else {
            continue;
        };
        let text = extract_plain_text(text_obj);
        if let Some(secs) = parse_duration_secs(&text) {
            return Some(secs);
        }
    }
    None
}

pub(crate) fn extract_plain_text(text_obj: &Value) -> String {
    if let Some(runs) = text_obj.get("runs").and_then(Value::as_array) {
        let mut combined = String::new();
        for run in runs {
            if let Some(part) = run.get("text").and_then(Value::as_str) {
                combined.push_str(part);
            }
        }
        return combined.trim().to_string();
    }
    text_obj
        .get("simpleText")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string()
}

struct RunPiece<'a> {
    text: &'a str,
    page_type: Option<&'a str>,
    browse_id: Option<&'a str>,
    has_nav: bool,
}

fn parse_metadata_column(text_obj: &Value) -> (Vec<Credit>, Option<Credit>, Option<u64>) {
    let mut segments: Vec<Vec<RunPiece<'_>>> = vec![Vec::new()];

    if let Some(runs) = text_obj.get("runs").and_then(Value::as_array) {
        for run in runs {
            let Some(text) = run.get("text").and_then(Value::as_str) else {
                continue;
            };
            let nav = run.get("navigationEndpoint");
            let has_nav = nav.is_some();
            let browse = nav.and_then(|n| n.get("browseEndpoint"));
            let browse_id = browse.and_then(|b| b.get("browseId")).and_then(Value::as_str);
            let page_type = browse
                .and_then(|b| b.get("browseEndpointContextSupportedConfigs"))
                .and_then(|c| c.get("browseEndpointContextMusicConfig"))
                .and_then(|m| m.get("pageType"))
                .and_then(Value::as_str);

            if !has_nav && text.contains('•') {
                let mut parts = text.split('•');
                if let Some(first) = parts.next() {
                    if !first.trim().is_empty() {
                        segments.last_mut().unwrap().push(RunPiece {
                            text: first,
                            page_type,
                            browse_id,
                            has_nav,
                        });
                    }
                }
                for part in parts {
                    segments.push(Vec::new());
                    if !part.trim().is_empty() {
                        segments.last_mut().unwrap().push(RunPiece {
                            text: part,
                            page_type,
                            browse_id,
                            has_nav,
                        });
                    }
                }
            } else {
                segments.last_mut().unwrap().push(RunPiece {
                    text,
                    page_type,
                    browse_id,
                    has_nav,
                });
            }
        }
    } else if let Some(simple) = text_obj.get("simpleText").and_then(Value::as_str) {
        for part in simple.split('•') {
            segments.push(vec![RunPiece {
                text: part,
                page_type: None,
                browse_id: None,
                has_nav: false,
            }]);
        }
    }

    segments.retain(|seg| seg.iter().any(|piece| !piece.text.trim().is_empty()));
    if segments.is_empty() {
        return (Vec::new(), None, None);
    }

    let artist_idx = if segments.len() >= 2 && is_kind_prefix(&segments[0], &segments[1]) {
        1
    } else {
        0
    };

    let artists = extract_artists(&segments[artist_idx]);
    let rest = &segments[artist_idx + 1..];

    let mut album_idx = None;
    let mut album = None;
    for (idx, seg) in rest.iter().enumerate() {
        if let Some(piece) = seg.iter().find(|p| is_album_piece(p)) {
            let text = join_segment_text(seg);
            if !text.is_empty() {
                album = Some(Credit {
                    name: text,
                    browse_id: piece.browse_id.map(|id| BrowseId(id.to_string())),
                });
                album_idx = Some(idx);
                break;
            }
        }
    }

    let mut duration_idx = None;
    let mut duration_secs = None;
    for (idx, seg) in rest.iter().enumerate().rev() {
        if Some(idx) == album_idx || seg.iter().any(|p| p.has_nav) {
            continue;
        }
        let text = join_segment_text(seg);
        if let Some(secs) = parse_duration_secs(&text) {
            duration_secs = Some(secs);
            duration_idx = Some(idx);
            break;
        }
    }

    // Fallback for responses where an album segment has no browseEndpoint:
    // keep view/play counts excluded so tracks without an album stay None.
    if album.is_none() {
        for (idx, seg) in rest.iter().enumerate() {
            if Some(idx) == duration_idx || seg.iter().any(|p| p.has_nav) {
                continue;
            }
            let text = join_segment_text(seg);
            if !text.is_empty()
                && parse_duration_secs(&text).is_none()
                && !is_view_or_play_count(&text)
            {
                album = Some(Credit::unlinked(text));
                break;
            }
        }
    }

    (artists, album, duration_secs)
}

fn is_kind_prefix(first: &[RunPiece<'_>], second: &[RunPiece<'_>]) -> bool {
    if first.iter().any(|p| p.has_nav) {
        return false;
    }
    let first_text = join_segment_text(first);
    let is_type_label =
        first_text.eq_ignore_ascii_case("song") || first_text.eq_ignore_ascii_case("video");
    if !is_type_label {
        return false;
    }
    second.iter().any(|p| {
        matches!(
            p.page_type,
            Some("MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_USER_CHANNEL")
        )
    })
}

fn is_album_piece(piece: &RunPiece<'_>) -> bool {
    piece.page_type == Some("MUSIC_PAGE_TYPE_ALBUM")
        || piece
            .browse_id
            .is_some_and(|id| id.starts_with("MPREb_"))
}

fn extract_artists(segment: &[RunPiece<'_>]) -> Vec<Credit> {
    let mut artists = Vec::new();
    for piece in segment {
        let trimmed = piece.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !piece.has_nav && matches!(trimmed, "," | "&") {
            continue;
        }
        //only artist pages browse as artists, uploader channels get looked up by name
        let browse_id = piece
            .browse_id
            .filter(|_| piece.page_type == Some("MUSIC_PAGE_TYPE_ARTIST"))
            .map(|id| BrowseId(id.to_string()));
        artists.push(Credit { name: trimmed.to_string(), browse_id });
    }
    artists
}

fn join_segment_text(segment: &[RunPiece<'_>]) -> String {
    let mut out = String::new();
    for piece in segment {
        out.push_str(piece.text);
    }
    out.trim().to_string()
}

pub(crate) fn parse_duration_secs(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    let mut parts = trimmed.split(':');
    let first = parts.next()?;
    let second = parts.next()?;
    let third = parts.next();
    if parts.next().is_some() {
        return None;
    }

    let parse_digits = |s: &str| -> Option<u64> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse::<u64>().ok()
    };

    match third {
        None => {
            let mins = parse_digits(first)?;
            let secs = parse_digits(second)?;
            if secs >= 60 {
                return None;
            }
            mins.checked_mul(60)?.checked_add(secs)
        }
        Some(secs_str) => {
            let hours = parse_digits(first)?;
            let mins = parse_digits(second)?;
            let secs = parse_digits(secs_str)?;
            if mins >= 60 || secs >= 60 {
                return None;
            }
            hours
                .checked_mul(3600)?
                .checked_add(mins.checked_mul(60)?)?
                .checked_add(secs)
        }
    }
}

fn is_view_or_play_count(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let prefix = [" views", " view", " plays", " play", " watching", " listeners"]
        .into_iter()
        .find_map(|suffix| lower.strip_suffix(suffix));
    let Some(prefix) = prefix else {
        return false;
    };
    let count = prefix.trim();
    count == "no" || count.as_bytes().first().is_some_and(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Credit;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const FIRST_PAGE_FIXTURE: &str = include_str!("../fixtures/search/first_page.json");
    const CONTINUATION_FIXTURE: &str = include_str!("../fixtures/search/continuation.json");
    const MISSING_ALBUM_FIXTURE: &str = include_str!("../fixtures/search/missing_album.json");
    const EMPTY_FIXTURE: &str = include_str!("../fixtures/search/empty.json");
    const UNRECOGNIZED_FIXTURE: &str = include_str!("../fixtures/search/unrecognized.json");

    #[test]
    fn parses_an_append_action_with_a_trailing_continuation_token() {
        let shelf: Value = serde_json::from_str(CONTINUATION_FIXTURE).unwrap();
        let mut rows = shelf.pointer("/continuationContents/musicShelfContinuation/contents")
            .unwrap().as_array().unwrap().clone();
        rows.push(serde_json::json!({"continuationItemRenderer": {
            "continuationEndpoint": {"continuationCommand": {"token": "page-three"}}
        }}));
        let body = serde_json::json!({"onResponseReceivedActions": [
            {"appendContinuationItemsAction": {"continuationItems": rows}}
        ]});
        let page = parse_continuation_page(&body.to_string()).unwrap();
        assert_eq!(page.items, parse_continuation_page(CONTINUATION_FIXTURE).unwrap().items);
        assert_eq!(page.next_page_token.as_deref(), Some("page-three"));
    }

    #[test]
    fn parses_first_page_fixture_in_server_order() {
        let page = parse_first_page(FIRST_PAGE_FIXTURE).expect("first page should parse");
        assert!(page.next_page_token.is_some());
        assert_eq!(
            page.items,
            vec![
                Song {
                    thumbnail_url: Some("https://yt3.googleusercontent.com/hIMMxILHagqf_V5itwkb97bNtsPheyYai6_lDgsWzZ3b8yAyN1uq0PlKapRkFU6yVAQMfKE0qDnqrosWQQ=w120-h120-l90-rj".to_owned()),
                    video_id: VideoId("MfO6EYbVBFw".to_string()),
                    title: "Digital Love (Radio Edit)".to_string(),
                    artists: vec![Credit::linked("Daft Punk", "UCRr1xG_2WIDs18a6cIiCxeA")],
                    album: Some(Credit::linked("Digital Love", "MPREb_Arz8hqNc8Ns")),
                    duration_secs: Some(4 * 60 + 1),
                },
                Song {
                    thumbnail_url: Some("https://yt3.googleusercontent.com/qrY7xjdjqL0FEneZKHk845JeeFjdWOgexUa_BhsUxskJ2iflhzpbofqGJZBcPHDGU9JjoZflE4yn3P74=w120-h120-l90-rj".to_owned()),
                    video_id: VideoId("JhulBGMA7G4".to_string()),
                    title: "Harder, Better, Faster, Stronger".to_string(),
                    artists: vec![Credit::linked("Daft Punk", "UCRr1xG_2WIDs18a6cIiCxeA")],
                    album: Some(Credit::linked("Discovery", "MPREb_7ltM34kr0mH")),
                    duration_secs: Some(3 * 60 + 47),
                },
                Song {
                    thumbnail_url: Some("https://yt3.googleusercontent.com/krM0KEoLIpAlhIVElhwK2BA7ltTcqXV8KUR4R7arZABEjKkEmVcVmhAu-kyDW7jXw8eZPawgONGs-g4drQ=w120-h120-l90-rj".to_owned()),
                    video_id: VideoId("uSFXOBaqiR8".to_string()),
                    title: "Veridis Quo (Edit)".to_string(),
                    artists: vec![Credit::linked("Daft Punk", "UCRr1xG_2WIDs18a6cIiCxeA")],
                    album: Some(Credit::linked("Veridis Quo", "MPREb_ACdoDdB5hLk")),
                    duration_secs: Some(2 * 60 + 45),
                },
                Song {
                    thumbnail_url: Some("https://yt3.googleusercontent.com/N55arCGj69gtw6thXK8JUPisxoVYiwuIEQ7I6SGlkEyNcSJ7xIWPe76Vuu1SiUqRyx5w9qvR_zV8fV3CWQ=w120-h120-l90-rj".to_owned()),
                    video_id: VideoId("khnokW3Mw24".to_string()),
                    title: "Instant Crush (feat. Julian Casablancas)".to_string(),
                    artists: vec![
                        Credit::linked("Daft Punk", "UCRr1xG_2WIDs18a6cIiCxeA"),
                        Credit::linked("Julian Casablancas", "UCWhpbdGLnR8XtXLr0yl2nYA"),
                    ],
                    album: Some(Credit::linked("Random Access Memories", "MPREb_K8qWMWVqXGi")),
                    duration_secs: Some(5 * 60 + 38),
                },
                Song {
                    thumbnail_url: Some("https://yt3.googleusercontent.com/wY7kATQ2X8UkxWku6-JuLMCfjoIP4V5Mc9B24wV_bNcombU5iOTEPIgRax9iuIpgGcBbsTuF2lhsSyPO=w120-h120-l90-rj".to_owned()),
                    video_id: VideoId("NOMa56y_Was".to_string()),
                    title: "End of Line (From \"TRON: Legacy\"/Score)".to_string(),
                    artists: vec![Credit::linked("Daft Punk", "UCRr1xG_2WIDs18a6cIiCxeA")],
                    album: Some(Credit::linked("TRON: Legacy", "MPREb_BQHrCwSBM37")),
                    duration_secs: Some(2 * 60 + 37),
                },
            ]
        );
    }

    #[test]
    fn parses_continuation_fixture_in_server_order() {
        let page =
            parse_continuation_page(CONTINUATION_FIXTURE).expect("continuation should parse");
        assert!(page.next_page_token.is_some());
        assert_eq!(
            page.items,
            vec![
                Song {
                    thumbnail_url: Some("https://yt3.googleusercontent.com/5wx-BRD9YluvTOH8B-tmX7HPsJYWvMYOpYW3fKAyw2aC0359SXB5ntI6W_EUmLWhSXg9C_2hQTAsL6Wi=w120-h120-l90-rj".to_owned()),
                    video_id: VideoId("Cnm5UZlcJzU".to_string()),
                    title: "The Son of Flynn (Remixed by Ki:Theory)".to_string(),
                    artists: vec![Credit::linked("Daft Punk", "UCRr1xG_2WIDs18a6cIiCxeA")],
                    album: Some(Credit::linked("TRON: Legacy Reconfigured", "MPREb_HsRdpN0CvLO")),
                    duration_secs: Some(4 * 60 + 52),
                },
                Song {
                    thumbnail_url: Some("https://yt3.googleusercontent.com/5wx-BRD9YluvTOH8B-tmX7HPsJYWvMYOpYW3fKAyw2aC0359SXB5ntI6W_EUmLWhSXg9C_2hQTAsL6Wi=w120-h120-l90-rj".to_owned()),
                    video_id: VideoId("LXetZiLyiIw".to_string()),
                    title: "Solar Sailer (Remixed by Pretty Lights)".to_string(),
                    artists: vec![Credit::linked("Daft Punk", "UCRr1xG_2WIDs18a6cIiCxeA")],
                    album: Some(Credit::linked("TRON: Legacy Reconfigured", "MPREb_HsRdpN0CvLO")),
                    duration_secs: Some(4 * 60 + 33),
                },
                Song {
                    thumbnail_url: Some("https://yt3.googleusercontent.com/wY7kATQ2X8UkxWku6-JuLMCfjoIP4V5Mc9B24wV_bNcombU5iOTEPIgRax9iuIpgGcBbsTuF2lhsSyPO=w120-h120-l90-rj".to_owned()),
                    video_id: VideoId("0mcSoEQ9UOU".to_string()),
                    title: "Rectifier (From \"TRON: Legacy\"/Score)".to_string(),
                    artists: vec![Credit::linked("Daft Punk", "UCRr1xG_2WIDs18a6cIiCxeA")],
                    album: Some(Credit::linked("TRON: Legacy", "MPREb_BQHrCwSBM37")),
                    duration_secs: Some(2 * 60 + 15),
                },
                Song {
                    thumbnail_url: Some("https://yt3.googleusercontent.com/TDi8v62WJ6d-EcnAAAuAUIioLbBaxbUHGRvGRKmqBZ35fluw70DCbQUd4b2-d9T6IQaL1LCzKgOA8Vgm=w120-h120-l90-rj".to_owned()),
                    video_id: VideoId("kDfejbzHp_U".to_string()),
                    title: "Mothership Reconnection [(Daft Punk Remix)] (feat. Parliament & Funkadelic)".to_string(),
                    artists: vec![Credit::linked("Scott Grooves", "UCQxiQhT1-6jdiBYOGlOsZmg")],
                    album: Some(Credit::linked("Musique, Vol. 1", "MPREb_ZPoXVFnedOB")),
                    duration_secs: Some(4 * 60 + 1),
                },
            ]
        );
    }

    #[test]
    fn parses_missing_album_fixture_without_confusing_views_for_album() {
        let page = parse_first_page(MISSING_ALBUM_FIXTURE).expect("missing album fixture parses");
        assert_eq!(
            page.items,
            vec![
                Song {
                    thumbnail_url: Some("https://i.ytimg.com/vi/uRZAQRhPHuE/hqdefault.jpg?sqp=-oaymwEWCJADEOEBIAQqCggAEOADGC0guwJIWg&rs=AMzJL3mqWGuBNpANc1OmJghx7R7Iz51TSw".to_owned()),
                    video_id: VideoId("uRZAQRhPHuE".to_string()),
                    title: "Rush E | Impossible Piano Remix | Black MIDI".to_string(),
                    artists: vec![Credit::unlinked("BOOSTutorial Piano")],
                    album: None,
                    duration_secs: Some(2 * 60 + 31),
                },
                Song {
                    thumbnail_url: Some("https://yt3.googleusercontent.com/pKhkm6Zw4FV8GV-ixQBLJdKseWTAhIg65tDlm-x1h2PCzJTZ4ErqtOpIzt4AVEFFBhcJ8KsDD0eunNfzKg=w120-h120-l90-rj".to_owned()),
                    video_id: VideoId("fkcY515RFzY".to_string()),
                    title: "Excellent Piano Music".to_string(),
                    artists: vec![Credit::linked("Deep Sleep Music Academy", "UCUo-jiyfwvyy7kSyV_kx_HA")],
                    album: Some(Credit::linked("Relaxing Piano Music", "MPREb_xwY2SMEhhEh")),
                    duration_secs: Some(2 * 60 + 31),
                },
                Song {
                    thumbnail_url: Some("https://yt3.googleusercontent.com/E2PMQR6RwUnOQuQKZ8lahbxLbBQP2S2w7wb1F6_geF3HEQBKZKF7Qn4G6qv5UBppd50bPmtOvfdvd3jW=w120-h120-l90-rj".to_owned()),
                    video_id: VideoId("Ddl-PS0q70E".to_string()),
                    title: "Rush E".to_string(),
                    artists: vec![Credit::linked("Sheet Music Boss", "UCdrVkVOyKz0qqduGT55Cy0A")],
                    album: Some(Credit::linked("Rush Collection", "MPREb_ALOlwAxP8tn")),
                    duration_secs: Some(2 * 60 + 25),
                },
                Song {
                    thumbnail_url: Some("https://i.ytimg.com/vi/WxnxkVu_OKs/hqdefault.jpg?sqp=-oaymwEWCJADEOEBIAQqCggAEOADGC0guwJIWg&rs=AMzJL3l0_YxPs1GXLxrjj2FsTY8fyTNNaA".to_owned()),
                    video_id: VideoId("WxnxkVu_OKs".to_string()),
                    title: "Rush E (Hard)｜Cover by Dreaming Piano".to_string(),
                    artists: vec![Credit::unlinked("Dreaming Piano")],
                    album: None,
                    duration_secs: Some(60 + 27),
                },
            ]
        );
    }

    #[test]
    fn parses_valid_empty_fixture() {
        let page = parse_first_page(EMPTY_FIXTURE).expect("empty fixture should be Ok");
        assert!(page.items.is_empty());
        assert_eq!(page.next_page_token, None);
    }

    #[test]
    fn rejects_unrecognized_fixture_as_incompatible() {
        let first_err = parse_first_page(UNRECOGNIZED_FIXTURE)
            .expect_err("unrecognized first page must fail");
        assert!(matches!(first_err, SearchError::IncompatibleResponse(_)));

        let cont_err = parse_continuation_page(UNRECOGNIZED_FIXTURE)
            .expect_err("unrecognized continuation must fail");
        assert!(matches!(cont_err, SearchError::IncompatibleResponse(_)));
    }

    #[test]
    fn distinguishes_empty_shelf_from_malformed_item_and_schema_changes() {
        let empty_shelf = r#"{
            "contents": {
                "tabbedSearchResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "selected": true,
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicShelfRenderer": {
                                            "title": {"runs": [{"text": "Songs"}]},
                                            "contents": []
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        }"#;
        let page = parse_first_page(empty_shelf).expect("empty shelf is valid empty");
        assert!(page.items.is_empty());
        assert_eq!(page.next_page_token, None);

        let missing_video_id = r#"{
            "contents": {
                "tabbedSearchResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "selected": true,
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicShelfRenderer": {
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "flexColumns": [
                                                        {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Some Song"}]}}},
                                                        {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Some Artist"}]}}}
                                                    ]
                                                }
                                            }]
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        }"#;
        let err = parse_first_page(missing_video_id)
            .expect_err("row missing videoId must be incompatible, not dropped");
        assert!(matches!(err, SearchError::IncompatibleResponse(_)));

        let invalid_json = parse_first_page("{not json");
        assert!(matches!(invalid_json, Err(SearchError::IncompatibleResponse(_))));
    }

    #[test]
    fn handles_multi_artist_ampersand_in_name_numeric_album_and_hms_duration() {
        let payload = r#"{
            "continuationContents": {
                "musicShelfContinuation": {
                    "contents": [
                        {
                            "musicResponsiveListItemRenderer": {
                                "playlistItemData": {"videoId": "vid1"},
                                "flexColumns": [
                                    {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "The Story of O.J."}]}}},
                                    {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [
                                        {"text": "JAŸ-Z", "navigationEndpoint": {"browseEndpoint": {"browseId": "UC1", "browseEndpointContextSupportedConfigs": {"browseEndpointContextMusicConfig": {"pageType": "MUSIC_PAGE_TYPE_ARTIST"}}}}},
                                        {"text": " • "},
                                        {"text": "4:44", "navigationEndpoint": {"browseEndpoint": {"browseId": "MPREb_1", "browseEndpointContextSupportedConfigs": {"browseEndpointContextMusicConfig": {"pageType": "MUSIC_PAGE_TYPE_ALBUM"}}}}},
                                        {"text": " • "},
                                        {"text": "3:52"}
                                    ]}}}
                                ]
                            }
                        },
                        {
                            "musicResponsiveListItemRenderer": {
                                "playlistItemData": {"videoId": "vid2"},
                                "flexColumns": [
                                    {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": "Long Mix"}]}}},
                                    {"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [
                                        {"text": "Jesse & Joy", "navigationEndpoint": {"browseEndpoint": {"browseId": "UC2", "browseEndpointContextSupportedConfigs": {"browseEndpointContextMusicConfig": {"pageType": "MUSIC_PAGE_TYPE_ARTIST"}}}}},
                                        {"text": ", "},
                                        {"text": "Artist B", "navigationEndpoint": {"browseEndpoint": {"browseId": "UC3", "browseEndpointContextSupportedConfigs": {"browseEndpointContextMusicConfig": {"pageType": "MUSIC_PAGE_TYPE_ARTIST"}}}}},
                                        {"text": " & "},
                                        {"text": "Artist C", "navigationEndpoint": {"browseEndpoint": {"browseId": "UC4", "browseEndpointContextSupportedConfigs": {"browseEndpointContextMusicConfig": {"pageType": "MUSIC_PAGE_TYPE_ARTIST"}}}}},
                                        {"text": " • "},
                                        {"text": "1:02:03"}
                                    ]}}}
                                ]
                            }
                        }
                    ]
                }
            }
        }"#;
        let page = parse_continuation_page(payload).expect("edge cases should parse");
        assert_eq!(page.next_page_token, None);
        assert_eq!(
            page.items,
            vec![
                Song {
                    thumbnail_url: None,
                    video_id: VideoId("vid1".to_string()),
                    title: "The Story of O.J.".to_string(),
                    artists: vec![Credit::linked("JAŸ-Z", "UC1")],
                    album: Some(Credit::linked("4:44", "MPREb_1")),
                    duration_secs: Some(3 * 60 + 52),
                },
                Song {
                    thumbnail_url: None,
                    video_id: VideoId("vid2".to_string()),
                    title: "Long Mix".to_string(),
                    artists: vec![
                        Credit::linked("Jesse & Joy", "UC2"),
                        Credit::linked("Artist B", "UC3"),
                        Credit::linked("Artist C", "UC4"),
                    ],
                    album: None,
                    duration_secs: Some(3600 + 2 * 60 + 3),
                },
            ]
        );
    }

    async fn serve_once(status_line: &str, body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let status = status_line.to_string();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buf = vec![0u8; 8192];
            let mut total = Vec::new();
            loop {
                let n = socket.read(&mut buf).await.expect("read");
                if n == 0 {
                    break;
                }
                total.extend_from_slice(&buf[..n]);
                if let Some(hdr_end) = total.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers_str = String::from_utf8_lossy(&total[..hdr_end]);
                    let content_len = headers_str
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if total.len() >= hdr_end + 4 + content_len {
                        break;
                    }
                }
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.expect("write");
            String::from_utf8_lossy(&total).to_string()
        });
        (format!("http://{addr}/youtubei/v1"), handle)
    }

    #[tokio::test]
    async fn client_sends_signed_out_songs_request_and_continuation() {
        let (endpoint, handle) = serve_once("200 OK", FIRST_PAGE_FIXTURE).await;
        let client = SongSearchClient::with_base_url(endpoint).expect("client");
        let page = client.search_songs("daft punk").await.expect("search");
        assert_eq!(page.items.len(), 5);
        assert!(page.next_page_token.is_some());

        let raw_req = handle.await.expect("server join");
        let lower_req = raw_req.to_ascii_lowercase();
        assert!(raw_req.starts_with("POST /youtubei/v1/search"));
        assert!(!lower_req.contains("\ncookie:"));
        assert!(!lower_req.contains("\nauthorization:"));
        assert!(raw_req.contains(r#""query":"daft punk""#));
        assert!(raw_req.contains(SONGS_FILTER_PARAMS));
        assert!(raw_req.contains(r#""clientName":"WEB_REMIX""#));

        let (cont_endpoint, cont_handle) = serve_once("200 OK", CONTINUATION_FIXTURE).await;
        let cont_client = SongSearchClient::with_base_url(cont_endpoint).expect("client");
        let cont_page = cont_client
            .more_songs(page.next_page_token.as_deref().unwrap())
            .await
            .expect("continuation");
        assert_eq!(cont_page.items.len(), 4);

        let cont_req = cont_handle.await.expect("server join");
        let lower_cont_req = cont_req.to_ascii_lowercase();
        assert!(!lower_cont_req.contains("\ncookie:"));
        assert!(!lower_cont_req.contains("\nauthorization:"));
        assert!(cont_req.contains(r#""continuation":"#));
    }

    #[tokio::test]
    async fn client_reports_http_status_empty_token_and_whitespace_query() {
        let (endpoint, _handle) = serve_once("503 Service Unavailable", "{}").await;
        let client = SongSearchClient::with_base_url(endpoint).expect("client");
        let err = client.search_songs("daft punk").await.expect_err("503");
        assert_eq!(err, SearchError::HttpStatus(503));

        let blank_page = client.search_songs("   ").await.expect("blank query");
        assert!(blank_page.items.is_empty());
        assert_eq!(blank_page.next_page_token, None);

        let token_err = client.more_songs("  ").await.expect_err("blank token");
        assert_eq!(token_err, SearchError::InvalidContinuationToken);
    }

    #[tokio::test]
    async fn client_sends_signed_out_explore_browse_request() {
        const EXPLORE_FIXTURE: &str = include_str!("../fixtures/explore/explore.json");
        let (endpoint, handle) = serve_once("200 OK", EXPLORE_FIXTURE).await;
        let client = SongSearchClient::with_base_url(endpoint).expect("client");
        let feed = client.explore().await.expect("explore");
        assert_eq!(feed.shelves.len(), 1);

        let raw_req = handle.await.expect("server join");
        let lower_req = raw_req.to_ascii_lowercase();
        assert!(!lower_req.contains("\ncookie:"));
        assert!(!lower_req.contains("\nauthorization:"));
        assert!(raw_req.contains(r#""browseId":"FEmusic_explore""#));
        assert!(raw_req.contains(r#""clientName":"WEB_REMIX""#));
    }

    #[tokio::test]
    #[ignore = "live network check against public music.youtube.com"]
    async fn live_signed_out_explore() {
        let feed = SongSearchClient::new()
            .expect("client")
            .explore()
            .await
            .expect("live explore should parse");
        assert!(feed.shelves.iter().any(|shelf| !shelf.songs().is_empty()));
    }

    #[tokio::test]
    #[ignore = "live network check against public music.youtube.com"]
    async fn live_signed_out_songs_search_and_continuation() {
        let page1 = search_songs("daft punk")
            .await
            .expect("live search_songs should succeed");
        assert!(!page1.items.is_empty(), "expected non-empty live results");
        for song in &page1.items {
            assert!(!song.video_id.0.is_empty());
            assert!(!song.title.is_empty());
        }

        let token = page1
            .next_page_token
            .as_deref()
            .expect("expected continuation token for daft punk");
        let page2 = more_songs(token)
            .await
            .expect("live more_songs should succeed");
        assert!(!page2.items.is_empty(), "expected non-empty continuation");
        assert_ne!(
            page1.items[0].video_id, page2.items[0].video_id,
            "continuation should advance past first page"
        );

        let empty = search_songs("\"qqxzv_zzkkjw_0000_no_match\"")
            .await
            .expect("live zero-result query should return Ok(empty)");
        assert!(empty.items.is_empty());
        assert_eq!(empty.next_page_token, None);
    }
}
