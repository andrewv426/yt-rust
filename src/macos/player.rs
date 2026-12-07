use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSApplicationDidHideNotification,
    NSApplicationDidUnhideNotification, NSAutoresizingMaskOptions, NSColor, NSRectFill,
    NSResponder, NSView, NSWindow, NSWindowDidDeminiaturizeNotification,
    NSWindowDidMiniaturizeNotification, NSWindowWillCloseNotification,
    NSWindowWillMiniaturizeNotification,
};
use objc2_foundation::{
    NSBundle, NSError, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize, NSString,
    NSURL, ns_string,
};
use objc2_web_kit::{
    WKAudiovisualMediaTypes, WKNavigation, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKScriptMessage, WKScriptMessageHandler, WKUIDelegate,
    WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWindowFeatures,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::model::VideoId;

/// Official YouTube Embedded Player minimum viewport width (points / CSS pixels).
pub const OFFICIAL_MIN_EMBED_WIDTH: f64 = 200.0;
/// Official YouTube Embedded Player minimum viewport height (points / CSS pixels).
pub const OFFICIAL_MIN_EMBED_HEIGHT: f64 = 200.0;
/// Recommended minimum width in the 3-column layout so a 16:9 embed stays >= 200x200.
pub const RECOMMENDED_MIN_EMBED_WIDTH: f64 = 360.0;
/// Recommended minimum height at 360 pt width (16:9).
pub const RECOMMENDED_MIN_EMBED_HEIGHT: f64 = 202.0;

const SCRIPT_MESSAGE_HANDLER_NAME: &str = "ytRustPlayer";
const FALLBACK_UNBUNDLED_ID: &str = "local.yt-rust.unbundled";
const BUNDLED_PLAYER_HTML_FALLBACK: &str = include_str!("../../resources/player.html");
const CRASH_LOOP_WINDOW: Duration = Duration::from_secs(5);
const MAX_RECOVERY_ATTEMPTS_IN_WINDOW: u32 = 3;

/// Monotonic load generation assigned by the core reducer to tag player loads and reject stale callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct PlayerGeneration(pub u64);

/// Typed commands accepted by the macOS player component.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerCommand {
    /// Load or cue a video for `generation`. Lazily creates the `WKWebView` on first call.
    Load {
        generation: PlayerGeneration,
        video_id: VideoId,
        start_seconds: f64,
        autoplay: bool,
    },
    /// Start or resume playback for `generation`.
    Play { generation: PlayerGeneration },
    /// Pause playback for `generation`.
    Pause { generation: PlayerGeneration },
    /// Seek within `generation` to `seconds`.
    Seek {
        generation: PlayerGeneration,
        seconds: f64,
    },
    /// Set volume in normalized `[0.0, 1.0]`. Persists across loads and WebKit restarts.
    SetVolume { volume: f64 },
    /// Stop playback and clear the active video for `generation`.
    Stop { generation: PlayerGeneration },
}

/// Transport state observed from the YouTube IFrame Player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ObservedPlaybackState {
    Unstarted,
    Cued,
    Buffering,
    Playing,
    Paused,
    Ended,
}

/// Observed playback time and duration reported by the embed.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlaybackProgress {
    pub current_time_secs: f64,
    pub duration_secs: f64,
}

/// Reason playback was paused automatically due to host visibility rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VisibilityPauseReason {
    ViewHidden,
    DetachedFromWindow,
    WindowMiniaturized,
    WindowClosed,
    AppHidden,
    HostVisibilityFalse,
    ViewportTooSmall,
}

/// Lifecycle state of the underlying `WKWebView` and `YT.Player`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleState {
    Uninitialized,
    Initializing,
    Ready,
    Recovering,
    Failed,
}

/// Typed player errors mapped from YouTube embed codes, WebKit navigation, or identity checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerError {
    /// Video owner disallows embedded playback (YT error 101 / 150).
    EmbedNotAllowed { code: i32 },
    /// Video removed, private, or not found (YT error 100).
    VideoUnavailable { code: i32 },
    /// Invalid video ID or parameter (YT error 2).
    InvalidVideo { code: i32 },
    /// HTML5 player playback failure (YT error 5).
    PlaybackFailure { code: i32 },
    /// Invalid client identity / HTTP Referer (YT error 153 or invalid bundle ID).
    ClientIdentityError { detail: String },
    /// Failed to load the YouTube IFrame API or local player page.
    ApiLoadFailed { detail: String },
    /// WebKit content process terminated repeatedly and could not auto-recover.
    WebContentTerminated,
    /// Other YouTube or bridge error.
    Other { code: Option<i32>, detail: String },
}

impl PlayerError {
    /// Returns true when the error represents a recording that cannot play in an embed.
    pub fn is_embed_blocked(&self) -> bool {
        matches!(
            self,
            Self::EmbedNotAllowed { .. }
                | Self::VideoUnavailable { .. }
                | Self::PlaybackFailure { .. }
        )
    }

    /// Map an official YouTube IFrame Player `onError` code into `PlayerError`.
    pub fn from_youtube_error_code(code: i32, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        match code {
            2 => Self::InvalidVideo { code },
            5 => Self::PlaybackFailure { code },
            100 => Self::VideoUnavailable { code },
            101 | 150 => Self::EmbedNotAllowed { code },
            153 => Self::ClientIdentityError {
                detail: if detail.is_empty() {
                    "YouTube rejected embed client identity (error 153)".to_string()
                } else {
                    detail
                },
            },
            other => Self::Other {
                code: Some(other),
                detail,
            },
        }
    }
}

/// Ordered, typed events emitted by the player component to the application layer.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    /// Lazy initialization created the `WKWebView`.
    WebViewCreated,
    /// `YT.Player` signaled `onReady`.
    Ready,
    /// Observed embed state changed for the active generation and video.
    StateChanged {
        generation: PlayerGeneration,
        video_id: VideoId,
        state: ObservedPlaybackState,
        current_time_secs: f64,
        duration_secs: f64,
        volume: Option<f64>,
        muted: Option<bool>,
    },
    /// Observed playback progress update (emitted only while playing or after seek).
    Progress {
        generation: PlayerGeneration,
        video_id: VideoId,
        progress: PlaybackProgress,
    },
    /// Video reached natural end (`Ended` is emitted at most once per `PlayerGeneration`).
    Ended {
        generation: PlayerGeneration,
        video_id: VideoId,
    },
    /// An embed, API load, or fatal WebKit error occurred.
    Error {
        generation: Option<PlayerGeneration>,
        video_id: Option<VideoId>,
        error: PlayerError,
    },
    /// Playback was paused automatically to uphold the host visibility invariant.
    PausedForVisibility {
        generation: PlayerGeneration,
        video_id: VideoId,
        reason: VisibilityPauseReason,
    },
    /// WebKit content process crashed or was killed; recovery has started.
    WebContentProcessTerminated {
        generation: Option<PlayerGeneration>,
        video_id: Option<VideoId>,
        last_position_secs: f64,
    },
    /// Fresh `WKWebView` initialized after termination and cued the entry for manual resume.
    Recovered {
        generation: Option<PlayerGeneration>,
        video_id: Option<VideoId>,
        cued_at_secs: f64,
    },
    /// Embed attempted to navigate away from the trusted origin or open a new window.
    ExternalNavigationBlocked { url: String },
}

/// Source of the bundle identifier used to derive the embed's HTTPS identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentitySource {
    MainBundle,
    ExplicitOverride,
    UnbundledFallback,
}

/// Verified HTTPS embed origin derived from the installed macOS bundle ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedIdentity {
    pub bundle_id: String,
    pub host: String,
    pub origin: String,
    pub base_url: String,
    pub source: IdentitySource,
}

impl EmbedIdentity {
    /// Validate a bundle identifier and derive `https://<bundle_id>/` as the embed base URL.
    pub fn from_bundle_id(bundle_id: &str, source: IdentitySource) -> Result<Self, PlayerError> {
        let trimmed = bundle_id.trim();
        if trimmed.is_empty() {
            return Err(PlayerError::ClientIdentityError {
                detail: "Bundle identifier cannot be empty".to_string(),
            });
        }
        let host = trimmed.to_ascii_lowercase();
        if !is_valid_bundle_host(&host) {
            return Err(PlayerError::ClientIdentityError {
                detail: format!("Invalid bundle identifier for HTTPS origin: {trimmed}"),
            });
        }
        let origin = format!("https://{host}");
        let base_url = format!("{origin}/");
        let parsed = Url::parse(&base_url).map_err(|err| PlayerError::ClientIdentityError {
            detail: format!("Failed to construct HTTPS base URL from bundle ID '{trimmed}': {err}"),
        })?;
        if parsed.scheme() != "https" || parsed.host_str() != Some(host.as_str()) {
            return Err(PlayerError::ClientIdentityError {
                detail: format!("Derived URL host mismatch for bundle ID '{trimmed}'"),
            });
        }
        Ok(Self {
            bundle_id: trimmed.to_string(),
            host,
            origin,
            base_url,
            source,
        })
    }

    /// Derive identity from `NSBundle.mainBundle.bundleIdentifier`, falling back only when unbundled.
    pub fn resolve_main_bundle(override_bundle_id: Option<&str>) -> Result<Self, PlayerError> {
        if let Some(explicit) = override_bundle_id {
            return Self::from_bundle_id(explicit, IdentitySource::ExplicitOverride);
        }
        let bundle_id = NSBundle::mainBundle()
            .bundleIdentifier()
            .map(|id| id.to_string())
            .filter(|id| !id.trim().is_empty());
        match bundle_id {
            Some(id) => Self::from_bundle_id(&id, IdentitySource::MainBundle),
            None => Self::from_bundle_id(FALLBACK_UNBUNDLED_ID, IdentitySource::UnbundledFallback),
        }
    }
}

fn is_valid_bundle_host(host: &str) -> bool {
    if host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Configuration for `WebKitPlayer`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerConfig {
    /// Optional explicit bundle identifier; when `None`, reads `NSBundle.mainBundle.bundleIdentifier`.
    pub bundle_id_override: Option<String>,
    /// Initial normalized volume in `[0.0, 1.0]`.
    pub initial_volume: f64,
    /// Enables Web Inspector (`WKWebView.inspectable`) when `true`.
    pub inspectable: bool,
}

impl Default for PlayerConfig {
    fn default() -> Self {
        Self {
            bundle_id_override: None,
            initial_volume: 1.0,
            inspectable: cfg!(debug_assertions),
        }
    }
}

/// Read-only snapshot of `PlayerCore` state for diagnostics and tests.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSnapshot {
    pub lifecycle: LifecycleState,
    pub active_generation: Option<PlayerGeneration>,
    pub active_video_id: Option<VideoId>,
    pub observed_state: ObservedPlaybackState,
    pub current_time_secs: f64,
    pub duration_secs: f64,
    pub volume: f64,
    pub muted: bool,
    pub host_visible: bool,
    pub ended_emitted: bool,
    pub web_view_created: bool,
}

