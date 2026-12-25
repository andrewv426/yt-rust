use std::time::Duration;

use serde_json::{Value, json};

use crate::model::{Credit, ShelfSong, Song, VideoId};
use crate::song_search::{
    SearchError, extract_plain_text, parse_duration_secs, reject_top_level_error,
};

// YouTube's TV client accepts the app's Google OAuth token, which the music web client rejects
const NEXT_URL: &str = "https://www.youtube.com/youtubei/v1/next?prettyPrint=false";
const TV_ORIGIN: &str = "https://www.youtube.com";
const TV_USER_AGENT: &str = "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/Version";
const TV_CLIENT_ID: &str = "7";
const TV_CLIENT_VERSION: &str = "5.20260707";
const MY_MIX_PLAYLIST_ID: &str = "RDMM";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub struct MixClient {
    http: reqwest::Client,
    endpoint: String,
}

impl MixClient {
    pub fn new() -> Result<Self, SearchError> {
        Self::with_endpoint(NEXT_URL)
    }

    pub fn with_endpoint(endpoint: impl Into<String>) -> Result<Self, SearchError> {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|err| SearchError::Network(err.to_string()))?;
        Ok(Self {
            http,
            endpoint: endpoint.into(),
        })
    }

    /// The signed-in listener's "My Mix", built by YouTube from their history.
    pub async fn my_mix(&self, access_token: &str) -> Result<Vec<ShelfSong>, SearchError> {
        let body = json!({
            "context": {
                "client": {
                    "clientName": "TVHTML5",
                    "clientVersion": TV_CLIENT_VERSION,
                    "hl": "en",
                    "gl": "US",
                    "userAgent": TV_USER_AGENT,
                }
            },
            "playlistId": MY_MIX_PLAYLIST_ID,
        });
        let response = self
            .http
            .post(&self.endpoint)
            .header(reqwest::header::USER_AGENT, TV_USER_AGENT)
            .header(reqwest::header::ORIGIN, TV_ORIGIN)
            .header("X-YouTube-Client-Name", TV_CLIENT_ID)
            .header("X-YouTube-Client-Version", TV_CLIENT_VERSION)
            .bearer_auth(access_token)
            .json(&body)
            .send()
            .await
            .map_err(|err| SearchError::Network(err.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(SearchError::HttpStatus(status.as_u16()));
        }
        let text = response
            .text()
            .await
            .map_err(|err| SearchError::Network(err.to_string()))?;
        parse_mix(&text)
    }
}

pub fn parse_mix(body: &str) -> Result<Vec<ShelfSong>, SearchError> {
    let root: Value = serde_json::from_str(body)
        .map_err(|err| SearchError::IncompatibleResponse(format!("invalid JSON: {err}")))?;
    reject_top_level_error(&root)?;
    let items = root
        .pointer("/contents/singleColumnWatchNextResults/playlist/playlist/contents")
        .and_then(Value::as_array)
        .ok_or_else(|| SearchError::IncompatibleResponse("missing mix queue".into()))?;

    let songs: Vec<ShelfSong> = items
        .iter()
        .filter_map(queue_video)
        .filter_map(parse_queue_video)
        .collect();
    if songs.is_empty() {
        return Err(SearchError::IncompatibleResponse("mix has no playable songs".into()));
    }
    Ok(songs)
}

// signed-in queues wrap each song with its music-video counterpart; the primary entry is the song
fn queue_video(item: &Value) -> Option<&Value> {
    item.get("playlistPanelVideoRenderer").or_else(|| {
        item.pointer("/playlistPanelVideoWrapperRenderer/primaryRenderer/playlistPanelVideoRenderer")
    })
}

fn parse_queue_video(video: &Value) -> Option<ShelfSong> {
    let video_id = video
        .get("videoId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())?;
    let title = video
        .get("title")
        .map(extract_plain_text)
        .filter(|title| !title.is_empty())?;
    let artists = video
        .get("shortBylineText")
        .map(extract_plain_text)
        .filter(|artist| !artist.is_empty())
        .map(Credit::unlinked)
        .into_iter()
        .collect();
    let duration_secs = video
        .get("lengthText")
        .map(extract_plain_text)
        .and_then(|text| parse_duration_secs(&text));
    let thumbnail_url = video
        .pointer("/thumbnail/thumbnails")
        .and_then(Value::as_array)
        .and_then(|images| {
            images
                .iter()
                .rev()
                .filter_map(|image| image.get("url")?.as_str())
                .find(|url| url.starts_with("https://"))
        })
        .map(str::to_owned);

    Some(ShelfSong {
        song: Song {
            video_id: VideoId(video_id.to_owned()),
            title,
            thumbnail_url,
            artists,
            album: None,
            duration_secs,
        },
        detail: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MY_MIX_FIXTURE: &str = include_str!("../fixtures/mix/my_mix.json");

    #[test]
    fn parses_queue_songs_and_takes_the_primary_of_a_wrapped_entry() {
        let songs = parse_mix(MY_MIX_FIXTURE).expect("mix fixture parses");
        let ids: Vec<&str> = songs.iter().map(|s| s.song.video_id.0.as_str()).collect();
        assert_eq!(
            ids,
            ["spbagny8OjM", "FUD1_oDIK4w", "rcW-QwI7nAc", "lmDfmilZ4Xo", "h8Vvhba2vJ0", "kt1Edu0dbvY"]
        );
        let first = &songs[0].song;
        assert_eq!(first.title, "UWAIE - KAPO (Video Oficial)");
        assert_eq!(first.artists, [Credit::unlinked("Kapo")]);
        assert_eq!(first.duration_secs, Some(172));
        assert!(first.thumbnail_url.as_deref().is_some_and(|url| url.starts_with("https://")));
        assert_eq!(songs[2].song.title, "NO CRY - KAPO (Visualizer)");
    }

    #[test]
    fn rejects_an_empty_or_unrecognized_queue() {
        let empty = r#"{"contents":{"singleColumnWatchNextResults":{"playlist":{"playlist":{"contents":[]}}}}}"#;
        assert!(matches!(parse_mix(empty), Err(SearchError::IncompatibleResponse(_))));
        assert!(matches!(parse_mix(r#"{"contents":{}}"#), Err(SearchError::IncompatibleResponse(_))));
        assert!(matches!(
            parse_mix(r#"{"error":{"message":"denied"}}"#),
            Err(SearchError::IncompatibleResponse(_))
        ));
    }

    #[tokio::test]
    async fn client_sends_the_token_to_the_tv_next_endpoint() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = Vec::new();
            let mut buf = vec![0u8; 8192];
            loop {
                let n = socket.read(&mut buf).await.expect("read");
                request.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&request).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{MY_MIX_FIXTURE}",
                MY_MIX_FIXTURE.len()
            );
            socket.write_all(reply.as_bytes()).await.expect("write");
            String::from_utf8_lossy(&request).to_string()
        });

        let client = MixClient::with_endpoint(format!("http://{addr}/youtubei/v1/next")).expect("client");
        let songs = client.my_mix("test-token").await.expect("my mix");
        assert_eq!(songs.len(), 6);

        let request = server.await.expect("server join");
        let lower = request.to_ascii_lowercase();
        assert!(lower.contains("\r\nauthorization: bearer test-token\r\n"));
        assert!(request.contains(r#""playlistId":"RDMM""#));
        assert!(request.contains(r#""clientName":"TVHTML5""#));
    }
}
