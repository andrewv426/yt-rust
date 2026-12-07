pub mod decoder;
pub mod engine;
pub mod jsc;
pub mod resolver;
pub mod session;
pub mod stream;

use crate::model::VideoId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioCodec {
    Opus,
    Aac,
}

impl AudioCodec {
    pub fn label(self) -> &'static str {
        match self {
            Self::Opus => "Opus",
            Self::Aac => "AAC",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamQuality {
    pub codec: AudioCodec,
    pub itag: u32,
    pub bitrate_kbps: u32,
    pub is_premium: bool,
}

impl StreamQuality {
    pub fn display_label(&self) -> String {
        let base = format!("{} · {} kbps", self.codec.label(), self.bitrate_kbps);
        if self.is_premium {
            format!("{base} · Premium")
        } else {
            base
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedStream {
    pub url: String,
    pub content_length: u64,
    pub duration_ms: u64,
    pub loudness_db: Option<f32>,
    pub quality: StreamQuality,
    pub user_agent: String,
}

/// load generation from the core reducer; tags every event so late callbacks get dropped
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct PlayerGeneration(pub u64);

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerCommand {
    Load {
        generation: PlayerGeneration,
        video_id: VideoId,
        start_seconds: f64,
        autoplay: bool,
    },
    Play { generation: PlayerGeneration },
    Pause { generation: PlayerGeneration },
    Seek {
        generation: PlayerGeneration,
        seconds: f64,
    },
    /// normalized [0, 1]; persists across loads
    SetVolume { volume: f64 },
    Stop { generation: PlayerGeneration },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObservedPlaybackState {
    Buffering,
    Playing,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerError {
    /// youtube refused every client for this video (private, removed, region locked, ...)
    Unplayable { reason: String },
    /// network or decode failure while streaming
    Playback { detail: String },
    /// no output device or the audio stream could not start
    Output { detail: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    StreamResolved {
        generation: PlayerGeneration,
        quality: StreamQuality,
    },
    StateChanged {
        generation: PlayerGeneration,
        state: ObservedPlaybackState,
    },
    Progress {
        generation: PlayerGeneration,
        position_secs: f64,
        duration_secs: f64,
    },
    /// emitted at most once per generation
    Ended { generation: PlayerGeneration },
    Error {
        generation: PlayerGeneration,
        error: PlayerError,
    },
}