/// Compute a centered 16:9 rect inside `(bounds_width, bounds_height)` for black letterboxing.
pub fn letterbox_16_9_rect(bounds_width: f64, bounds_height: f64) -> (f64, f64, f64, f64) {
    if !bounds_width.is_finite()
        || !bounds_height.is_finite()
        || bounds_width <= 0.0
        || bounds_height <= 0.0
    {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let target_aspect = 16.0 / 9.0;
    let container_aspect = bounds_width / bounds_height;
    let (w, h) = if container_aspect > target_aspect {
        let h = bounds_height;
        let w = (h * target_aspect).min(bounds_width);
        (w, h)
    } else {
        let w = bounds_width;
        let h = (w / target_aspect).min(bounds_height);
        (w, h)
    };
    let x = ((bounds_width - w) * 0.5).max(0.0);
    let y = ((bounds_height - h) * 0.5).max(0.0);
    (x, y, w, h)
}

/// Returns `true` when `(width, height)` satisfies YouTube's official 200x200 minimum embed size.
pub fn meets_official_embed_minimum(width: f64, height: f64) -> bool {
    width.is_finite()
        && height.is_finite()
        && width >= OFFICIAL_MIN_EMBED_WIDTH
        && height >= OFFICIAL_MIN_EMBED_HEIGHT
}

/// Verify that a `WKScriptMessage` originated from the trusted main-frame HTTPS origin with our token.
pub fn verify_bridge_source(
    is_main_frame: bool,
    origin_protocol: &str,
    origin_host: &str,
    origin_port: isize,
    frame_request_url: Option<&str>,
    expected_host: &str,
    message_token: &str,
    expected_token: &str,
) -> bool {
    if !is_main_frame || expected_token.is_empty() || message_token != expected_token {
        return false;
    }
    if !origin_protocol.eq_ignore_ascii_case("https")
        || !origin_host.eq_ignore_ascii_case(expected_host)
    {
        return false;
    }
    if origin_port != 0 && origin_port != 443 {
        return false;
    }
    match frame_request_url.and_then(|u| Url::parse(u).ok()) {
        Some(url) => {
            url.scheme().eq_ignore_ascii_case("https")
                && url
                    .host_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case(expected_host))
        }
        None => false,
    }
}

/// Navigation decision for `WKNavigationDelegate` and `WKUIDelegate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationDecision {
    Allow,
    Cancel,
    CancelExternal(String),
}

/// Decide whether a `WKNavigationAction` should be allowed in the embed `WKWebView`.
pub fn decide_navigation_policy(
    target_has_frame: bool,
    target_is_main_frame: bool,
    url_str: Option<&str>,
    expected_host: &str,
) -> NavigationDecision {
    let Some(raw) = url_str.map(str::trim).filter(|s| !s.is_empty()) else {
        return NavigationDecision::Cancel;
    };

    if !target_has_frame {
        return if raw.starts_with("https://") || raw.starts_with("http://") {
            NavigationDecision::CancelExternal(raw.to_string())
        } else {
            NavigationDecision::Cancel
        };
    }

    if raw.eq_ignore_ascii_case("about:blank") || raw.eq_ignore_ascii_case("about:srcdoc") {
        return if target_is_main_frame && raw.eq_ignore_ascii_case("about:srcdoc") {
            NavigationDecision::Cancel
        } else {
            NavigationDecision::Allow
        };
    }

    let Ok(parsed) = Url::parse(raw) else {
        return NavigationDecision::Cancel;
    };

    if target_is_main_frame {
        if parsed.scheme().eq_ignore_ascii_case("https")
            && parsed
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case(expected_host))
        {
            return NavigationDecision::Allow;
        }
        return if parsed.scheme().eq_ignore_ascii_case("https")
            || parsed.scheme().eq_ignore_ascii_case("http")
        {
            NavigationDecision::CancelExternal(raw.to_string())
        } else {
            NavigationDecision::Cancel
        };
    }

    // Subframes (YouTube embed iframe and internal resources): allow HTTPS/blob/data only.
    match parsed.scheme().to_ascii_lowercase().as_str() {
        "https" | "data" | "blob" => NavigationDecision::Allow,
        _ => NavigationDecision::Cancel,
    }
}

/// Commands serialized to JSON and sent to `window.__ytRustPlayer.dispatch(...)`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum JsCommand {
    #[serde(rename_all = "camelCase")]
    Load {
        generation: u64,
        video_id: String,
        start_seconds: f64,
        autoplay: bool,
    },
    Play {
        generation: u64,
    },
    Pause {
        generation: u64,
    },
    Seek {
        generation: u64,
        seconds: f64,
    },
    SetVolume {
        volume: f64,
    },
    Stop {
        generation: u64,
    },
    RetryApi,
}

/// Commands queued from `PlayerCore` to `WebKitPlayer`'s runtime layer.
#[derive(Debug, Clone, PartialEq)]
enum RuntimeAction {
    EnsureWebView,
    RecreateWebView,
    EvalJs(JsCommand),
    PauseNativeMedia,
}

