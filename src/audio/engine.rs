use std::collections::VecDeque;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use reqwest::Client;
use rodio::{OutputStream, OutputStreamHandle, Sink, Source};

use crate::model::VideoId;

use super::decoder::TrackDecoder;
use super::resolver::StreamResolver;
use super::stream::{BufferedHttpStream, EncodedPrefix, StreamCancel};
use super::{
    ObservedPlaybackState, PlayerCommand, PlayerError, PlayerEvent, PlayerGeneration,
    ResolvedStream,
};

const PRELOAD_TTL: Duration = Duration::from_secs(5 * 60);
const TICK: Duration = Duration::from_millis(250);
// decoded pcm kept ahead of the output callback; network blocks are buffered separately
const BUFFER_SECS: usize = 4;
const CHUNK_SAMPLES: usize = 2_048;

pub type EventSink = Arc<dyn Fn(PlayerEvent) + Send + Sync>;

enum EngineMsg {
    Command(PlayerCommand),
    Preload(Option<VideoId>),
    Resolved {
        generation: PlayerGeneration,
        result: Result<(ResolvedStream, Option<EncodedPrefix>), String>,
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
                    preload: None,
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

    pub fn preload(&self, video_id: Option<VideoId>) {
        let _ = self.tx.send(EngineMsg::Preload(video_id));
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
    preload: Option<Preload>,
}

struct Preload {
    video_id: VideoId,
    started: Instant,
    task: tokio::task::JoinHandle<Result<(ResolvedStream, EncodedPrefix), String>>,
}

async fn resolve_for_load(
    preload: Option<Preload>,
    resolve: impl Future<Output = Result<ResolvedStream, String>>,
) -> Result<(ResolvedStream, Option<EncodedPrefix>), String> {
    // Discard old signed URLs after a long pause.
    if let Some(mut preload) = preload.filter(|p| p.started.elapsed() < PRELOAD_TTL) {
        if let Ok(Ok((stream, prefix))) = (&mut preload.task).await {
            return Ok((stream, Some(prefix)));
        }
    }
    resolve.await.map(|stream| (stream, None))
}

impl Drop for Preload {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Track {
    video_id: VideoId,
    load_task: tokio::task::JoinHandle<()>,
    using_prefix: bool,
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
        self.load_task.abort();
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
            let next = if self.has_active_track() {
                rx.recv_timeout(TICK)
            } else {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match next {
                Ok(EngineMsg::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.tick();
        }
        self.track = None;
        self.preload = None;
    }

    fn emit(&self, event: PlayerEvent) {
        (self.on_event)(event);
    }

    fn handle(&mut self, msg: EngineMsg) {
        match msg {
            EngineMsg::Command(cmd) => self.command(cmd),
            EngineMsg::Preload(video_id) => self.set_preload(video_id),
            EngineMsg::Resolved { generation, result } => self.on_resolved(generation, result),
            EngineMsg::DecoderReady { generation, source } => self.on_decoder_ready(generation, source),
            EngineMsg::DecoderFailed { generation, detail } => {
                if self.is_current(generation) {
                    self.playback_failed(detail);
                }
            }
            EngineMsg::WarmUp => {
                let resolver = Arc::clone(&self.resolver);
                self.rt.spawn(async move { resolver.warm_up().await });
            }
            EngineMsg::Shutdown => {}
        }
    }

    fn has_active_track(&self) -> bool {
        self.track.as_ref().is_some_and(|t| !t.done)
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
                let preload = self.preload.take().filter(|p| p.video_id == video_id);
                self.load(generation, video_id, start_seconds, autoplay, preload);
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
                if self.track.as_ref().is_some_and(|t| t.generation <= generation) {
                    self.track = None;
                    self.preload = None;
                }
            }
        }
    }

    fn set_preload(&mut self, video_id: Option<VideoId>) {
        if self.preload.as_ref().map(|p| &p.video_id) == video_id.as_ref() {
            return;
        }
        self.preload = None;
        let Some(video_id) = video_id else { return };
        let resolver = Arc::clone(&self.resolver);
        let http = self.http.clone();
        let id = video_id.clone();
        let task = self.rt.spawn(async move {
            let resolved = resolver.resolve(&id).await?;
            let prefix = EncodedPrefix::fetch(&http, &resolved).await?;
            Ok((resolved, prefix))
        });
        self.preload = Some(Preload { video_id, started: Instant::now(), task });
    }

    fn load(
        &mut self,
        generation: PlayerGeneration,
        video_id: VideoId,
        start_seconds: f64,
        autoplay: bool,
        preload: Option<Preload>,
    ) {
        let resolver = Arc::clone(&self.resolver);
        let tx = self.tx.clone();
        let id = video_id.clone();
        let load_task = self.rt.spawn(async move {
            let result = resolve_for_load(preload, resolver.resolve(&id)).await;
            let _ = tx.send(EngineMsg::Resolved { generation, result });
        });
        self.track = Some(Track {
            video_id,
            load_task,
            using_prefix: false,
            generation,
            shared: Arc::new(PcmShared::new(start_seconds.max(0.0))),
            want_playing: autoplay,
            gain: 1.0,
            duration_secs: 0.0,
            sink: None,
            cancel: None,
            reported: None,
            last_position: -1.0,
            done: false,
        });
    }

    fn on_resolved(
        &mut self,
        generation: PlayerGeneration,
        result: Result<(ResolvedStream, Option<EncodedPrefix>), String>,
    ) {
        if !self.is_current(generation) {
            return;
        }
        let (resolved, prefix) = match result {
            Ok(r) => r,
            Err(reason) => return self.fail(PlayerError::Unplayable { reason }),
        };
        self.emit(PlayerEvent::StreamResolved {
            generation,
            quality: resolved.quality.clone(),
        });

        let using_prefix = prefix.is_some();
        let stream = BufferedHttpStream::open_with_prefix(
            self.rt.handle(),
            self.http.clone(),
            resolved.url,
            resolved.content_length,
            resolved.user_agent,
            prefix,
        );
        let track = self.track.as_mut().expect("checked current");
        track.using_prefix = using_prefix;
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

    fn playback_failed(&mut self, detail: String) {
        if let Some(track) = self.track.as_ref().filter(|t| t.using_prefix) {
            // The cached URL or prefix may no longer be playable. Resolve once from
            // scratch and retain the user's playback intent, seek position and generation.
            self.load(
                track.generation,
                track.video_id.clone(),
                track.shared.snapshot().position_secs,
                track.want_playing,
                None,
            );
        } else {
            self.fail(PlayerError::Playback { detail });
        }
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

        if let Some(detail) = snap.error.filter(|_| snap.drained && track.sink.is_some()) {
            return self.playback_failed(detail);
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
    fn active_track_predicate_tracks_load_done_seek_and_stop() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let http = Client::new();
        let resolver = Arc::new(StreamResolver::new(
            http.clone(), crate::audio::resolver::AudioAuth::new(), Default::default(),
        ));
        let (tx, _) = mpsc::channel();
        let mut engine = Engine {
            rt, http, resolver, tx, volume: 1.0, output: None, track: None, preload: None,
            on_event: Arc::new(|event| panic!("unexpected event: {event:?}")),
        };

        assert!(!engine.has_active_track());

        let generation = PlayerGeneration(1);
        engine.command(PlayerCommand::Load {
            generation,
            video_id: VideoId("track".into()),
            start_seconds: 0.0,
            autoplay: true,
        });
        assert!(engine.has_active_track());

        engine.track.as_mut().unwrap().done = true;
        assert!(!engine.has_active_track());

        engine.command(PlayerCommand::Seek { generation, seconds: 10.0 });
        assert!(engine.has_active_track());

        engine.command(PlayerCommand::Stop { generation });
        assert!(!engine.has_active_track());
    }

    #[test]
    fn superseding_a_load_cancels_its_inflight_preload_and_ignores_late_results() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let http = Client::new();
        let resolver = Arc::new(StreamResolver::new(
            http.clone(), crate::audio::resolver::AudioAuth::new(), Default::default(),
        ));
        let (tx, _) = mpsc::channel();
        let mut engine = Engine {
            rt, http, resolver, tx, volume: 1.0, output: None, track: None, preload: None,
            on_event: Arc::new(|event| panic!("unexpected event: {event:?}")),
        };
        let (held, mut dropped) = tokio::sync::oneshot::channel::<()>();
        let id = VideoId("selected".into());
        engine.preload = Some(Preload {
            video_id: id.clone(),
            started: Instant::now(),
            task: engine.rt.spawn(async move {
                let _held = held;
                std::future::pending().await
            }),
        });
        engine.command(PlayerCommand::Load {
            generation: PlayerGeneration(1),
            video_id: id,
            start_seconds: 0.0,
            autoplay: true,
        });
        assert!(engine.preload.is_none());
        engine.rt.block_on(tokio::task::yield_now());
        assert_eq!(dropped.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty));

        engine.command(PlayerCommand::Load {
            generation: PlayerGeneration(2),
            video_id: VideoId("replacement".into()),
            start_seconds: 0.0,
            autoplay: true,
        });
        engine.command(PlayerCommand::Stop { generation: PlayerGeneration(1) });
        engine.handle(EngineMsg::Resolved {
            generation: PlayerGeneration(1), result: Err("late error".into()),
        });
        assert!(engine.is_current(PlayerGeneration(2)));
        // Clearing the queue advances the reducer's generation before emitting Stop.
        engine.command(PlayerCommand::Stop { generation: PlayerGeneration(3) });
        assert!(engine.track.is_none());
        engine.rt.block_on(async {
            assert!(tokio::time::timeout(Duration::from_secs(1), dropped).await.unwrap().is_err());
        });
    }

    #[tokio::test]
    async fn failed_preload_resolves_again_at_load() {
        let preload = Preload {
            video_id: VideoId("next".into()),
            started: Instant::now(),
            task: tokio::spawn(async { Err("speculative request failed".into()) }),
        };
        let result = resolve_for_load(Some(preload), async { Err("foreground resolution".into()) }).await;
        assert_eq!(result.err().as_deref(), Some("foreground resolution"));
    }

    #[tokio::test]
    async fn expired_preload_cancels_its_pending_request_and_resolves_again() {
        let (held, dropped) = tokio::sync::oneshot::channel::<()>();
        let preload = Preload {
            video_id: VideoId("next".into()),
            started: Instant::now() - PRELOAD_TTL,
            task: tokio::spawn(async move {
                let _held = held;
                std::future::pending().await
            }),
        };
        let result = resolve_for_load(Some(preload), async { Err("fresh request".into()) }).await;
        assert_eq!(result.err().as_deref(), Some("fresh request"));
        assert!(tokio::time::timeout(Duration::from_secs(1), dropped).await.unwrap().is_err());
    }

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
