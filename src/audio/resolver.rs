use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use url::Url;

use super::jsc::{JsChallengeSolver, PreparedPlayer};
use super::{AudioCodec, ResolvedStream, StreamQuality};
use crate::auth::Session;
use crate::model::VideoId;

const YT_ORIGIN: &str = "https://www.youtube.com";
const SAFARI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
const TV_COBALT_UA: &str = "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/Version";
const TV_SAMSUNG_UA: &str = "Mozilla/5.0 (SMART-TV; Linux; Tizen 2.4.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/2.4.0 TV Safari/538.1";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const VISITOR_TTL: Duration = Duration::from_secs(6 * 3600);

// premium itags first: 774 opus ~256k and 141 aac 256k only show up for premium sessions
const PREMIUM_ITAGS: [u32; 4] = [774, 141, 251, 140];
const ANON_ITAGS: [u32; 2] = [251, 140];

/// Shared handle to the active Google OAuth `Session` used for signed-in stream resolution.
/// Updated on the main thread when the account connects or disconnects.
#[derive(Clone, Default)]
pub struct AudioAuth {
    session: Arc<StdMutex<Option<Arc<Session>>>>,
}

impl AudioAuth {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_session(session: Arc<Session>) -> Self {
        Self {
            session: Arc::new(StdMutex::new(Some(session))),
        }
    }

    /// Replaces the stored session and returns `true` when the account changes.
    pub fn sync_session(&self, next: Option<Arc<Session>>) -> bool {
        let mut guard = self.session.lock().expect("audio auth lock poisoned");
        let changed = match (guard.as_ref(), next.as_ref()) {
            (Some(prev), Some(curr)) => !Arc::ptr_eq(prev, curr),
            (None, None) => false,
            _ => true,
        };
        *guard = next;
        changed
    }

    pub fn session(&self) -> Option<Arc<Session>> {
        self.session
            .lock()
            .expect("audio auth lock poisoned")
            .clone()
    }

    pub fn has_session(&self) -> bool {
        self.session
            .lock()
            .expect("audio auth lock poisoned")
            .is_some()
    }
}

struct SignedInClient {
    label: &'static str,
    name: &'static str,
    id: u32,
    version: &'static str,
    user_agent: &'static str,
    extra: fn() -> Value,
}

// TVHTML5 accepts Google OAuth Bearer tokens from the same Desktop OAuth grant used for
// playlists and returns Premium 256 kbps audio (774 Opus / 141 AAC) with an 8-digit *tcl STS.
const SIGNED_IN_CLIENTS: [SignedInClient; 2] = [
    SignedInClient {
        label: "TVHTML5",
        name: "TVHTML5",
        id: 7,
        version: "5.20260707",
        user_agent: TV_COBALT_UA,
        extra: || json!({"userAgent": TV_COBALT_UA}),
    },
    SignedInClient {
        label: "TVHTML5_SAMSUNG",
        name: "TVHTML5",
        id: 7,
        version: "5.20260707",
        user_agent: TV_SAMSUNG_UA,
        extra: || {
            json!({
                "deviceMake": "Samsung",
                "deviceModel": "UKS9800",
                "osName": "Tizen",
                "osVersion": "2.4.0",
                "userAgent": TV_SAMSUNG_UA,
            })
        },
    },
];

struct AnonClient {
    name: &'static str,
    id: u32,
    version: &'static str,
    user_agent: &'static str,
    extra: fn() -> Value,
}