/// Raw JSON envelope sent from `resources/player.html` over `WKScriptMessageHandler`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawBridgeEnvelope {
    #[serde(default)]
    pub token: String,
    pub seq: u64,
    #[serde(flatten)]
    pub kind: RawBridgeMessage,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum RawBridgeMessage {
    BridgeReady,
    PlayerReady,
    #[serde(rename_all = "camelCase")]
    StateChange {
        generation: u64,
        video_id: String,
        state: i32,
        #[serde(default)]
        current_time: f64,
        #[serde(default)]
        duration: f64,
        #[serde(default)]
        volume: Option<f64>,
        #[serde(default)]
        muted: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    Progress {
        generation: u64,
        video_id: String,
        current_time: f64,
        #[serde(default)]
        duration: f64,
        #[serde(default)]
        volume: Option<f64>,
        #[serde(default)]
        muted: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    Error {
        generation: Option<u64>,
        video_id: Option<String>,
        #[serde(default)]
        code: i32,
        #[serde(default)]
        detail: String,
    },
    #[serde(rename_all = "camelCase")]
    ApiError {
        generation: Option<u64>,
        video_id: Option<String>,
        #[serde(default)]
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
struct PendingLoad {
    generation: PlayerGeneration,
    video_id: VideoId,
    start_seconds: f64,
    autoplay: bool,
}

/// Pure-Rust state machine governing generations, ordering, visibility, errors, and recovery.
#[derive(Debug)]
struct PlayerCore {
    lifecycle: LifecycleState,
    web_view_created: bool,
    active_generation: Option<PlayerGeneration>,
    active_video_id: Option<VideoId>,
    observed_state: ObservedPlaybackState,
    current_time_secs: f64,
    duration_secs: f64,
    volume: f64,
    muted: bool,
    host_visible: bool,
    desired_playing: bool,
    ended_emitted: bool,
    pending_load: Option<PendingLoad>,
    pending_volume_sync: bool,
    pending_recovery: Option<(Option<PlayerGeneration>, Option<VideoId>, f64)>,
    api_load_failed: bool,
    last_bridge_seq: u64,
    recent_terminations: VecDeque<Instant>,
}

impl PlayerCore {
    fn new(initial_volume: f64) -> Self {
        Self {
            lifecycle: LifecycleState::Uninitialized,
            web_view_created: false,
            active_generation: None,
            active_video_id: None,
            observed_state: ObservedPlaybackState::Unstarted,
            current_time_secs: 0.0,
            duration_secs: 0.0,
            volume: sanitize_unit(initial_volume, 1.0),
            muted: false,
            host_visible: true,
            desired_playing: false,
            ended_emitted: false,
            pending_load: None,
            pending_volume_sync: false,
            pending_recovery: None,
            api_load_failed: false,
            last_bridge_seq: 0,
            recent_terminations: VecDeque::new(),
        }
    }

    fn snapshot(&self) -> PlayerSnapshot {
        PlayerSnapshot {
            lifecycle: self.lifecycle,
            active_generation: self.active_generation,
            active_video_id: self.active_video_id.clone(),
            observed_state: self.observed_state,
            current_time_secs: self.current_time_secs,
            duration_secs: self.duration_secs,
            volume: self.volume,
            muted: self.muted,
            host_visible: self.host_visible,
            ended_emitted: self.ended_emitted,
            web_view_created: self.web_view_created,
        }
    }

    fn is_active(&self, generation: PlayerGeneration, video_id: Option<&str>) -> bool {
        if self.active_generation != Some(generation) {
            return false;
        }
        match (self.active_video_id.as_ref(), video_id) {
            (Some(active), Some(incoming)) => active.0 == incoming,
            (Some(_), None) => true,
            _ => false,
        }
    }

    fn mark_web_view_created(&mut self) -> Vec<PlayerEvent> {
        self.web_view_created = true;
        self.last_bridge_seq = 0;
        if self.lifecycle == LifecycleState::Uninitialized || self.lifecycle == LifecycleState::Failed
        {
            self.lifecycle = LifecycleState::Initializing;
        }
        vec![PlayerEvent::WebViewCreated]
    }

    fn accept_command(&mut self, command: PlayerCommand) -> (Vec<PlayerEvent>, Vec<RuntimeAction>) {
        let mut events = Vec::new();
        let mut actions = Vec::new();

        match command {
            PlayerCommand::Load {
                generation,
                video_id,
                start_seconds,
                autoplay,
            } => {
                if video_id.0.trim().is_empty() {
                    events.push(PlayerEvent::Error {
                        generation: Some(generation),
                        video_id: Some(video_id),
                        error: PlayerError::InvalidVideo { code: 2 },
                    });
                    return (events, actions);
                }

                // Reject commands from superseded generations.
                if let Some(current) = self.active_generation
                    && generation < current
                {
                    return (events, actions);
                }

                let start_seconds = sanitize_non_neg(start_seconds);
                let effective_autoplay = autoplay && self.host_visible;

                self.active_generation = Some(generation);
                self.active_video_id = Some(video_id.clone());
                self.observed_state = if effective_autoplay {
                    ObservedPlaybackState::Unstarted
                } else {
                    ObservedPlaybackState::Cued
                };
                self.current_time_secs = start_seconds;
                self.duration_secs = 0.0;
                self.ended_emitted = false;
                self.desired_playing = effective_autoplay;
                self.pending_recovery = None;

                if autoplay && !self.host_visible {
                    events.push(PlayerEvent::PausedForVisibility {
                        generation,
                        video_id: video_id.clone(),
                        reason: VisibilityPauseReason::HostVisibilityFalse,
                    });
                }

                match self.lifecycle {
                    LifecycleState::Uninitialized => {
                        self.pending_load = Some(PendingLoad {
                            generation,
                            video_id,
                            start_seconds,
                            autoplay: effective_autoplay,
                        });
                        self.pending_volume_sync = true;
                        self.lifecycle = LifecycleState::Initializing;
                        actions.push(RuntimeAction::EnsureWebView);
                    }
                    LifecycleState::Initializing | LifecycleState::Recovering => {
                        self.pending_load = Some(PendingLoad {
                            generation,
                            video_id,
                            start_seconds,
                            autoplay: effective_autoplay,
                        });
                        self.pending_volume_sync = true;
                        if self.api_load_failed {
                            self.api_load_failed = false;
                            actions.push(RuntimeAction::EvalJs(JsCommand::RetryApi));
                        }
                    }
                    LifecycleState::Failed => {
                        self.pending_load = Some(PendingLoad {
                            generation,
                            video_id,
                            start_seconds,
                            autoplay: effective_autoplay,
                        });
                        self.pending_volume_sync = true;
                        self.lifecycle = LifecycleState::Recovering;
                        actions.push(RuntimeAction::RecreateWebView);
                    }
                    LifecycleState::Ready => {
                        if self.pending_volume_sync {
                            self.pending_volume_sync = false;
                            actions.push(RuntimeAction::EvalJs(JsCommand::SetVolume {
                                volume: self.volume,
                            }));
                        }
                        actions.push(RuntimeAction::EvalJs(JsCommand::Load {
                            generation: generation.0,
                            video_id: video_id.0,
                            start_seconds,
                            autoplay: effective_autoplay,
                        }));
                    }
                }
            }

            PlayerCommand::Play { generation } => {
                if self.active_generation != Some(generation) {
                    return (events, actions);
                }
                let Some(video_id) = self.active_video_id.clone() else {
                    return (events, actions);
                };
                if !self.host_visible {
                    self.desired_playing = false;
                    events.push(PlayerEvent::PausedForVisibility {
                        generation,
                        video_id,
                        reason: VisibilityPauseReason::HostVisibilityFalse,
                    });
                    return (events, actions);
                }

                self.desired_playing = true;
                if let Some(pending) = self.pending_load.as_mut()
                    && pending.generation == generation
                {
                    pending.autoplay = true;
                }

                match self.lifecycle {
                    LifecycleState::Ready => {
                        actions.push(RuntimeAction::EvalJs(JsCommand::Play {
                            generation: generation.0,
                        }));
                    }
                    LifecycleState::Failed => {
                        self.pending_load = Some(PendingLoad {
                            generation,
                            video_id,
                            start_seconds: self.current_time_secs.floor(),
                            autoplay: true,
                        });
                        self.pending_volume_sync = true;
                        self.lifecycle = LifecycleState::Recovering;
                        actions.push(RuntimeAction::RecreateWebView);
                    }
                    LifecycleState::Uninitialized => {
                        self.pending_load = Some(PendingLoad {
                            generation,
                            video_id,
                            start_seconds: self.current_time_secs,
                            autoplay: true,
                        });
                        self.pending_volume_sync = true;
                        self.lifecycle = LifecycleState::Initializing;
                        actions.push(RuntimeAction::EnsureWebView);
                    }
                    LifecycleState::Initializing | LifecycleState::Recovering => {}
                }
            }

            PlayerCommand::Pause { generation } => {
                if self.active_generation != Some(generation) {
                    return (events, actions);
                }
                self.desired_playing = false;
                if let Some(pending) = self.pending_load.as_mut()
                    && pending.generation == generation
                {
                    pending.autoplay = false;
                }
                if self.lifecycle == LifecycleState::Ready {
                    actions.push(RuntimeAction::EvalJs(JsCommand::Pause {
                        generation: generation.0,
                    }));
                }
            }

            PlayerCommand::Seek {
                generation,
                seconds,
            } => {
                if self.active_generation != Some(generation) {
                    return (events, actions);
                }
                let clamped = sanitize_non_neg(seconds);
                let clamped = if self.duration_secs > 0.0 {
                    clamped.min(self.duration_secs)
                } else {
                    clamped
                };
                self.current_time_secs = clamped;
                if let Some(pending) = self.pending_load.as_mut()
                    && pending.generation == generation
                {
                    pending.start_seconds = clamped;
                }
                if self.lifecycle == LifecycleState::Ready {
                    actions.push(RuntimeAction::EvalJs(JsCommand::Seek {
                        generation: generation.0,
                        seconds: clamped,
                    }));
                }
            }

            PlayerCommand::SetVolume { volume } => {
                let volume = sanitize_unit(volume, self.volume);
                self.volume = volume;
                if volume > 0.0 {
                    self.muted = false;
                }
                if self.lifecycle == LifecycleState::Ready {
                    self.pending_volume_sync = false;
                    actions.push(RuntimeAction::EvalJs(JsCommand::SetVolume { volume }));
                } else {
                    self.pending_volume_sync = true;
                }
            }

            PlayerCommand::Stop { generation } => {
                if let Some(current) = self.active_generation
                    && generation < current
                {
                    return (events, actions);
                }
                self.active_generation = Some(generation);
                self.active_video_id = None;
                self.observed_state = ObservedPlaybackState::Unstarted;
                self.current_time_secs = 0.0;
                self.duration_secs = 0.0;
                self.desired_playing = false;
                self.ended_emitted = false;
                self.pending_load = None;
                self.pending_recovery = None;
                if self.lifecycle == LifecycleState::Ready {
                    actions.push(RuntimeAction::EvalJs(JsCommand::Stop {
                        generation: generation.0,
                    }));
                }
            }
        }

        (events, actions)
    }

    fn on_visibility_changed(
        &mut self,
        visible: bool,
        reason: Option<VisibilityPauseReason>,
    ) -> (Vec<PlayerEvent>, Vec<RuntimeAction>) {
        let mut events = Vec::new();
        let mut actions = Vec::new();

        self.host_visible = visible;
        if visible {
            // Visibility restoration intentionally does NOT resume playback.
            return (events, actions);
        }

        let was_active_playback = self.desired_playing
            || matches!(
                self.observed_state,
                ObservedPlaybackState::Playing | ObservedPlaybackState::Buffering
            );
        self.desired_playing = false;

        if let Some(pending) = self.pending_load.as_mut() {
            pending.autoplay = false;
        }

        if was_active_playback
            && let (Some(generation), Some(video_id)) =
                (self.active_generation, self.active_video_id.clone())
        {
            if self.lifecycle == LifecycleState::Ready {
                actions.push(RuntimeAction::EvalJs(JsCommand::Pause {
                    generation: generation.0,
                }));
            }
            if self.web_view_created {
                actions.push(RuntimeAction::PauseNativeMedia);
            }
            if self.observed_state == ObservedPlaybackState::Playing
                || self.observed_state == ObservedPlaybackState::Buffering
            {
                self.observed_state = ObservedPlaybackState::Paused;
            }
            events.push(PlayerEvent::PausedForVisibility {
                generation,
                video_id,
                reason: reason.unwrap_or(VisibilityPauseReason::HostVisibilityFalse),
            });
        }

        (events, actions)
    }

    fn on_bridge_envelope(
        &mut self,
        envelope: RawBridgeEnvelope,
    ) -> (Vec<PlayerEvent>, Vec<RuntimeAction>) {
        let mut events = Vec::new();
        let mut actions = Vec::new();

        // Enforce strict monotonic ordering from the bridge.
        if envelope.seq <= self.last_bridge_seq {
            return (events, actions);
        }
        self.last_bridge_seq = envelope.seq;

        match envelope.kind {
            RawBridgeMessage::BridgeReady => {
                // Bridge initialized; wait for YT.Player `PlayerReady` before flushing commands.
            }

            RawBridgeMessage::PlayerReady => {
                let was_recovering = self.lifecycle == LifecycleState::Recovering;
                self.lifecycle = LifecycleState::Ready;
                self.api_load_failed = false;
                events.push(PlayerEvent::Ready);

                if self.pending_volume_sync || (self.volume - 1.0).abs() > f64::EPSILON {
                    self.pending_volume_sync = false;
                    actions.push(RuntimeAction::EvalJs(JsCommand::SetVolume {
                        volume: self.volume,
                    }));
                }

                if let Some(pending) = self.pending_load.take() {
                    let effective_autoplay = pending.autoplay && self.host_visible;
                    self.desired_playing = effective_autoplay;
                    actions.push(RuntimeAction::EvalJs(JsCommand::Load {
                        generation: pending.generation.0,
                        video_id: pending.video_id.0,
                        start_seconds: pending.start_seconds,
                        autoplay: effective_autoplay,
                    }));
                }

                if was_recovering
                    && let Some((gen_opt, vid_opt, cued_at_secs)) = self.pending_recovery.take()
                {
                    events.push(PlayerEvent::Recovered {
                        generation: gen_opt,
                        video_id: vid_opt,
                        cued_at_secs,
                    });
                }
            }

            RawBridgeMessage::StateChange {
                generation,
                video_id,
                state,
                current_time,
                duration,
                volume,
                muted,
            } => {
                let gen_id = PlayerGeneration(generation);
                if !self.is_active(gen_id, Some(&video_id)) {
                    return (events, actions);
                }

                let mapped_state = map_yt_state(state);
                let current_time_secs = sanitize_non_neg(current_time);
                let duration_secs = sanitize_non_neg(duration);
                let clean_vol = volume.map(|v| sanitize_unit(v, self.volume));

                if let Some(v) = clean_vol {
                    self.volume = v;
                }
                if let Some(m) = muted {
                    self.muted = m;
                }

                if mapped_state == ObservedPlaybackState::Playing && !self.host_visible {
                    // Closed async race: embed transitioned to Playing after host became hidden.
                    self.desired_playing = false;
                    self.observed_state = ObservedPlaybackState::Paused;
                    actions.push(RuntimeAction::EvalJs(JsCommand::Pause { generation }));
                    actions.push(RuntimeAction::PauseNativeMedia);
                    events.push(PlayerEvent::PausedForVisibility {
                        generation: gen_id,
                        video_id: VideoId(video_id),
                        reason: VisibilityPauseReason::HostVisibilityFalse,
                    });
                    return (events, actions);
                }

                if mapped_state == ObservedPlaybackState::Ended {
                    if self.ended_emitted {
                        return (events, actions);
                    }
                    self.ended_emitted = true;
                    self.desired_playing = false;
                }

                self.observed_state = mapped_state;
                self.current_time_secs = current_time_secs;
                if duration_secs > 0.0 {
                    self.duration_secs = duration_secs;
                }
                if matches!(
                    mapped_state,
                    ObservedPlaybackState::Paused | ObservedPlaybackState::Cued
                ) {
                    self.desired_playing = false;
                }

                let vid = VideoId(video_id);
                events.push(PlayerEvent::StateChanged {
                    generation: gen_id,
                    video_id: vid.clone(),
                    state: mapped_state,
                    current_time_secs: self.current_time_secs,
                    duration_secs: self.duration_secs,
                    volume: clean_vol,
                    muted,
                });

                if mapped_state == ObservedPlaybackState::Ended {
                    events.push(PlayerEvent::Ended {
                        generation: gen_id,
                        video_id: vid,
                    });
                }
            }

            RawBridgeMessage::Progress {
                generation,
                video_id,
                current_time,
                duration,
                volume,
                muted,
            } => {
                let gen_id = PlayerGeneration(generation);
                if !self.is_active(gen_id, Some(&video_id)) {
                    return (events, actions);
                }
                self.current_time_secs = sanitize_non_neg(current_time);
                let clean_dur = sanitize_non_neg(duration);
                if clean_dur > 0.0 {
                    self.duration_secs = clean_dur;
                }
                if let Some(v) = volume {
                    self.volume = sanitize_unit(v, self.volume);
                }
                if let Some(m) = muted {
                    self.muted = m;
                }

                events.push(PlayerEvent::Progress {
                    generation: gen_id,
                    video_id: VideoId(video_id),
                    progress: PlaybackProgress {
                        current_time_secs: self.current_time_secs,
                        duration_secs: self.duration_secs,
                    },
                });
            }

            RawBridgeMessage::Error {
                generation,
                video_id,
                code,
                detail,
            } => {
                if let Some(gen_raw) = generation {
                    let gen_id = PlayerGeneration(gen_raw);
                    if !self.is_active(gen_id, video_id.as_deref()) {
                        return (events, actions);
                    }
                }
                self.desired_playing = false;
                events.push(PlayerEvent::Error {
                    generation: generation.map(PlayerGeneration),
                    video_id: video_id.map(VideoId),
                    error: PlayerError::from_youtube_error_code(code, detail),
                });
            }

            RawBridgeMessage::ApiError {
                generation,
                video_id,
                detail,
            } => {
                if let Some(gen_raw) = generation {
                    let gen_id = PlayerGeneration(gen_raw);
                    if !self.is_active(gen_id, video_id.as_deref()) {
                        return (events, actions);
                    }
                }
                self.desired_playing = false;
                self.api_load_failed = true;
                events.push(PlayerEvent::Error {
                    generation: generation.map(PlayerGeneration),
                    video_id: video_id.map(VideoId),
                    error: PlayerError::ApiLoadFailed { detail },
                });
            }
        }

        (events, actions)
    }

    fn on_web_content_terminated(
        &mut self,
        now: Instant,
    ) -> (Vec<PlayerEvent>, Vec<RuntimeAction>) {
        let mut events = Vec::new();
        let mut actions = Vec::new();

        while let Some(&oldest) = self.recent_terminations.front() {
            if now.duration_since(oldest) > CRASH_LOOP_WINDOW {
                self.recent_terminations.pop_front();
            } else {
                break;
            }
        }
        self.recent_terminations.push_back(now);

        let cued_at_secs = self.current_time_secs.max(0.0).floor();
        let gen_opt = self.active_generation;
        let vid_opt = self.active_video_id.clone();

        self.desired_playing = false;
        self.observed_state = if vid_opt.is_some() {
            ObservedPlaybackState::Cued
        } else {
            ObservedPlaybackState::Unstarted
        };
        self.current_time_secs = cued_at_secs;
        self.web_view_created = false;
        self.api_load_failed = false;
        self.last_bridge_seq = 0;
        self.pending_volume_sync = true;

        events.push(PlayerEvent::WebContentProcessTerminated {
            generation: gen_opt,
            video_id: vid_opt.clone(),
            last_position_secs: cued_at_secs,
        });

        if self.recent_terminations.len() > MAX_RECOVERY_ATTEMPTS_IN_WINDOW as usize {
            self.lifecycle = LifecycleState::Failed;
            self.pending_load = None;
            self.pending_recovery = None;
            events.push(PlayerEvent::Error {
                generation: gen_opt,
                video_id: vid_opt,
                error: PlayerError::WebContentTerminated,
            });
            return (events, actions);
        }

        self.lifecycle = LifecycleState::Recovering;
        self.pending_recovery = Some((gen_opt, vid_opt.clone(), cued_at_secs));
        if let (Some(generation), Some(video_id)) = (gen_opt, vid_opt) {
            self.pending_load = Some(PendingLoad {
                generation,
                video_id,
                start_seconds: cued_at_secs,
                autoplay: false,
            });
        } else {
            self.pending_load = None;
        }
        actions.push(RuntimeAction::RecreateWebView);

        (events, actions)
    }

    fn on_navigation_failed(&mut self, detail: String) -> Vec<PlayerEvent> {
        self.desired_playing = false;
        if matches!(
            self.lifecycle,
            LifecycleState::Initializing | LifecycleState::Recovering
        ) {
            self.lifecycle = LifecycleState::Failed;
        }
        vec![PlayerEvent::Error {
            generation: self.active_generation,
            video_id: self.active_video_id.clone(),
            error: PlayerError::ApiLoadFailed { detail },
        }]
    }
}

fn map_yt_state(code: i32) -> ObservedPlaybackState {
    match code {
        0 => ObservedPlaybackState::Ended,
        1 => ObservedPlaybackState::Playing,
        2 => ObservedPlaybackState::Paused,
        3 => ObservedPlaybackState::Buffering,
        5 => ObservedPlaybackState::Cued,
        _ => ObservedPlaybackState::Unstarted,
    }
}

fn sanitize_non_neg(value: f64) -> f64 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        0.0
    }
}

fn sanitize_unit(value: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        fallback.clamp(0.0, 1.0)
    }
}

fn generate_bridge_token() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn load_bundled_player_html() -> String {
    let bundle = NSBundle::mainBundle();
    if let Some(url) =
        bundle.URLForResource_withExtension(Some(ns_string!("player")), Some(ns_string!("html")))
        && let Some(path) = url.path()
        && let Ok(contents) = std::fs::read_to_string(path.to_string())
        && !contents.is_empty()
    {
        return contents;
    }
    BUNDLED_PLAYER_HTML_FALLBACK.to_string()
}

fn is_benign_navigation_error(error: &NSError) -> bool {
    let domain = error.domain().to_string();
    let code = error.code();
    // NSURLErrorCancelled (-999) and WebKitErrorFrameLoadInterruptedByPolicyChange (102)
    (domain == "NSURLErrorDomain" && code == -999) || (domain == "WebKitErrorDomain" && code == 102)
}

#[derive(Default)]
struct HostViewIvars {
    inner: RefCell<Weak<RefCell<PlayerRuntime>>>,
    had_valid_size: Cell<bool>,
    ever_mounted_in_window: Cell<bool>,
}

define_class!(
    // SAFETY:
    // - `NSView` requires main-thread access, enforced with `#[thread_kind = MainThreadOnly]`.
    // - `PlayerHostView` does not implement `Drop`.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = HostViewIvars]
    struct PlayerHostView;

    impl PlayerHostView {
        #[unsafe(method(isOpaque))]
        fn is_opaque(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            NSColor::blackColor().setFill();
            NSRectFill(self.bounds());
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            self.sync_web_view_layout_and_visibility();
        }

        #[unsafe(method(resizeSubviewsWithOldSize:))]
        fn resize_subviews_with_old_size(&self, old_size: NSSize) {
            let _: () = unsafe { msg_send![super(self), resizeSubviewsWithOldSize: old_size] };
            self.sync_web_view_layout_and_visibility();
        }

        #[unsafe(method(viewDidHide))]
        fn view_did_hide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidHide] };
            self.notify_visibility_changed(Some(VisibilityPauseReason::ViewHidden));
        }

        #[unsafe(method(viewDidUnhide))]
        fn view_did_unhide(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidUnhide] };
            self.notify_visibility_changed(None);
        }

        #[unsafe(method(viewWillMoveToWindow:))]
        fn view_will_move_to_window(&self, new_window: Option<&NSWindow>) {
            let _: () = unsafe { msg_send![super(self), viewWillMoveToWindow: new_window] };
            if let Some(rc) = self.ivars().inner.borrow().upgrade() {
                PlayerRuntime::update_window_observers(&rc, new_window);
            }
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn view_did_move_to_window(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
            let reason = if self.window().is_some() {
                self.ivars().ever_mounted_in_window.set(true);
                None
            } else if self.ivars().ever_mounted_in_window.get() {
                Some(VisibilityPauseReason::DetachedFromWindow)
            } else {
                None
            };
            self.notify_visibility_changed(reason);
        }
    }
);

