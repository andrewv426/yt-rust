use std::collections::VecDeque;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use reqwest::Client;
use rodio::{OutputStream, OutputStreamHandle, Sink, Source};

use super::decoder::TrackDecoder;
use super::resolver::StreamResolver;
use super::stream::{BufferedHttpStream, StreamCancel};
use super::{
    ObservedPlaybackState, PlayerCommand, PlayerError, PlayerEvent, PlayerGeneration,
    ResolvedStream,
};

const TICK: Duration = Duration::from_millis(250);
// decoded pcm kept ahead of the output callback; network blocks are buffered separately
const BUFFER_SECS: usize = 4;
const CHUNK_SAMPLES: usize = 2_048;

pub type EventSink = Arc<dyn Fn(PlayerEvent) + Send + Sync>;

enum EngineMsg {
    Command(PlayerCommand),
    Resolved {
        generation: PlayerGeneration,
        result: Result<ResolvedStream, String>,
    },
    DecoderReady {
        generation: PlayerGeneration,
        source: PcmSource,
    },
    DecoderFailed {
        generation: PlayerGeneration,
        detail: String,
    },
    WarmUp,
    Shutdown,
}

/// native audio player behind the PlayerCommand / PlayerEvent contract.
/// one engine thread owns the output device; every load gets its own decoder thread.
pub struct AudioPlayer {
    tx: mpsc::Sender<EngineMsg>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl AudioPlayer {
    pub fn new(resolver: Arc<StreamResolver>, http: Client, on_event: EventSink) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("yt-rust-audio-net")
            .enable_all()
            .build()
            .map_err(|e| format!("audio runtime: {e}"))?;
        let (tx, rx) = mpsc::channel();
        let engine_tx = tx.clone();
        let thread = thread::Builder::new()
            .name("yt-rust-audio".into())
            .spawn(move || {
                Engine {
                    rt,
                    resolver,
                    http,
                    on_event,
                    tx: engine_tx,
                    output: None,
                    volume: 1.0,
                    track: None,
                }
                .run(rx)
            })
            .map_err(|e| format!("audio thread: {e}"))?;
        Ok(Self {
            tx,
            thread: Mutex::new(Some(thread)),
        })
    }

    pub fn send(&self, command: PlayerCommand) {
        let _ = self.tx.send(EngineMsg::Command(command));
    }