// clients that hand out plain googlevideo urls with no js challenge and no po token.
// android_vr 1.65+ gets cut off after ~1 MB, so it stays pinned to 1.62.
const ANON_CLIENTS: [AnonClient; 3] = [
    AnonClient {
        name: "VISIONOS",
        id: 101,
        version: "0.1",
        user_agent: SAFARI_UA,
        extra: || {
            json!({"deviceMake": "Apple", "deviceModel": "RealityDevice14,1", "osName": "visionOS", "osVersion": "1.3.21O771"})
        },
    },
    AnonClient {
        name: "IOS",
        id: 5,
        version: "20.10.4",
        user_agent: "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
        extra: || {
            json!({"deviceMake": "Apple", "deviceModel": "iPhone16,2", "osName": "iPhone", "osVersion": "18.3.2.22D82"})
        },
    },
    AnonClient {
        name: "ANDROID_VR",
        id: 28,
        version: "1.62.27",
        user_agent: "com.google.android.apps.youtube.vr.oculus/1.62.27 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
        extra: || {
            json!({"deviceMake": "Oculus", "deviceModel": "Quest 3", "androidSdkVersion": 32, "osName": "Android", "osVersion": "12L"})
        },
    },
];

#[derive(Debug, Clone, PartialEq)]
pub struct AudioFormat {
    pub itag: u32,
    pub codec: AudioCodec,
    pub bitrate: u64,
    pub content_length: u64,
    pub duration_ms: u64,
    pub loudness_db: Option<f32>,
    pub url: Option<String>,
    pub signature_cipher: Option<String>,
}

pub struct StreamResolver {
    http: Client,
    auth: AudioAuth,
    jsc: JsChallengeSolver,
    visitor: AsyncMutex<Option<(String, Instant)>>,
}

impl StreamResolver {
    pub fn new(http: Client, auth: AudioAuth, cache_dir: PathBuf) -> Self {
        Self {
            http,
            auth,
            jsc: JsChallengeSolver::new(cache_dir),
            visitor: AsyncMutex::new(None),
        }
    }

    pub async fn warm_up(&self) {
        if !self.auth.has_session() {
            return;
        }
        if let Err(err) = self.jsc.prepare_player(&self.http).await {
            eprintln!("yt-rust: preparing YouTube player script failed: {err}");
        }
    }

    pub async fn resolve(&self, video_id: &VideoId) -> Result<ResolvedStream, String> {
        if let Some(session) = self.auth.session() {
            match self.resolve_signed_in(&session, video_id).await {
                Ok(stream) => return Ok(stream),
                Err(err) => eprintln!("yt-rust: signed-in stream for {} failed, using anonymous: {err}", video_id.0),
            }
        }
        self.resolve_anonymous(video_id).await
    }