impl PlayerHostView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(HostViewIvars::default());
        let view: Retained<Self> =
            unsafe { msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::ZERO)] };
        view.setWantsLayer(true);
        view.setClipsToBounds(true);
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        view.setAccessibilityIdentifier(Some(ns_string!("player.host")));
        view
    }

    fn bind_runtime(&self, runtime: &Rc<RefCell<PlayerRuntime>>) {
        *self.ivars().inner.borrow_mut() = Rc::downgrade(runtime);
    }

    fn sync_web_view_layout_and_visibility(&self) {
        let bounds = self.bounds();
        let (x, y, w, h) = letterbox_16_9_rect(bounds.size.width, bounds.size.height);
        if meets_official_embed_minimum(w, h) {
            self.ivars().had_valid_size.set(true);
        }
        if let Some(rc) = self.ivars().inner.borrow().upgrade() {
            let web_view = rc.borrow().web_view.clone();
            if let Some(wv) = web_view {
                wv.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)));
            }
            if self.ivars().had_valid_size.get() && !meets_official_embed_minimum(w, h) {
                PlayerRuntime::recompute_visibility(&rc, Some(VisibilityPauseReason::ViewportTooSmall));
            }
        }
    }

    fn notify_visibility_changed(&self, reason: Option<VisibilityPauseReason>) {
        if let Some(rc) = self.ivars().inner.borrow().upgrade() {
            PlayerRuntime::recompute_visibility(&rc, reason);
        }
    }

    fn compute_visibility(&self, explicit_host_visible: bool, mtm: MainThreadMarker) -> (bool, Option<VisibilityPauseReason>) {
        if !explicit_host_visible {
            return (false, Some(VisibilityPauseReason::HostVisibilityFalse));
        }
        if self.isHiddenOrHasHiddenAncestor() {
            return (false, Some(VisibilityPauseReason::ViewHidden));
        }
        if NSApplication::sharedApplication(mtm).isHidden() {
            return (false, Some(VisibilityPauseReason::AppHidden));
        }
        if let Some(window) = self.window() {
            if window.isMiniaturized() {
                return (false, Some(VisibilityPauseReason::WindowMiniaturized));
            }
        } else if self.ivars().ever_mounted_in_window.get() {
            return (false, Some(VisibilityPauseReason::DetachedFromWindow));
        }
        if self.ivars().had_valid_size.get() {
            let bounds = self.bounds();
            let (_, _, w, h) = letterbox_16_9_rect(bounds.size.width, bounds.size.height);
            if !meets_official_embed_minimum(w, h) {
                return (false, Some(VisibilityPauseReason::ViewportTooSmall));
            }
        }
        (true, None)
    }
}

#[derive(Default)]
struct DelegateIvars {
    inner: RefCell<Weak<RefCell<PlayerRuntime>>>,
}