    /// fetch and preprocess youtube's player script ahead of the first signed-in song
    pub fn warm_up(&self) {
        let _ = self.tx.send(EngineMsg::WarmUp);
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(EngineMsg::Shutdown);
        if let Some(handle) = self.thread.lock().expect("audio thread lock poisoned").take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Engine {
    rt: tokio::runtime::Runtime,
    resolver: Arc<StreamResolver>,
    http: Client,
    on_event: EventSink,
    tx: mpsc::Sender<EngineMsg>,
    output: Option<(OutputStream, OutputStreamHandle)>,
    volume: f64,
    track: Option<Track>,
}

struct Track {
    generation: PlayerGeneration,
    shared: Arc<PcmShared>,
    want_playing: bool,
    gain: f64,
    duration_secs: f64,
    sink: Option<Sink>,
    cancel: Option<StreamCancel>,
    reported: Option<ObservedPlaybackState>,
    last_position: f64,
    done: bool,
}

impl Drop for Track {
    fn drop(&mut self) {
        self.shared.stop();
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        if let Some(sink) = &self.sink {
            sink.stop();
        }
    }
}

impl Engine {
    fn run(mut self, rx: mpsc::Receiver<EngineMsg>) {
        self.handle(EngineMsg::WarmUp);
        loop {
            match rx.recv_timeout(TICK) {
                Ok(EngineMsg::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.tick();
        }
        self.track = None;
    }

    fn emit(&self, event: PlayerEvent) {
        (self.on_event)(event);
    }

    fn handle(&mut self, msg: EngineMsg) {
        match msg {
            EngineMsg::Command(cmd) => self.command(cmd),
            EngineMsg::Resolved { generation, result } => self.on_resolved(generation, result),
            EngineMsg::DecoderReady { generation, source } => self.on_decoder_ready(generation, source),
            EngineMsg::DecoderFailed { generation, detail } => {
                if self.is_current(generation) {
                    self.fail(PlayerError::Playback { detail });
                }
            }
            EngineMsg::WarmUp => {
                let resolver = Arc::clone(&self.resolver);
                self.rt.spawn(async move { resolver.warm_up().await });
            }
            EngineMsg::Shutdown => {}
        }
    }

    fn is_current(&self, generation: PlayerGeneration) -> bool {
        self.track.as_ref().is_some_and(|t| t.generation == generation && !t.done)
    }

    fn command(&mut self, cmd: PlayerCommand) {
        match cmd {
            PlayerCommand::Load {
                generation,
                video_id,
                start_seconds,
                autoplay,
            } => {
                let shared = Arc::new(PcmShared::new(start_seconds.max(0.0)));
                self.track = Some(Track {
                    generation,
                    shared,
                    want_playing: autoplay,
                    gain: 1.0,
                    duration_secs: 0.0,
                    sink: None,
                    cancel: None,
                    reported: None,
                    last_position: -1.0,
                    done: false,
                });
                let resolver = Arc::clone(&self.resolver);
                let tx = self.tx.clone();
                self.rt.spawn(async move {
                    let result = resolver.resolve(&video_id).await;
                    let _ = tx.send(EngineMsg::Resolved { generation, result });
                });
            }
            PlayerCommand::Play { generation } | PlayerCommand::Pause { generation } => {
                let play = matches!(cmd, PlayerCommand::Play { .. });
                if let Some(track) = self.track.as_mut().filter(|t| t.generation == generation) {
                    track.want_playing = play;
                    if let Some(sink) = &track.sink {
                        if play {
                            sink.play();
                        } else {
                            sink.pause();
                        }
                    }
                }
            }
            PlayerCommand::Seek { generation, seconds } => {
                if let Some(track) = self.track.as_mut().filter(|t| t.generation == generation) {
                    track.shared.request_seek(seconds.max(0.0));
                    track.done = false;
                    // rodio drops a source once it ends, so seeking back from the end needs a new one
                    if let Some(sink) = track.sink.as_ref().filter(|s| s.empty()) {
                        let (rate, channels) = track.shared.format();
                        sink.append(PcmSource::new(Arc::clone(&track.shared), rate, channels));
                    }
                }
            }
            PlayerCommand::SetVolume { volume } => {
                self.volume = volume.clamp(0.0, 1.0);
                if let Some(track) = &self.track {
                    if let Some(sink) = &track.sink {
                        sink.set_volume((self.volume * track.gain) as f32);
                    }
                }
            }
            PlayerCommand::Stop { generation } => {
                if self.track.as_ref().is_some_and(|t| t.generation == generation) {
                    self.track = None;
                }
            }
        }
    }

    fn on_resolved(&mut self, generation: PlayerGeneration, result: Result<ResolvedStream, String>) {
        if !self.is_current(generation) {
            return;
        }
        let resolved = match result {
            Ok(r) => r,
            Err(reason) => return self.fail(PlayerError::Unplayable { reason }),
        };
        self.emit(PlayerEvent::StreamResolved {
            generation,
            quality: resolved.quality.clone(),
        });

        let stream = BufferedHttpStream::open(
            self.rt.handle(),
            self.http.clone(),
            resolved.url,
            resolved.content_length,
            resolved.user_agent,
        );
        let track = self.track.as_mut().expect("checked current");
        track.gain = normalization_gain(resolved.loudness_db);
        track.duration_secs = resolved.duration_ms as f64 / 1000.0;
        track.cancel = Some(stream.cancel_handle());

        let shared = Arc::clone(&track.shared);
        let codec = resolved.quality.codec;
        let tx = self.tx.clone();
        let spawned = thread::Builder::new()
            .name("yt-rust-decode".into())
            .spawn(move || match TrackDecoder::open(Box::new(stream), codec) {
                Ok(decoder) => {
                    let source = PcmSource::new(Arc::clone(&shared), decoder.sample_rate(), decoder.channels());
                    let _ = tx.send(EngineMsg::DecoderReady { generation, source });
                    decode_loop(decoder, &shared);
                }
                Err(detail) => {
                    let _ = tx.send(EngineMsg::DecoderFailed { generation, detail });
                }
            });
        if let Err(e) = spawned {
            self.fail(PlayerError::Playback {
                detail: format!("decoder thread: {e}"),
            });
        }
    }

    fn on_decoder_ready(&mut self, generation: PlayerGeneration, source: PcmSource) {
        if !self.is_current(generation) {
            return;
        }
        if self.output.is_none() {
            match OutputStream::try_default() {
                Ok(out) => self.output = Some(out),
                Err(e) => {
                    return self.fail(PlayerError::Output {
                        detail: format!("no audio output device: {e}"),
                    });
                }
            }
        }
        let handle = &self.output.as_ref().expect("opened above").1;
        let sink = match Sink::try_new(handle) {
            Ok(s) => s,
            Err(e) => {
                // the device may have gone away; reopen it on the next load
                self.output = None;
                return self.fail(PlayerError::Output {
                    detail: format!("start audio output: {e}"),
                });
            }
        };
        let track = self.track.as_mut().expect("checked current");
        sink.set_volume((self.volume * track.gain) as f32);
        if !track.want_playing {
            sink.pause();
        }
        sink.append(source);
        track.sink = Some(sink);
    }

    fn fail(&mut self, error: PlayerError) {
        if let Some(track) = self.track.as_mut() {
            track.done = true;
            let generation = track.generation;
            self.track = None;
            self.emit(PlayerEvent::Error { generation, error });
        }
    }

    fn tick(&mut self) {
        let Some(track) = self.track.as_mut() else { return };
        if track.done {
            return;
        }
        let generation = track.generation;
        let snap = track.shared.snapshot();

        if let Some(detail) = snap.error.filter(|_| snap.drained) {
            return self.fail(PlayerError::Playback { detail });
        }
        if snap.finished {
            track.done = true;
            let duration = track.duration_secs.max(snap.position_secs);
            self.emit(PlayerEvent::Progress {
                generation,
                position_secs: duration,
                duration_secs: duration,
            });
            self.emit(PlayerEvent::Ended { generation });
            return;
        }

        let state = if !track.want_playing {
            ObservedPlaybackState::Paused
        } else if track.sink.is_none() || snap.starving {
            ObservedPlaybackState::Buffering
        } else {
            ObservedPlaybackState::Playing
        };
        let mut events = Vec::new();
        if track.reported != Some(state) {
            track.reported = Some(state);
            events.push(PlayerEvent::StateChanged { generation, state });
        }
        if (snap.position_secs - track.last_position).abs() > 0.05 {
            track.last_position = snap.position_secs;
            events.push(PlayerEvent::Progress {
                generation,
                position_secs: snap.position_secs,
                duration_secs: track.duration_secs,
            });
        }
        for e in events {
            self.emit(e);
        }
    }
}

/// youtube only turns loud masters down toward its target, it never boosts quiet ones
pub fn normalization_gain(loudness_db: Option<f32>) -> f64 {
    match loudness_db {
        Some(db) if db > 0.0 => 10f64.powf(-f64::from(db) / 20.0),
        _ => 1.0,
    }
}

struct PcmState {
    buf: VecDeque<f32>,
    seek_to: Option<f64>,
    /// stream time of the first sample after the latest seek
    base_secs: f64,
    consumed_samples: u64,
    rate: u32,
    channels: u16,
    decoder_done: bool,
    error: Option<String>,
    stop: bool,
    starving: bool,
    finished: bool,
}

struct PcmShared {
    state: Mutex<PcmState>,
    wake: Condvar,
}

struct PcmSnapshot {
    position_secs: f64,
    starving: bool,
    finished: bool,
    drained: bool,
    error: Option<String>,
}

impl PcmShared {
    fn new(start_secs: f64) -> Self {
        Self {
            state: Mutex::new(PcmState {
                buf: VecDeque::new(),
                seek_to: (start_secs > 0.0).then_some(start_secs),
                base_secs: start_secs,
                consumed_samples: 0,
                rate: 48_000,
                channels: 2,
                decoder_done: false,
                error: None,
                stop: false,
                starving: true,
                finished: false,
            }),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PcmState> {
        self.state.lock().expect("pcm state lock poisoned")
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.wake.notify_all();
    }

    fn request_seek(&self, secs: f64) {
        let mut s = self.lock();
        s.buf.clear();
        s.seek_to = Some(secs);
        s.base_secs = secs;
        s.consumed_samples = 0;
        s.decoder_done = false;
        s.finished = false;
        s.error = None;
        drop(s);
        self.wake.notify_all();
    }

    fn format(&self) -> (u32, u16) {
        let s = self.lock();
        (s.rate, s.channels)
    }

    fn snapshot(&self) -> PcmSnapshot {
        let s = self.lock();
        let frames = s.consumed_samples / u64::from(s.channels.max(1));
        PcmSnapshot {
            position_secs: s.base_secs + frames as f64 / f64::from(s.rate.max(1)),
            starving: s.starving,
            finished: s.finished,
            drained: s.buf.is_empty(),
            error: s.error.clone(),
        }
    }
}

fn decode_loop(mut decoder: TrackDecoder, shared: &PcmShared) {
    let cap = BUFFER_SECS * decoder.sample_rate() as usize * decoder.channels() as usize;
    {
        let mut s = shared.lock();
        s.rate = decoder.sample_rate();
        s.channels = decoder.channels();
    }
    loop {
        let mut s = shared.lock();
        loop {
            if s.stop {
                return;
            }
            if let Some(target) = s.seek_to {
                drop(s);
                let landed = decoder.seek(target);
                s = shared.lock();
                // a newer seek arrived while this one ran; go around and honor it instead
                if s.seek_to != Some(target) {
                    continue;
                }
                s.seek_to = None;
                match landed {
                    Ok(actual) => {
                        s.buf.clear();
                        s.base_secs = actual;
                        s.consumed_samples = 0;
                    }
                    Err(e) => eprintln!("yt-rust: seek failed: {e}"),
                }
                continue;
            }
            if s.decoder_done || s.buf.len() >= cap {
                s = shared.wake.wait(s).expect("pcm wake poisoned");
                continue;
            }
            break;
        }
        drop(s);

        let chunk = decoder.next_chunk();
        let mut s = shared.lock();
        if s.seek_to.is_some() {
            continue;
        }
        match chunk {
            Ok(Some(samples)) => s.buf.extend(samples.iter().copied()),
            Ok(None) => s.decoder_done = true,
            Err(e) => {
                s.error = Some(e);
                s.decoder_done = true;
            }
        }
    }
}

/// rodio pulls this from the output callback, so it never blocks: an empty buffer plays silence
pub struct PcmSource {
    shared: Arc<PcmShared>,
    rate: u32,
    channels: u16,
    local: Vec<f32>,
    pos: usize,
    ended: bool,
}

impl PcmSource {
    fn new(shared: Arc<PcmShared>, rate: u32, channels: u16) -> Self {
        Self {
            shared,
            rate,
            channels,
            local: Vec::with_capacity(CHUNK_SAMPLES),
            pos: 0,
            ended: false,
        }
    }

    fn refill(&mut self) {
        self.local.clear();
        self.pos = 0;
        let ch = self.channels.max(1) as usize;
        let mut s = self.shared.lock();
        let take = (s.buf.len().min(CHUNK_SAMPLES) / ch) * ch;
        if take > 0 {
            self.local.extend(s.buf.drain(..take));
            s.consumed_samples += take as u64;
            s.starving = false;
        } else if s.decoder_done && s.seek_to.is_none() && s.error.is_none() {
            s.finished = true;
            self.ended = true;
        } else {
            s.starving = true;
            // one silent frame keeps the channel interleave aligned
            self.local.resize(ch, 0.0);
        }
        drop(s);
        self.shared.wake.notify_all();
    }
}

impl Iterator for PcmSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.pos >= self.local.len() {
            if self.ended {
                return None;
            }
            self.refill();
            if self.ended {
                return None;
            }
        }
        let sample = self.local[self.pos];
        self.pos += 1;
        Some(sample)
    }
}

impl Source for PcmSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loudness_normalization_only_attenuates() {
        assert_eq!(normalization_gain(None), 1.0);
        assert_eq!(normalization_gain(Some(-6.0)), 1.0);
        assert!((normalization_gain(Some(6.0)) - 0.501).abs() < 0.001);
    }

    #[test]
    fn source_plays_silence_while_starving_then_ends_after_decoder_finishes() {
        let shared = Arc::new(PcmShared::new(0.0));
        let mut src = PcmSource::new(Arc::clone(&shared), 48_000, 2);
        assert_eq!(src.next(), Some(0.0));
        assert_eq!(src.next(), Some(0.0));
        assert!(shared.snapshot().starving);

        {
            let mut s = shared.lock();
            s.buf.extend([0.5, -0.5, 0.25, -0.25]);
            s.decoder_done = true;
        }
        let played: Vec<f32> = src.by_ref().collect();
        assert_eq!(played, vec![0.5, -0.5, 0.25, -0.25]);
        let snap = shared.snapshot();
        assert!(snap.finished);
        assert!((snap.position_secs - 2.0 / 48_000.0).abs() < 1e-9);
    }

    #[test]
    fn seek_resets_position_and_cancels_end() {
        let shared = Arc::new(PcmShared::new(0.0));
        {
            let mut s = shared.lock();
            s.buf.extend([0.1; 8]);
            s.consumed_samples = 96_000;
            s.decoder_done = true;
            s.finished = true;
        }
        shared.request_seek(42.0);
        let snap = shared.snapshot();
        assert_eq!(snap.position_secs, 42.0);
        assert!(!snap.finished);
        assert!(snap.drained);
    }
}