    async fn resolve_signed_in(
        &self,
        session: &Session,
        video_id: &VideoId,
    ) -> Result<ResolvedStream, String> {
        let mut token = session
            .access_token()
            .await
            .map_err(|e| format!("OAuth access token: {e}"))?;
        let player = self.jsc.prepare_player(&self.http).await?;

        let mut last_err = String::from("no signed-in client succeeded");
        for client in &SIGNED_IN_CLIENTS {
            match self
                .try_signed_in_client(client, session, &mut token, &player, video_id)
                .await
            {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    eprintln!("yt-rust: {} signed-in client for {}: {err}", client.label, video_id.0);
                    last_err = err;
                }
            }
        }
        Err(last_err)
    }

    async fn try_signed_in_client(
        &self,
        client: &SignedInClient,
        session: &Session,
        token: &mut crate::auth::AccessToken,
        player: &PreparedPlayer,
        video_id: &VideoId,
    ) -> Result<ResolvedStream, String> {
        let mut ctx = (client.extra)();
        ctx["clientName"] = json!(client.name);
        ctx["clientVersion"] = json!(client.version);
        ctx["hl"] = json!("en");
        ctx["gl"] = json!("US");
        let body = json!({
            "videoId": video_id.0,
            "contentCheckOk": true,
            "racyCheckOk": true,
            "context": { "client": ctx },
            "playbackContext": { "contentPlaybackContext": { "signatureTimestamp": player.sts } },
        });

        let mut resp = self.send_signed_in_player(client, token.as_str(), &body).await?;
        if resp.status() == StatusCode::UNAUTHORIZED {
            *token = session
                .refresh_after_unauthorized(token)
                .await
                .map_err(|e| format!("OAuth refresh after 401: {e}"))?;
            resp = self.send_signed_in_player(client, token.as_str(), &body).await?;
        }
        if !resp.status().is_success() {
            return Err(format!("{} player HTTP {}", client.label, resp.status()));
        }

        let payload: Value = resp
            .json()
            .await
            .map_err(|e| format!("{} player body: {e}", client.label))?;
        let formats = parse_player_response(&payload)?;
        let format = pick_format(&formats, &PREMIUM_ITAGS)
            .ok_or_else(|| format!("no audio format in {} response", client.label))?;

        let (base, sp, s) = match (&format.url, &format.signature_cipher) {
            (Some(url), _) => (url.clone(), None, None),
            (None, Some(cipher)) => {
                let (url, sp, s) = parse_signature_cipher(cipher)?;
                (url, Some(sp), Some(s))
            }
            (None, None) => return Err("format has neither url nor signatureCipher".to_owned()),
        };
        let n = n_param(&base);
        let solved = self.jsc.solve(player, n, s).await?;
        let url = apply_challenges(&base, sp.as_deref(), solved.sig.as_deref(), solved.n.as_deref())?;

        self.probe(&url, client.user_agent, format.content_length).await?;
        Ok(to_resolved(format, url, client.user_agent, true))
    }

    async fn send_signed_in_player(
        &self,
        client: &SignedInClient,
        access_token: &str,
        body: &Value,
    ) -> Result<reqwest::Response, String> {
        self.http
            .post(format!("{YT_ORIGIN}/youtubei/v1/player?prettyPrint=false"))
            .timeout(REQUEST_TIMEOUT)
            .header("User-Agent", client.user_agent)
            .header("Origin", YT_ORIGIN)
            .header("X-Origin", YT_ORIGIN)
            .header("X-YouTube-Client-Name", client.id.to_string())
            .header("X-YouTube-Client-Version", client.version)
            .header("Authorization", format!("Bearer {access_token}"))
            .json(body)
            .send()
            .await
            .map_err(|e| format!("{} player request: {e}", client.label))
    }

    // anonymous requests without a visitor id get "confirm you're not a bot" on some videos
    async fn visitor_data(&self) -> Option<String> {
        let mut cached = self.visitor.lock().await;
        if let Some((id, at)) = cached.as_ref() {
            if at.elapsed() < VISITOR_TTL {
                return Some(id.clone());
            }
        }
        let body = self
            .http
            .get("https://www.youtube.com/sw.js_data")
            .timeout(REQUEST_TIMEOUT)
            .header("User-Agent", SAFARI_UA)
            .send()
            .await
            .ok()?
            .text()
            .await
            .ok()?;
        let id = parse_visitor_data(&body)?;
        *cached = Some((id.clone(), Instant::now()));
        Some(id)
    }

    async fn resolve_anonymous(&self, video_id: &VideoId) -> Result<ResolvedStream, String> {
        let visitor = self.visitor_data().await;
        let mut last_reason = String::from("YouTube returned no playable audio");
        for client in &ANON_CLIENTS {
            match self.try_anon_client(client, video_id, visitor.as_deref()).await {
                Ok(stream) => return Ok(stream),
                Err(reason) => {
                    eprintln!("yt-rust: {} client for {}: {reason}", client.name, video_id.0);
                    last_reason = reason;
                }
            }
        }
        Err(last_reason)
    }

    async fn try_anon_client(
        &self,
        client: &AnonClient,
        video_id: &VideoId,
        visitor: Option<&str>,
    ) -> Result<ResolvedStream, String> {
        let mut ctx = (client.extra)();
        ctx["clientName"] = json!(client.name);
        ctx["clientVersion"] = json!(client.version);
        ctx["hl"] = json!("en");
        ctx["gl"] = json!("US");
        if let Some(v) = visitor {
            ctx["visitorData"] = json!(v);
        }
        let body = json!({
            "videoId": video_id.0,
            "contentCheckOk": true,
            "racyCheckOk": true,
            "context": {"client": ctx},
        });
        let mut req = self
            .http
            .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
            .timeout(REQUEST_TIMEOUT)
            .header("User-Agent", client.user_agent)
            .header("X-YouTube-Client-Name", client.id.to_string())
            .header("X-YouTube-Client-Version", client.version);
        if let Some(v) = visitor {
            req = req.header("X-Goog-Visitor-Id", v);
        }
        let resp: Value = req
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("player request: {e}"))?
            .json()
            .await
            .map_err(|e| format!("player body: {e}"))?;

        let formats = parse_player_response(&resp)?;
        let direct: Vec<AudioFormat> = formats.into_iter().filter(|f| f.url.is_some()).collect();
        let format = pick_format(&direct, &ANON_ITAGS).ok_or("no direct audio url")?;
        let url = format.url.clone().expect("filtered to direct urls");
        self.probe(&url, client.user_agent, format.content_length).await?;
        Ok(to_resolved(format, url, client.user_agent, false))
    }

    // googlevideo serves the first ~1 MB to clients it later rejects, so check a range mid-file
    async fn probe(&self, url: &str, user_agent: &str, content_length: u64) -> Result<(), String> {
        let start = content_length / 2;
        let resp = self
            .http
            .get(url)
            .timeout(REQUEST_TIMEOUT)
            .header("User-Agent", user_agent)
            .header("Range", format!("bytes={start}-{}", start + 1))
            .send()
            .await
            .map_err(|e| format!("probe request: {e}"))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("googlevideo rejected mid-file range with HTTP {}", resp.status()))
        }
    }
}