define_class!(
    // SAFETY:
    // - `NSObject` has no special subclassing requirements.
    // - Delegate is main-thread-only matching WebKit and AppKit protocols.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    struct PlayerDelegate;

    impl PlayerDelegate {
        #[unsafe(method(handleWindowWillMiniaturize:))]
        fn handle_window_will_miniaturize(&self, _notification: &NSNotification) {
            if let Some(rc) = self.ivars().inner.borrow().upgrade() {
                PlayerRuntime::force_pause_for_notification(
                    &rc,
                    VisibilityPauseReason::WindowMiniaturized,
                );
            }
        }

        #[unsafe(method(handleWindowDidMiniaturize:))]
        fn handle_window_did_miniaturize(&self, _notification: &NSNotification) {
            if let Some(rc) = self.ivars().inner.borrow().upgrade() {
                PlayerRuntime::recompute_visibility(
                    &rc,
                    Some(VisibilityPauseReason::WindowMiniaturized),
                );
            }
        }

        #[unsafe(method(handleWindowDidDeminiaturize:))]
        fn handle_window_did_deminiaturize(&self, _notification: &NSNotification) {
            if let Some(rc) = self.ivars().inner.borrow().upgrade() {
                PlayerRuntime::recompute_visibility(&rc, None);
            }
        }

        #[unsafe(method(handleWindowWillClose:))]
        fn handle_window_will_close(&self, _notification: &NSNotification) {
            if let Some(rc) = self.ivars().inner.borrow().upgrade() {
                PlayerRuntime::force_pause_for_notification(&rc, VisibilityPauseReason::WindowClosed);
            }
        }

        #[unsafe(method(handleAppDidHide:))]
        fn handle_app_did_hide(&self, _notification: &NSNotification) {
            if let Some(rc) = self.ivars().inner.borrow().upgrade() {
                PlayerRuntime::force_pause_for_notification(&rc, VisibilityPauseReason::AppHidden);
            }
        }

        #[unsafe(method(handleAppDidUnhide:))]
        fn handle_app_did_unhide(&self, _notification: &NSNotification) {
            if let Some(rc) = self.ivars().inner.borrow().upgrade() {
                PlayerRuntime::recompute_visibility(&rc, None);
            }
        }
    }

    unsafe impl NSObjectProtocol for PlayerDelegate {}

    unsafe impl WKScriptMessageHandler for PlayerDelegate {
        #[allow(non_snake_case)]
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        unsafe fn userContentController_didReceiveScriptMessage(
            &self,
            _user_content_controller: &WKUserContentController,
            message: &WKScriptMessage,
        ) {
            let Some(rc) = self.ivars().inner.borrow().upgrade() else {
                return;
            };
            PlayerRuntime::handle_script_message(&rc, message);
        }
    }

    #[allow(non_snake_case)]
    unsafe impl WKNavigationDelegate for PlayerDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        unsafe fn webView_decidePolicyForNavigationAction_decisionHandler(
            &self,
            web_view: &WKWebView,
            navigation_action: &WKNavigationAction,
            decision_handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let Some(rc) = self.ivars().inner.borrow().upgrade() else {
                decision_handler.call((WKNavigationActionPolicy::Cancel,));
                return;
            };
            let (is_current, expected_host) = {
                let guard = rc.borrow();
                let is_current = guard
                    .web_view
                    .as_ref()
                    .is_some_and(|active| Retained::as_ptr(active) == (web_view as *const WKWebView));
                (is_current, guard.identity.host.clone())
            };
            if !is_current {
                decision_handler.call((WKNavigationActionPolicy::Cancel,));
                return;
            }

            let (target_has_frame, target_is_main_frame, url_str) = unsafe {
                let target_frame = navigation_action.targetFrame();
                let target_has_frame = target_frame.is_some();
                let target_is_main_frame = target_frame
                    .as_ref()
                    .is_some_and(|frame| frame.isMainFrame());
                let url_str = navigation_action
                    .request()
                    .URL()
                    .and_then(|u| u.absoluteString())
                    .map(|s| s.to_string());
                (target_has_frame, target_is_main_frame, url_str)
            };

            match decide_navigation_policy(
                target_has_frame,
                target_is_main_frame,
                url_str.as_deref(),
                &expected_host,
            ) {
                NavigationDecision::Allow => {
                    decision_handler.call((WKNavigationActionPolicy::Allow,));
                }
                NavigationDecision::Cancel => {
                    decision_handler.call((WKNavigationActionPolicy::Cancel,));
                }
                NavigationDecision::CancelExternal(url) => {
                    decision_handler.call((WKNavigationActionPolicy::Cancel,));
                    PlayerRuntime::enqueue_events(
                        &rc,
                        vec![PlayerEvent::ExternalNavigationBlocked { url }],
                    );
                }
            }
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        unsafe fn webView_didFailProvisionalNavigation_withError(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            if is_benign_navigation_error(error) {
                return;
            }
            if let Some(rc) = self.ivars().inner.borrow().upgrade() {
                PlayerRuntime::handle_navigation_error(&rc, web_view, error);
            }
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        unsafe fn webView_didFailNavigation_withError(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            if is_benign_navigation_error(error) {
                return;
            }
            if let Some(rc) = self.ivars().inner.borrow().upgrade() {
                PlayerRuntime::handle_navigation_error(&rc, web_view, error);
            }
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        unsafe fn webViewWebContentProcessDidTerminate(&self, web_view: &WKWebView) {
            if let Some(rc) = self.ivars().inner.borrow().upgrade() {
                PlayerRuntime::handle_web_content_terminated(&rc, web_view);
            }
        }
    }

    #[allow(non_snake_case)]
    unsafe impl WKUIDelegate for PlayerDelegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        unsafe fn webView_createWebViewWithConfiguration_forNavigationAction_windowFeatures(
            &self,
            web_view: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            navigation_action: &WKNavigationAction,
            _window_features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            if let Some(rc) = self.ivars().inner.borrow().upgrade() {
                let is_current = rc
                    .borrow()
                    .web_view
                    .as_ref()
                    .is_some_and(|active| Retained::as_ptr(active) == (web_view as *const WKWebView));
                if is_current
                    && let Some(url) = unsafe {
                        navigation_action
                            .request()
                            .URL()
                            .and_then(|u| u.absoluteString())
                    }
                {
                    PlayerRuntime::enqueue_events(
                        &rc,
                        vec![PlayerEvent::ExternalNavigationBlocked {
                            url: url.to_string(),
                        }],
                    );
                }
            }
            None
        }
    }
);

impl PlayerDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars::default());
        unsafe { msg_send![super(this), init] }
    }

    fn bind_runtime(&self, runtime: &Rc<RefCell<PlayerRuntime>>) {
        *self.ivars().inner.borrow_mut() = Rc::downgrade(runtime);
    }
}

struct EventDrainGuard {
    flag: Rc<Cell<bool>>,
}

impl Drop for EventDrainGuard {
    fn drop(&mut self) {
        self.flag.set(false);
    }
}

struct PlayerRuntime {
    mtm: MainThreadMarker,
    config: PlayerConfig,
    identity: EmbedIdentity,
    core: PlayerCore,
    explicit_host_visible: bool,
    host_view: Retained<PlayerHostView>,
    delegate: Retained<PlayerDelegate>,
    web_view: Option<Retained<WKWebView>>,
    content_controller: Option<Retained<WKUserContentController>>,
    observed_window: Option<Retained<NSWindow>>,
    bridge_token: String,
    event_queue: Rc<RefCell<VecDeque<PlayerEvent>>>,
    is_draining_events: Rc<Cell<bool>>,
    event_sink: Rc<RefCell<Box<dyn FnMut(PlayerEvent)>>>,
}

impl PlayerRuntime {
    fn create(
        mtm: MainThreadMarker,
        config: PlayerConfig,
        on_event: impl FnMut(PlayerEvent) + 'static,
    ) -> Result<Rc<RefCell<Self>>, PlayerError> {
        let identity = EmbedIdentity::resolve_main_bundle(config.bundle_id_override.as_deref())?;
        let host_view = PlayerHostView::new(mtm);
        let delegate = PlayerDelegate::new(mtm);
        let initial_volume = config.initial_volume;

        let runtime = Rc::new(RefCell::new(Self {
            mtm,
            config,
            identity,
            core: PlayerCore::new(initial_volume),
            explicit_host_visible: true,
            host_view: host_view.clone(),
            delegate: delegate.clone(),
            web_view: None,
            content_controller: None,
            observed_window: None,
            bridge_token: String::new(),
            event_queue: Rc::new(RefCell::new(VecDeque::new())),
            is_draining_events: Rc::new(Cell::new(false)),
            event_sink: Rc::new(RefCell::new(Box::new(on_event))),
        }));

        host_view.bind_runtime(&runtime);
        delegate.bind_runtime(&runtime);

        let center = NSNotificationCenter::defaultCenter();
        unsafe {
            center.addObserver_selector_name_object(
                &delegate,
                sel!(handleAppDidHide:),
                Some(NSApplicationDidHideNotification),
                None,
            );
            center.addObserver_selector_name_object(
                &delegate,
                sel!(handleAppDidUnhide:),
                Some(NSApplicationDidUnhideNotification),
                None,
            );
        }

        Ok(runtime)
    }

    fn enqueue_events(rc: &Rc<RefCell<Self>>, events: Vec<PlayerEvent>) {
        if events.is_empty() {
            return;
        }
        let (queue, draining, sink) = {
            let guard = rc.borrow();
            (
                guard.event_queue.clone(),
                guard.is_draining_events.clone(),
                guard.event_sink.clone(),
            )
        };
        queue.borrow_mut().extend(events);
        if draining.get() {
            return;
        }
        draining.set(true);
        let _reset = EventDrainGuard { flag: draining };
        loop {
            let next = queue.borrow_mut().pop_front();
            let Some(event) = next else {
                break;
            };
            (sink.borrow_mut())(event);
        }
    }

    fn execute_actions(rc: &Rc<RefCell<Self>>, actions: Vec<RuntimeAction>) {
        for action in actions {
            match action {
                RuntimeAction::EnsureWebView => {
                    let already_exists = rc.borrow().web_view.is_some();
                    if !already_exists {
                        Self::create_and_load_web_view(rc);
                    }
                }
                RuntimeAction::RecreateWebView => {
                    Self::teardown_web_view(&mut rc.borrow_mut());
                    Self::create_and_load_web_view(rc);
                }
                RuntimeAction::EvalJs(cmd) => {
                    let web_view = rc.borrow().web_view.clone();
                    if let Some(wv) = web_view {
                        Self::eval_js(&wv, &cmd);
                    }
                }
                RuntimeAction::PauseNativeMedia => {
                    let web_view = rc.borrow().web_view.clone();
                    if let Some(wv) = web_view {
                        unsafe {
                            wv.pauseAllMediaPlaybackWithCompletionHandler(None);
                        }
                    }
                }
            }
        }
    }

    fn create_and_load_web_view(rc: &Rc<RefCell<Self>>) {
        let token = generate_bridge_token();
        let (mtm, identity, inspectable, host_view, delegate) = {
            let mut guard = rc.borrow_mut();
            guard.bridge_token = token.clone();
            (
                guard.mtm,
                guard.identity.clone(),
                guard.config.inspectable,
                guard.host_view.clone(),
                guard.delegate.clone(),
            )
        };

        let config = unsafe { WKWebViewConfiguration::new(mtm) };
        let user_content_controller = unsafe { WKUserContentController::new(mtm) };
        let token_script_source = format!(
            "Object.defineProperty(window, '__YT_RUST_BRIDGE_TOKEN__', {{ value: {}, writable: false, configurable: false, enumerable: false }});",
            serde_json::to_string(&token).unwrap_or_else(|_| "\"\"".to_string())
        );
        let bounds = host_view.bounds();
        let (x, y, w, h) = letterbox_16_9_rect(bounds.size.width, bounds.size.height);
        let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        let web_view = unsafe {
            config.setMediaTypesRequiringUserActionForPlayback(WKAudiovisualMediaTypes::None);
            config.setAllowsAirPlayForMediaPlayback(true);
            config.setApplicationNameForUserAgent(Some(ns_string!("yt-rust")));

            let preferences = config.preferences();
            preferences.setJavaScriptCanOpenWindowsAutomatically(false);
            preferences.setElementFullscreenEnabled(false);

            let user_script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(mtm),
                &NSString::from_str(&token_script_source),
                WKUserScriptInjectionTime::AtDocumentStart,
                true,
            );
            user_content_controller.addUserScript(&user_script);

            let handler_proto = ProtocolObject::from_ref(&*delegate);
            user_content_controller.addScriptMessageHandler_name(
                handler_proto,
                &NSString::from_str(SCRIPT_MESSAGE_HANDLER_NAME),
            );
            config.setUserContentController(&user_content_controller);

            let web_view = WKWebView::initWithFrame_configuration(
                WKWebView::alloc(mtm),
                frame,
                &config,
            );
            web_view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            web_view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            web_view.setUnderPageBackgroundColor(Some(&NSColor::blackColor()));
            web_view.setAllowsBackForwardNavigationGestures(false);
            web_view.setAllowsLinkPreview(false);
            web_view.setInspectable(inspectable);
            web_view
        };
        web_view.setAccessibilityIdentifier(Some(ns_string!("player.web")));
        web_view.setAccessibilityLabel(Some(ns_string!("YouTube player")));