fn to_resolved(format: &AudioFormat, url: String, user_agent: &str, signed_in: bool) -> ResolvedStream {
    let bitrate_kbps = match format.itag {
        774 | 141 => 256,
        _ => ((format.bitrate + 500) / 1000) as u32,
    };
    ResolvedStream {
        url,
        content_length: format.content_length,
        duration_ms: format.duration_ms,
        loudness_db: format.loudness_db,
        quality: StreamQuality {
            codec: format.codec,
            itag: format.itag,
            bitrate_kbps,
            is_premium: signed_in && matches!(format.itag, 774 | 141),
        },
        user_agent: user_agent.to_owned(),
    }
}

/// `sw.js_data` is `)]}'` followed by a json array; the visitor id sits at [0][2][0][0][13]
pub fn parse_visitor_data(body: &str) -> Option<String> {
    let json: Value = serde_json::from_str(&body[body.find('[')?..]).ok()?;
    json[0][2][0][0][13]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn parse_player_response(resp: &Value) -> Result<Vec<AudioFormat>, String> {
    let status = resp["playabilityStatus"]["status"].as_str().unwrap_or("UNKNOWN");
    if status != "OK" {
        let reason = resp["playabilityStatus"]["reason"]
            .as_str()
            .unwrap_or("no reason given");
        return Err(format!("{status}: {reason}"));
    }
    let fallback_loudness = resp["playerConfig"]["audioConfig"]["loudnessDb"]
        .as_f64()
        .map(|v| v as f32);
    let adaptive = resp["streamingData"]["adaptiveFormats"]
        .as_array()
        .ok_or("response has no adaptiveFormats")?;
    let formats = adaptive
        .iter()
        .filter_map(|f| {
            let mime = f["mimeType"].as_str()?;
            let codec = if mime.starts_with("audio/webm") && mime.contains("opus") {
                AudioCodec::Opus
            } else if mime.starts_with("audio/mp4") && mime.contains("mp4a") {
                AudioCodec::Aac
            } else {
                return None;
            };
            Some(AudioFormat {
                itag: f["itag"].as_u64()? as u32,
                codec,
                bitrate: f["averageBitrate"].as_u64().or(f["bitrate"].as_u64()).unwrap_or(0),
                content_length: f["contentLength"].as_str()?.parse().ok()?,
                duration_ms: f["approxDurationMs"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
                loudness_db: f["loudnessDb"].as_f64().map(|v| v as f32).or(fallback_loudness),
                url: f["url"].as_str().map(str::to_owned),
                signature_cipher: f["signatureCipher"].as_str().map(str::to_owned),
            })
        })
        .collect();
    Ok(formats)
}

pub fn pick_format<'a>(formats: &'a [AudioFormat], priority: &[u32]) -> Option<&'a AudioFormat> {
    priority
        .iter()
        .find_map(|itag| formats.iter().find(|f| f.itag == *itag && f.content_length > 0))
}