        host_view.addSubview(&web_view);

        let created_events = {
            let mut guard = rc.borrow_mut();
            guard.web_view = Some(web_view.clone());
            guard.content_controller = Some(user_content_controller);
            guard.core.mark_web_view_created()
        };
        Self::enqueue_events(rc, created_events);

        let html = load_bundled_player_html();
        let base_url = NSURL::URLWithString(&NSString::from_str(&identity.base_url));
        if base_url.is_none() {
            let events = rc.borrow_mut().core.on_navigation_failed(format!(
                "Invalid HTTPS base URL derived from bundle ID: {}",
                identity.base_url
            ));
            Self::enqueue_events(rc, events);
            return;
        }
        unsafe {
            web_view.loadHTMLString_baseURL(&NSString::from_str(&html), base_url.as_deref());
        }
    }

    fn teardown_web_view(guard: &mut PlayerRuntime) {
        if let Some(controller) = guard.content_controller.take() {
            unsafe {
                controller.removeAllUserScripts();
                controller.removeScriptMessageHandlerForName(&NSString::from_str(
                    SCRIPT_MESSAGE_HANDLER_NAME,
                ));
            }
        }
        if let Some(wv) = guard.web_view.take() {
            unsafe {
                wv.stopLoading();
                wv.setNavigationDelegate(None);
                wv.setUIDelegate(None);
            }
            wv.removeFromSuperview();
        }
    }

    fn teardown_all(guard: &mut PlayerRuntime) {
        let center = NSNotificationCenter::defaultCenter();
        unsafe {
            center.removeObserver(&guard.delegate);
        }
        guard.observed_window = None;
        Self::teardown_web_view(guard);
    }

    fn eval_js(web_view: &WKWebView, cmd: &JsCommand) {
        let Ok(json) = serde_json::to_string(cmd) else {
            return;
        };
        let script = format!("window.__ytRustPlayer && window.__ytRustPlayer.dispatch({json}); true;");
        let block = RcBlock::new(|_res: *mut AnyObject, _err: *mut NSError| {});
        unsafe {
            web_view.evaluateJavaScript_completionHandler(
                &NSString::from_str(&script),
                Some(&block),
            );
        }
    }

    fn update_window_observers(rc: &Rc<RefCell<Self>>, new_window: Option<&NSWindow>) {
        let center = NSNotificationCenter::defaultCenter();
        let (delegate, old_window) = {
            let mut guard = rc.borrow_mut();
            let old = guard.observed_window.take();
            guard.observed_window = new_window.map(|w| w.retain());
            (guard.delegate.clone(), old)
        };

        if let Some(old) = old_window {
            let obj: &AnyObject = &old;
            unsafe {
                center.removeObserver_name_object(
                    &delegate,
                    Some(NSWindowWillMiniaturizeNotification),
                    Some(obj),
                );
                center.removeObserver_name_object(
                    &delegate,
                    Some(NSWindowDidMiniaturizeNotification),
                    Some(obj),
                );
                center.removeObserver_name_object(
                    &delegate,
                    Some(NSWindowDidDeminiaturizeNotification),
                    Some(obj),
                );
                center.removeObserver_name_object(
                    &delegate,
                    Some(NSWindowWillCloseNotification),
                    Some(obj),
                );
            }
        }

        if let Some(win) = new_window {
            let obj: &AnyObject = win;
            unsafe {
                center.addObserver_selector_name_object(
                    &delegate,
                    sel!(handleWindowWillMiniaturize:),
                    Some(NSWindowWillMiniaturizeNotification),
                    Some(obj),
                );
                center.addObserver_selector_name_object(
                    &delegate,
                    sel!(handleWindowDidMiniaturize:),
                    Some(NSWindowDidMiniaturizeNotification),
                    Some(obj),
                );
                center.addObserver_selector_name_object(
                    &delegate,
                    sel!(handleWindowDidDeminiaturize:),
                    Some(NSWindowDidDeminiaturizeNotification),
                    Some(obj),
                );
                center.addObserver_selector_name_object(
                    &delegate,
                    sel!(handleWindowWillClose:),
                    Some(NSWindowWillCloseNotification),
                    Some(obj),
                );
            }
        }
    }

    fn recompute_visibility(
        rc: &Rc<RefCell<Self>>,
        fallback_reason: Option<VisibilityPauseReason>,
    ) {
        let (visible, computed_reason) = {
            let guard = rc.borrow();
            guard
                .host_view
                .compute_visibility(guard.explicit_host_visible, guard.mtm)
        };
        let (events, actions) = rc
            .borrow_mut()
            .core
            .on_visibility_changed(visible, computed_reason.or(fallback_reason));
        Self::execute_actions(rc, actions);
        Self::enqueue_events(rc, events);
    }

    fn force_pause_for_notification(rc: &Rc<RefCell<Self>>, reason: VisibilityPauseReason) {
        let (events, actions) = rc
            .borrow_mut()
            .core
            .on_visibility_changed(false, Some(reason));
        Self::execute_actions(rc, actions);
        Self::enqueue_events(rc, events);
    }

    fn handle_script_message(rc: &Rc<RefCell<Self>>, message: &WKScriptMessage) {
        let (expected_host, expected_token, active_web_view) = {
            let guard = rc.borrow();
            (
                guard.identity.host.clone(),
                guard.bridge_token.clone(),
                guard.web_view.clone(),
            )
        };

        let Some(active_wv) = active_web_view else {
            return;
        };
        let Some(msg_wv) = (unsafe { message.webView() }) else {
            return;
        };
        if Retained::as_ptr(&active_wv) != Retained::as_ptr(&msg_wv) {
            return;
        }
        if unsafe { message.name() }.to_string() != SCRIPT_MESSAGE_HANDLER_NAME {
            return;
        }

        let body_str = match unsafe { message.body() }.downcast::<NSString>() {
            Ok(s) => s.to_string(),
            Err(_) => return,
        };
        let Ok(envelope) = serde_json::from_str::<RawBridgeEnvelope>(&body_str) else {
            return;
        };

        let (is_main_frame, origin_protocol, origin_host, origin_port, req_url) = unsafe {
            let frame_info = message.frameInfo();
            let security_origin = frame_info.securityOrigin();
            let req_url = frame_info
                .request()
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string());
            (
                frame_info.isMainFrame(),
                security_origin.protocol().to_string(),
                security_origin.host().to_string(),
                security_origin.port(),
                req_url,
            )
        };

        let trusted = verify_bridge_source(
            is_main_frame,
            &origin_protocol,
            &origin_host,
            origin_port,
            req_url.as_deref(),
            &expected_host,
            &envelope.token,
            &expected_token,
        );
        if !trusted {
            return;
        }

        let (events, actions) = rc.borrow_mut().core.on_bridge_envelope(envelope);
        Self::execute_actions(rc, actions);
        Self::enqueue_events(rc, events);
    }

    fn handle_navigation_error(rc: &Rc<RefCell<Self>>, web_view: &WKWebView, error: &NSError) {
        let is_current = rc
            .borrow()
            .web_view
            .as_ref()
            .is_some_and(|active| Retained::as_ptr(active) == (web_view as *const WKWebView));
        if !is_current {
            return;
        }
        let detail = error.localizedDescription().to_string();
        let events = rc.borrow_mut().core.on_navigation_failed(detail);
        Self::enqueue_events(rc, events);
    }

    fn handle_web_content_terminated(rc: &Rc<RefCell<Self>>, web_view: &WKWebView) {
        let is_current = rc
            .borrow()
            .web_view
            .as_ref()
            .is_some_and(|active| Retained::as_ptr(active) == (web_view as *const WKWebView));
        if !is_current {
            return;
        }
        let (events, actions) = rc
            .borrow_mut()
            .core
            .on_web_content_terminated(Instant::now());
        Self::execute_actions(rc, actions);
        Self::enqueue_events(rc, events);
    }
}

/// Frontend-independent macOS `WKWebView` YouTube player controller.
pub struct WebKitPlayer {
    runtime: Rc<RefCell<PlayerRuntime>>,
}

/// Convenient alias for the macOS player component.
pub type Player = WebKitPlayer;

impl WebKitPlayer {
    /// Construct a lazily initialized player component. Does not create a `WKWebView` yet.
    pub fn new(
        mtm: MainThreadMarker,
        config: PlayerConfig,
        on_event: impl FnMut(PlayerEvent) + 'static,
    ) -> Result<Self, PlayerError> {
        let runtime = PlayerRuntime::create(mtm, config, on_event)?;
        Ok(Self { runtime })
    }

    /// Lightweight mountable container `NSView` (black 16:9 letterbox). Safe to mount before WebKit init.
    pub fn view(&self) -> Retained<NSView> {
        let host: Retained<PlayerHostView> = self.runtime.borrow().host_view.clone();
        host.into_super()
    }

    /// Returns the lazily created `WKWebView` (`None` until the first load/play triggers WebKit init).
    pub fn web_view(&self) -> Option<Retained<WKWebView>> {
        self.runtime.borrow().web_view.clone()
    }

    /// Returns `true` once the `WKWebView` has been lazily instantiated.
    pub fn is_initialized(&self) -> bool {
        self.runtime.borrow().web_view.is_some()
    }

    /// Derived HTTPS embed identity from the app's registered bundle identifier.
    pub fn identity(&self) -> EmbedIdentity {
        self.runtime.borrow().identity.clone()
    }

    /// Current read-only state snapshot.
    pub fn snapshot(&self) -> PlayerSnapshot {
        self.runtime.borrow().core.snapshot()
    }

    /// Dispatch a typed command to the player.
    pub fn send(&self, command: PlayerCommand) {
        let (events, actions) = self.runtime.borrow_mut().core.accept_command(command);
        PlayerRuntime::execute_actions(&self.runtime, actions);
        PlayerRuntime::enqueue_events(&self.runtime, events);
    }

    /// Inform the player of host visibility (e.g. player split-pane collapse/expand).
    /// Becoming hidden immediately pauses active playback; becoming visible never auto-resumes.
    pub fn set_host_visible(&self, visible: bool) {
        self.runtime.borrow_mut().explicit_host_visible = visible;
        let reason = if visible {
            None
        } else {
            Some(VisibilityPauseReason::HostVisibilityFalse)
        };
        PlayerRuntime::recompute_visibility(&self.runtime, reason);
    }