/// returns (url, signature param name, scrambled signature)
pub fn parse_signature_cipher(cipher: &str) -> Result<(String, String, String), String> {
    let mut url = None;
    let mut sp = None;
    let mut s = None;
    for (k, v) in url::form_urlencoded::parse(cipher.as_bytes()) {
        match k.as_ref() {
            "url" => url = Some(v.into_owned()),
            "sp" => sp = Some(v.into_owned()),
            "s" => s = Some(v.into_owned()),
            _ => {}
        }
    }
    Ok((
        url.ok_or("signatureCipher missing url")?,
        sp.unwrap_or_else(|| "signature".to_owned()),
        s.ok_or("signatureCipher missing s")?,
    ))
}

fn n_param(url: &str) -> Option<String> {
    Url::parse(url)
        .ok()?
        .query_pairs()
        .find(|(k, _)| k == "n")
        .map(|(_, v)| v.into_owned())
}

pub fn apply_challenges(base: &str, sp: Option<&str>, sig: Option<&str>, n: Option<&str>) -> Result<String, String> {
    let mut url = Url::parse(base).map_err(|e| format!("bad stream url: {e}"))?;
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut q = url.query_pairs_mut();
        q.clear();
        for (k, v) in &pairs {
            if k == "n" {
                q.append_pair(k, n.unwrap_or(v));
            } else {
                q.append_pair(k, v);
            }
        }
        if let (Some(sp), Some(sig)) = (sp, sig) {
            q.append_pair(sp, sig);
        }
    }
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(itag: u32, url: bool) -> Value {
        let mime = if matches!(itag, 140 | 141) {
            "audio/mp4; codecs=\"mp4a.40.2\""
        } else {
            "audio/webm; codecs=\"opus\""
        };
        let mut f = json!({"itag": itag, "mimeType": mime, "bitrate": 160000, "averageBitrate": 135000, "contentLength": "3433755", "approxDurationMs": "213061"});
        if url {
            f["url"] = json!(format!("https://rr1.googlevideo.com/videoplayback?itag={itag}&n=abc"));
        } else {
            f["signatureCipher"] = json!("s=SCRAMBLED%3D%3D&sp=sig&url=https%3A%2F%2Frr1.googlevideo.com%2Fvideoplayback%3Fitag%3D774%26n%3Dxyz");
        }
        f
    }

    #[test]
    fn parses_audio_formats_and_prefers_premium_itags() {
        let resp = json!({
            "playabilityStatus": {"status": "OK"},
            "playerConfig": {"audioConfig": {"loudnessDb": 1.5}},
            "streamingData": {"adaptiveFormats": [
                fmt(140, true), fmt(251, true), fmt(774, false),
                {"itag": 137, "mimeType": "video/mp4; codecs=\"avc1\"", "contentLength": "9"},
            ]},
        });
        let formats = parse_player_response(&resp).unwrap();
        assert_eq!(formats.len(), 3);
        assert_eq!(formats[0].loudness_db, Some(1.5));
        assert_eq!(pick_format(&formats, &PREMIUM_ITAGS).unwrap().itag, 774);
        assert_eq!(pick_format(&formats, &ANON_ITAGS).unwrap().itag, 251);

        let premium = to_resolved(pick_format(&formats, &PREMIUM_ITAGS).unwrap(), String::new(), "", true);
        assert_eq!(premium.quality.display_label(), "Opus · 256 kbps · Premium");
        let anon = to_resolved(pick_format(&formats, &ANON_ITAGS).unwrap(), String::new(), "", false);
        assert_eq!(anon.quality.display_label(), "Opus · 135 kbps");
        assert_eq!(anon.duration_ms, 213_061);
    }

    #[test]
    fn extracts_visitor_id_from_service_worker_data() {
        let body = r#")]}'
[[null,null,[[[1,2,3,4,5,6,7,8,9,10,11,12,13,"CgtWaXNpdG9y"]]]]]"#;
        assert_eq!(parse_visitor_data(body).as_deref(), Some("CgtWaXNpdG9y"));
        assert_eq!(parse_visitor_data(")]}'\n[]"), None);
    }

    #[test]
    fn unplayable_response_reports_reason() {
        let resp = json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm your age"}});
        assert_eq!(
            parse_player_response(&resp).unwrap_err(),
            "LOGIN_REQUIRED: Sign in to confirm your age"
        );
    }

    #[test]
    fn deciphers_signature_and_n_into_stream_url() {
        let resp = json!({"playabilityStatus": {"status": "OK"}, "streamingData": {"adaptiveFormats": [fmt(774, false)]}});
        let formats = parse_player_response(&resp).unwrap();
        let (base, sp, s) = parse_signature_cipher(formats[0].signature_cipher.as_deref().unwrap()).unwrap();
        assert_eq!(s, "SCRAMBLED==");
        assert_eq!(sp, "sig");
        assert_eq!(n_param(&base).as_deref(), Some("xyz"));

        let url = apply_challenges(&base, Some(&sp), Some("SOLVED/="), Some("fast")).unwrap();
        let parsed = Url::parse(&url).unwrap();
        let q: Vec<(String, String)> = parsed.query_pairs().map(|(k, v)| (k.into(), v.into())).collect();
        assert_eq!(
            q,
            vec![
                ("itag".into(), "774".into()),
                ("n".into(), "fast".into()),
                ("sig".into(), "SOLVED/=".into()),
            ]
        );
    }

    #[test]
    fn audio_auth_sync_reports_account_changes_including_disconnect() {
        use crate::auth::{MemoryCredentialStore, OAuthClientConfig};

        let auth = AudioAuth::new();
        assert!(!auth.has_session());
        assert!(!auth.sync_session(None));

        let s1 = Arc::new(Session::with_store(
            OAuthClientConfig::new("client-1"),
            Arc::new(MemoryCredentialStore::new()),
        ));
        assert!(auth.sync_session(Some(Arc::clone(&s1))));
        assert!(auth.has_session());
        assert!(!auth.sync_session(Some(Arc::clone(&s1))));

        let s2 = Arc::new(Session::with_store(
            OAuthClientConfig::new("client-2"),
            Arc::new(MemoryCredentialStore::new()),
        ));
        assert!(auth.sync_session(Some(s2)));
        assert!(auth.sync_session(None));
        assert!(!auth.sync_session(None));
        assert!(!auth.has_session());
    }

    // hits youtube; run with `cargo test -- --ignored live_` on a networked machine
    #[test]
    #[ignore]
    fn live_anonymous_resolution_returns_probed_audio() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let resolver = StreamResolver::new(
            Client::new(),
            AudioAuth::new(),
            std::env::temp_dir().join("yt-rust-ejs-test"),
        );
        let stream = rt
            .block_on(resolver.resolve(&VideoId("dQw4w9WgXcQ".into())))
            .unwrap();
        assert!(stream.content_length > 1_000_000);
        assert!(matches!(stream.quality.itag, 251 | 140));
        // bot-checked without a visitor id; the selftest plays this one
        let stream = rt
            .block_on(resolver.resolve(&VideoId("M7lc1UVf-VE".into())))
            .unwrap();
        assert!(stream.content_length > 0);
    }
}