    /// Returns whether the host view is currently considered visible.
    pub fn is_host_visible(&self) -> bool {
        self.runtime.borrow().core.host_visible
    }

    /// Explicitly tear down the `WKWebView` and notification observers.
    pub fn teardown(&self) {
        PlayerRuntime::teardown_all(&mut self.runtime.borrow_mut());
    }
}

impl Drop for WebKitPlayer {
    fn drop(&mut self) {
        PlayerRuntime::teardown_all(&mut self.runtime.borrow_mut());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bridge_msg(seq: u64, kind: RawBridgeMessage) -> RawBridgeEnvelope {
        RawBridgeEnvelope {
            token: "test-token".to_string(),
            seq,
            kind,
        }
    }

    #[test]
    fn bundled_player_html_contains_required_controls_and_bridge() {
        assert!(BUNDLED_PLAYER_HTML_FALLBACK.contains("https://www.youtube.com/iframe_api"));
        assert!(BUNDLED_PLAYER_HTML_FALLBACK.contains("ytRustPlayer"));
        assert!(BUNDLED_PLAYER_HTML_FALLBACK.contains("fs: 0"));
        assert!(BUNDLED_PLAYER_HTML_FALLBACK.contains("controls: 1"));
        assert!(BUNDLED_PLAYER_HTML_FALLBACK.contains("min-width: 200px"));
        assert!(BUNDLED_PLAYER_HTML_FALLBACK.contains("min-height: 200px"));
    }

    #[test]
    fn bundle_id_derives_https_identity_and_rejects_invalid_hosts() {
        let id = EmbedIdentity::from_bundle_id("com.AndrewVong.YT-Rust", IdentitySource::MainBundle)
            .expect("valid bundle id");
        assert_eq!(id.host, "com.andrewvong.yt-rust");
        assert_eq!(id.origin, "https://com.andrewvong.yt-rust");
        assert_eq!(id.base_url, "https://com.andrewvong.yt-rust/");
        assert_eq!(id.source, IdentitySource::MainBundle);

        assert!(EmbedIdentity::from_bundle_id("", IdentitySource::MainBundle).is_err());
        assert!(
            EmbedIdentity::from_bundle_id("https://evil.com", IdentitySource::MainBundle).is_err()
        );
        assert!(EmbedIdentity::from_bundle_id("bad..host", IdentitySource::MainBundle).is_err());
        assert!(
            EmbedIdentity::from_bundle_id("has space.app", IdentitySource::MainBundle).is_err()
        );
    }

    #[test]
    fn official_embed_sizing_and_16_9_letterbox_math() {
        assert_eq!(letterbox_16_9_rect(360.0, 202.5), (0.0, 0.0, 360.0, 202.5));
        let (x, y, w, h) = letterbox_16_9_rect(400.0, 300.0);
        assert_eq!(x, 0.0);
        assert!((y - 37.5).abs() < 1e-6);
        assert_eq!(w, 400.0);
        assert!((h - 225.0).abs() < 1e-6);
        assert!(meets_official_embed_minimum(w, h));
        assert!(meets_official_embed_minimum(360.0, 202.5));
        assert!(!meets_official_embed_minimum(199.9, 200.0));
        assert!(!meets_official_embed_minimum(200.0, 199.9));
        assert!(!meets_official_embed_minimum(f64::NAN, 200.0));
    }

    #[test]
    fn trusted_bridge_source_rejects_subframes_foreign_origins_and_bad_tokens() {
        let host = "com.example.yt-rust";
        let token = "secret123";
        assert!(verify_bridge_source(
            true,
            "https",
            "com.example.yt-rust",
            0,
            Some("https://com.example.yt-rust/"),
            host,
            token,
            token
        ));
        // Subframe (e.g. youtube.com iframe) is rejected even if token leaked.
        assert!(!verify_bridge_source(
            false,
            "https",
            "com.example.yt-rust",
            0,
            Some("https://com.example.yt-rust/"),
            host,
            token,
            token
        ));
        // Wrong origin host/scheme/port rejected.
        assert!(!verify_bridge_source(
            true,
            "https",
            "www.youtube.com",
            0,
            Some("https://www.youtube.com/embed/abc"),
            host,
            token,
            token
        ));
        assert!(!verify_bridge_source(
            true,
            "http",
            host,
            0,
            Some("https://com.example.yt-rust/"),
            host,
            token,
            token
        ));
        assert!(!verify_bridge_source(
            true,
            "https",
            host,
            8443,
            Some("https://com.example.yt-rust/"),
            host,
            token,
            token
        ));
        // Missing or wrong token rejected.
        assert!(!verify_bridge_source(
            true,
            "https",
            host,
            0,
            Some("https://com.example.yt-rust/"),
            host,
            "wrong",
            token
        ));
    }

    #[test]
    fn navigation_policy_locks_main_frame_and_blocks_popups() {
        let host = "com.example.yt-rust";
        assert_eq!(
            decide_navigation_policy(true, true, Some("https://com.example.yt-rust/"), host),
            NavigationDecision::Allow
        );
        assert_eq!(
            decide_navigation_policy(true, true, Some("about:blank"), host),
            NavigationDecision::Allow
        );
        assert_eq!(
            decide_navigation_policy(true, true, Some("https://www.youtube.com/watch?v=1"), host),
            NavigationDecision::CancelExternal("https://www.youtube.com/watch?v=1".to_string())
        );
        assert_eq!(
            decide_navigation_policy(false, false, Some("https://www.youtube.com/watch?v=1"), host),
            NavigationDecision::CancelExternal("https://www.youtube.com/watch?v=1".to_string())
        );
        assert_eq!(
            decide_navigation_policy(true, false, Some("https://www.youtube.com/embed/xyz"), host),
            NavigationDecision::Allow
        );
        assert_eq!(
            decide_navigation_policy(true, false, Some("file:///etc/passwd"), host),
            NavigationDecision::Cancel
        );
    }

    #[test]
    fn lazy_init_coalesces_pending_commands_and_respects_generation_ordering() {
        let mut core = PlayerCore::new(0.8);
        assert_eq!(core.snapshot().lifecycle, LifecycleState::Uninitialized);
        assert!(!core.snapshot().web_view_created);

        // First load triggers lazy init.
        let (ev1, act1) = core.accept_command(PlayerCommand::Load {
            generation: PlayerGeneration(1),
            video_id: VideoId("vid1".to_string()),
            start_seconds: 0.0,
            autoplay: true,
        });
        assert!(ev1.is_empty());
        assert_eq!(act1, vec![RuntimeAction::EnsureWebView]);
        assert_eq!(core.snapshot().lifecycle, LifecycleState::Initializing);

        // Rapid Next to generation 2 before WebKit becomes ready replaces pending load.
        let (_, act2) = core.accept_command(PlayerCommand::Load {
            generation: PlayerGeneration(2),
            video_id: VideoId("vid2".to_string()),
            start_seconds: 5.0,
            autoplay: true,
        });
        assert!(act2.is_empty());

        // Seek and volume update on generation 2 before Ready.
        core.accept_command(PlayerCommand::Seek {
            generation: PlayerGeneration(2),
            seconds: 12.5,
        });
        core.accept_command(PlayerCommand::SetVolume { volume: 0.35 });

        // Stale command for generation 1 is ignored.
        let (_, stale_act) = core.accept_command(PlayerCommand::Pause {
            generation: PlayerGeneration(1),
        });
        assert!(stale_act.is_empty());

        // WebView created + PlayerReady flushes volume and only generation 2 load!
        core.mark_web_view_created();
        let (ready_ev, ready_act) = core.on_bridge_envelope(bridge_msg(1, RawBridgeMessage::PlayerReady));
        assert_eq!(ready_ev, vec![PlayerEvent::Ready]);
        assert_eq!(
            ready_act,
            vec![
                RuntimeAction::EvalJs(JsCommand::SetVolume { volume: 0.35 }),
                RuntimeAction::EvalJs(JsCommand::Load {
                    generation: 2,
                    video_id: "vid2".to_string(),
                    start_seconds: 12.5,
                    autoplay: true,
                }),
            ]
        );
    }

    #[test]
    fn stale_events_and_duplicate_end_events_are_dropped() {
        let mut core = PlayerCore::new(1.0);
        core.accept_command(PlayerCommand::Load {
            generation: PlayerGeneration(10),
            video_id: VideoId("trackA".to_string()),
            start_seconds: 0.0,
            autoplay: true,
        });
        core.mark_web_view_created();
        core.on_bridge_envelope(bridge_msg(1, RawBridgeMessage::PlayerReady));

        // Stale event from gen 9 or wrong videoId is dropped.
        let (ev_stale_gen, _) = core.on_bridge_envelope(bridge_msg(
            2,
            RawBridgeMessage::StateChange {
                generation: 9,
                video_id: "trackA".to_string(),
                state: 0,
                current_time: 100.0,
                duration: 100.0,
                volume: None,
                muted: None,
            },
        ));
        assert!(ev_stale_gen.is_empty());

        let (ev_stale_vid, _) = core.on_bridge_envelope(bridge_msg(
            3,
            RawBridgeMessage::StateChange {
                generation: 10,
                video_id: "otherTrack".to_string(),
                state: 0,
                current_time: 100.0,
                duration: 100.0,
                volume: None,
                muted: None,
            },
        ));
        assert!(ev_stale_vid.is_empty());

        // Out-of-order bridge seq <= 3 is dropped.
        let (ev_old_seq, _) = core.on_bridge_envelope(bridge_msg(
            2,
            RawBridgeMessage::StateChange {
                generation: 10,
                video_id: "trackA".to_string(),
                state: 1,
                current_time: 1.0,
                duration: 100.0,
                volume: None,
                muted: None,
            },
        ));
        assert!(ev_old_seq.is_empty());

        // Valid Playing -> Ended emits Ended once.
        let (ev_play, _) = core.on_bridge_envelope(bridge_msg(
            4,
            RawBridgeMessage::StateChange {
                generation: 10,
                video_id: "trackA".to_string(),
                state: 1,
                current_time: 10.0,
                duration: 100.0,
                volume: Some(0.9),
                muted: Some(false),
            },
        ));
        assert_eq!(ev_play.len(), 1);

        let (ev_end_1, _) = core.on_bridge_envelope(bridge_msg(
            5,
            RawBridgeMessage::StateChange {
                generation: 10,
                video_id: "trackA".to_string(),
                state: 0,
                current_time: 100.0,
                duration: 100.0,
                volume: None,
                muted: None,
            },
        ));
        assert_eq!(ev_end_1.len(), 2);
        assert!(matches!(ev_end_1[1], PlayerEvent::Ended { .. }));

        // Second Ended for the same generation is deduplicated.
        let (ev_end_2, _) = core.on_bridge_envelope(bridge_msg(
            6,
            RawBridgeMessage::StateChange {
                generation: 10,
                video_id: "trackA".to_string(),
                state: 0,
                current_time: 100.0,
                duration: 100.0,
                volume: None,
                muted: None,
            },
        ));
        assert!(ev_end_2.is_empty());
    }

    #[test]
    fn visibility_hide_pauses_and_restore_never_auto_resumes() {
        let mut core = PlayerCore::new(1.0);
        core.accept_command(PlayerCommand::Load {
            generation: PlayerGeneration(1),
            video_id: VideoId("vid1".to_string()),
            start_seconds: 0.0,
            autoplay: true,
        });
        core.mark_web_view_created();
        core.on_bridge_envelope(bridge_msg(1, RawBridgeMessage::PlayerReady));
        core.on_bridge_envelope(bridge_msg(
            2,
            RawBridgeMessage::StateChange {
                generation: 1,
                video_id: "vid1".to_string(),
                state: 1,
                current_time: 23.4,
                duration: 180.0,
                volume: None,
                muted: None,
            },
        ));

        // Minimize / hide pauses playback immediately.
        let (hide_ev, hide_act) =
            core.on_visibility_changed(false, Some(VisibilityPauseReason::WindowMiniaturized));
        assert_eq!(
            hide_ev,
            vec![PlayerEvent::PausedForVisibility {
                generation: PlayerGeneration(1),
                video_id: VideoId("vid1".to_string()),
                reason: VisibilityPauseReason::WindowMiniaturized,
            }]
        );
        assert_eq!(
            hide_act,
            vec![
                RuntimeAction::EvalJs(JsCommand::Pause { generation: 1 }),
                RuntimeAction::PauseNativeMedia,
            ]
        );
        assert_eq!(core.snapshot().observed_state, ObservedPlaybackState::Paused);

        // Restoring visibility does NOT resume playback.
        let (show_ev, show_act) = core.on_visibility_changed(true, None);
        assert!(show_ev.is_empty());
        assert!(show_act.is_empty());
        assert_eq!(core.snapshot().observed_state, ObservedPlaybackState::Paused);

        // Async Playing arriving while hidden is immediately re-paused.
        core.on_visibility_changed(false, Some(VisibilityPauseReason::ViewHidden));
        let (race_ev, race_act) = core.on_bridge_envelope(bridge_msg(
            3,
            RawBridgeMessage::StateChange {
                generation: 1,
                video_id: "vid1".to_string(),
                state: 1,
                current_time: 24.0,
                duration: 180.0,
                volume: None,
                muted: None,
            },
        ));
        assert!(matches!(
            race_ev.as_slice(),
            [PlayerEvent::PausedForVisibility { .. }]
        ));
        assert_eq!(
            race_act,
            vec![
                RuntimeAction::EvalJs(JsCommand::Pause { generation: 1 }),
                RuntimeAction::PauseNativeMedia,
            ]
        );
    }

    #[test]
    fn blocked_embed_errors_and_webkit_termination_recovery_cue_at_floored_position() {
        let mut core = PlayerCore::new(0.6);
        core.accept_command(PlayerCommand::Load {
            generation: PlayerGeneration(3),
            video_id: VideoId("blockedVid".to_string()),
            start_seconds: 0.0,
            autoplay: true,
        });
        core.mark_web_view_created();
        core.on_bridge_envelope(bridge_msg(1, RawBridgeMessage::PlayerReady));

        let (err_ev, _) = core.on_bridge_envelope(bridge_msg(
            2,
            RawBridgeMessage::Error {
                generation: Some(3),
                video_id: Some("blockedVid".to_string()),
                code: 150,
                detail: "Owner disallowed embed".to_string(),
            },
        ));
        assert_eq!(err_ev.len(), 1);
        match &err_ev[0] {
            PlayerEvent::Error {
                generation,
                video_id,
                error,
            } => {
                assert_eq!(*generation, Some(PlayerGeneration(3)));
                assert_eq!(*video_id, Some(VideoId("blockedVid".to_string())));
                assert!(error.is_embed_blocked());
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // Load a playable track and advance to 47.89s, then simulate WebContent termination.
        core.accept_command(PlayerCommand::Load {
            generation: PlayerGeneration(4),
            video_id: VideoId("okVid".to_string()),
            start_seconds: 0.0,
            autoplay: true,
        });
        core.on_bridge_envelope(bridge_msg(
            3,
            RawBridgeMessage::Progress {
                generation: 4,
                video_id: "okVid".to_string(),
                current_time: 47.89,
                duration: 210.0,
                volume: None,
                muted: None,
            },
        ));

        let t0 = Instant::now();
        let (term_ev, term_act) = core.on_web_content_terminated(t0);
        assert_eq!(
            term_ev,
            vec![PlayerEvent::WebContentProcessTerminated {
                generation: Some(PlayerGeneration(4)),
                video_id: Some(VideoId("okVid".to_string())),
                last_position_secs: 47.0,
            }]
        );
        assert_eq!(term_act, vec![RuntimeAction::RecreateWebView]);
        assert_eq!(core.snapshot().lifecycle, LifecycleState::Recovering);

        // Fresh WebView starts at seq 1; cues at floored 47.0s with autoplay: false and preserves 0.6 volume.
        core.mark_web_view_created();
        let (rec_ev, rec_act) = core.on_bridge_envelope(bridge_msg(1, RawBridgeMessage::PlayerReady));
        assert_eq!(
            rec_ev,
            vec![
                PlayerEvent::Ready,
                PlayerEvent::Recovered {
                    generation: Some(PlayerGeneration(4)),
                    video_id: Some(VideoId("okVid".to_string())),
                    cued_at_secs: 47.0,
                },
            ]
        );
        assert_eq!(
            rec_act,
            vec![
                RuntimeAction::EvalJs(JsCommand::SetVolume { volume: 0.6 }),
                RuntimeAction::EvalJs(JsCommand::Load {
                    generation: 4,
                    video_id: "okVid".to_string(),
                    start_seconds: 47.0,
                    autoplay: false,
                }),
            ]
        );
    }

    #[test]
    fn repeated_web_content_crashes_trip_loop_breaker() {
        let mut core = PlayerCore::new(1.0);
        core.accept_command(PlayerCommand::Load {
            generation: PlayerGeneration(1),
            video_id: VideoId("vid".to_string()),
            start_seconds: 0.0,
            autoplay: true,
        });
        let base = Instant::now();
        for i in 0..3 {
            let (ev, act) = core.on_web_content_terminated(base + Duration::from_millis(i * 100));
            assert_eq!(act, vec![RuntimeAction::RecreateWebView]);
            assert_eq!(ev.len(), 1);
        }
        // 4th termination within 5s stops recreating and surfaces fatal error.
        let (ev, act) = core.on_web_content_terminated(base + Duration::from_millis(300));
        assert!(act.is_empty());
        assert_eq!(core.snapshot().lifecycle, LifecycleState::Failed);
        assert!(matches!(
            ev.as_slice(),
            [
                PlayerEvent::WebContentProcessTerminated { .. },
                PlayerEvent::Error {
                    error: PlayerError::WebContentTerminated,
                    ..
                }
            ]
        ));
    }

    #[test]
    fn api_load_failure_retries_on_subsequent_load() {
        let mut core = PlayerCore::new(1.0);
        core.accept_command(PlayerCommand::Load {
            generation: PlayerGeneration(1),
            video_id: VideoId("v1".to_string()),
            start_seconds: 0.0,
            autoplay: true,
        });
        core.mark_web_view_created();
        core.on_bridge_envelope(bridge_msg(1, RawBridgeMessage::BridgeReady));
        let (err_ev, _) = core.on_bridge_envelope(bridge_msg(
            2,
            RawBridgeMessage::ApiError {
                generation: Some(1),
                video_id: Some("v1".to_string()),
                detail: "offline".to_string(),
            },
        ));
        assert!(matches!(
            err_ev.as_slice(),
            [PlayerEvent::Error {
                error: PlayerError::ApiLoadFailed { .. },
                ..
            }]
        ));

        let (_, retry_act) = core.accept_command(PlayerCommand::Load {
            generation: PlayerGeneration(2),
            video_id: VideoId("v2".to_string()),
            start_seconds: 0.0,
            autoplay: true,
        });
        assert_eq!(retry_act, vec![RuntimeAction::EvalJs(JsCommand::RetryApi)]);
    }

    #[test]
    fn seek_clamps_to_duration_volume_persists_and_stop_clears_active_video() {
        let mut core = PlayerCore::new(0.5);
        core.accept_command(PlayerCommand::Load {
            generation: PlayerGeneration(1),
            video_id: VideoId("v1".to_string()),
            start_seconds: 0.0,
            autoplay: true,
        });
        core.mark_web_view_created();
        core.on_bridge_envelope(bridge_msg(1, RawBridgeMessage::PlayerReady));
        core.on_bridge_envelope(bridge_msg(
            2,
            RawBridgeMessage::StateChange {
                generation: 1,
                video_id: "v1".to_string(),
                state: 1,
                current_time: 10.0,
                duration: 120.0,
                volume: Some(0.5),
                muted: Some(false),
            },
        ));

        let (_, seek_act) = core.accept_command(PlayerCommand::Seek {
            generation: PlayerGeneration(1),
            seconds: 999.0,
        });
        assert_eq!(
            seek_act,
            vec![RuntimeAction::EvalJs(JsCommand::Seek {
                generation: 1,
                seconds: 120.0,
            })]
        );
        assert_eq!(core.snapshot().current_time_secs, 120.0);

        let (_, vol_act) = core.accept_command(PlayerCommand::SetVolume { volume: 1.5 });
        assert_eq!(
            vol_act,
            vec![RuntimeAction::EvalJs(JsCommand::SetVolume { volume: 1.0 })]
        );
        assert_eq!(core.snapshot().volume, 1.0);

        let (_, stop_act) = core.accept_command(PlayerCommand::Stop {
            generation: PlayerGeneration(2),
        });
        assert_eq!(
            stop_act,
            vec![RuntimeAction::EvalJs(JsCommand::Stop { generation: 2 })]
        );
        assert_eq!(core.snapshot().active_video_id, None);
        assert_eq!(core.snapshot().active_generation, Some(PlayerGeneration(2)));
    }

    #[test]
    fn bridge_json_round_trip_matches_player_html_schema() {
        let json = r#"{
            "token": "abc",
            "seq": 4,
            "type": "stateChange",
            "generation": 7,
            "videoId": "dQw4w9WgXcQ",
            "state": 3,
            "currentTime": 12.25,
            "duration": 212.0,
            "volume": 0.75,
            "muted": false
        }"#;
        let parsed: RawBridgeEnvelope = serde_json::from_str(json).expect("valid bridge json");
        assert_eq!(parsed.token, "abc");
        assert_eq!(parsed.seq, 4);
        assert!(matches!(
            parsed.kind,
            RawBridgeMessage::StateChange {
                generation: 7,
                state: 3,
                ..
            }
        ));

        let fallback = EmbedIdentity::resolve_main_bundle(None).expect("fallback identity");
        assert_eq!(fallback.source, IdentitySource::UnbundledFallback);
        let explicit =
            EmbedIdentity::resolve_main_bundle(Some("com.example.yt-rust")).expect("explicit");
        assert_eq!(explicit.source, IdentitySource::ExplicitOverride);
        assert_eq!(explicit.base_url, "https://com.example.yt-rust/");
    }
}
