// Publishes the current track to MPNowPlayingInfoCenter and answers
// MPRemoteCommandCenter, so media keys and MediaRemote apps see and drive it.
// Main thread only.

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::Instant;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadMarker};
use objc2::runtime::AnyObject;
use objc2_app_kit::NSImage;
use objc2_foundation::{NSDictionary, NSMutableDictionary, NSNumber, NSSize, NSString};
use objc2_media_player::{
    MPChangePlaybackPositionCommandEvent, MPMediaItemArtwork, MPMediaItemPropertyAlbumTitle,
    MPMediaItemPropertyArtist, MPMediaItemPropertyArtwork, MPMediaItemPropertyPlaybackDuration,
    MPMediaItemPropertyTitle, MPNowPlayingInfoCenter, MPNowPlayingInfoPropertyElapsedPlaybackTime,
    MPNowPlayingInfoPropertyPlaybackRate, MPNowPlayingPlaybackState, MPRemoteCommand,
    MPRemoteCommandCenter, MPRemoteCommandEvent, MPRemoteCommandHandlerStatus,
};

use crate::app::{App, Message, PlaybackStatus};
use crate::model::{EntryId, Song};
use crate::queue::QueueEntry;
use crate::macos::ui::art::{ArtCache, ArtFallbackKind, ArtView};

const ART_PX: u32 = 1088;
// Wall-clock drift we tolerate before a position change counts as a seek.
const SEEK_TOLERANCE_SECS: f64 = 1.5;

/// What the info center should show, without the clock.
#[derive(Debug, Clone, PartialEq)]
struct Frame {
    entry: EntryId,
    playing: bool,
    duration_secs: Option<f64>,
    artwork: bool,
    position_secs: f64,
}

/// The last thing handed to the info center. `frame: None` means it was cleared.
#[derive(Debug, Clone, PartialEq)]
struct Shown {
    frame: Option<Frame>,
    anchor: Instant,
}

fn predicted_position(shown: &Shown, now: Instant) -> f64 {
    let Some(frame) = &shown.frame else {
        return 0.0;
    };
    if !frame.playing {
        return frame.position_secs;
    }
    frame.position_secs + now.saturating_duration_since(shown.anchor).as_secs_f64()
}

fn should_publish(shown: Option<&Shown>, next: Option<&Frame>, now: Instant) -> bool {
    match (shown, next) {
        (None, None) => false,
        (Some(s), None) => s.frame.is_some(),
        (None, Some(_)) => true,
        (Some(s), Some(n)) => {
            let Some(prev) = &s.frame else {
                return true;
            };
            prev.entry != n.entry
                || prev.playing != n.playing
                || prev.duration_secs != n.duration_secs
                || prev.artwork != n.artwork
                || (n.position_secs - predicted_position(s, now)).abs() > SEEK_TOLERANCE_SECS
        }
    }
}

struct Track<'a> {
    frame: Frame,
    song: &'a Song,
    artwork: Option<Retained<NSImage>>,
}

pub struct NowPlayingCenter {
    info: Retained<MPNowPlayingInfoCenter>,
    art_cache: ArtCache,
    // Hidden view that keeps the current track's thumbnail loading through the shared cache.
    art_probe: Retained<ArtView>,
    art_entry: Cell<Option<EntryId>>,
    // Read by command handlers to decide whether play/pause needs a toggle.
    playing: Rc<Cell<bool>>,
    shown: RefCell<Option<Shown>>,
}

impl NowPlayingCenter {
    pub fn new(mtm: MainThreadMarker, send: Rc<dyn Fn(Message)>, art_cache: ArtCache) -> Self {
        let playing = Rc::new(Cell::new(false));
        let commands = unsafe { MPRemoteCommandCenter::sharedCommandCenter() };
        let (play, pause, toggle, stop, next, prev, seek) = unsafe {
            (
                commands.playCommand(),
                commands.pauseCommand(),
                commands.togglePlayPauseCommand(),
                commands.stopCommand(),
                commands.nextTrackCommand(),
                commands.previousTrackCommand(),
                commands.changePlaybackPositionCommand(),
            )
        };

        for (command, want) in [(&play, true), (&pause, false), (&stop, false)] {
            let (hint, send) = (playing.clone(), send.clone());
            on_command(command, move |_| {
                if hint.get() != want {
                    hint.set(want);
                    send(Message::PlayPause);
                }
                MPRemoteCommandHandlerStatus::Success
            });
        }

        {
            let (hint, send) = (playing.clone(), send.clone());
            on_command(&toggle, move |_| {
                hint.set(!hint.get());
                send(Message::PlayPause);
                MPRemoteCommandHandlerStatus::Success
            });
        }

        {
            let send = send.clone();
            on_command(&next, move |_| {
                send(Message::Next);
                MPRemoteCommandHandlerStatus::Success
            });
        }

        {
            let send = send.clone();
            on_command(&prev, move |_| {
                send(Message::Previous);
                MPRemoteCommandHandlerStatus::Success
            });
        }

        on_command(&seek, move |event| {
            let secs = unsafe {
                event
                    .cast::<MPChangePlaybackPositionCommandEvent>()
                    .as_ref()
                    .positionTime()
            };
            send(Message::SeekTo(secs));
            MPRemoteCommandHandlerStatus::Success
        });

        Self {
            info: unsafe { MPNowPlayingInfoCenter::defaultCenter() },
            art_cache,
            art_probe: ArtView::new(mtm, 0.0),
            art_entry: Cell::new(None),
            playing,
            shown: RefCell::new(None),
        }
    }

    /// Called on every render and progress tick. Most ticks return early without touching AppKit.
    pub fn update(&self, app: &App) {
        let playing = matches!(
            app.player.status,
            PlaybackStatus::Playing | PlaybackStatus::Buffering
        );
        self.playing.set(playing);

        let track = app
            .queue
            .current_entry()
            .filter(|_| app.player.loaded || app.player.status != PlaybackStatus::Stopped)
            .map(|entry| {
                let artwork = self.artwork(entry);
                Track {
                    frame: Frame {
                        entry: entry.id,
                        playing,
                        duration_secs: app
                            .player
                            .duration_secs
                            .or(entry.song.duration_secs.map(|s| s as f64)),
                        artwork: artwork.is_some(),
                        position_secs: app.player.position_secs,
                    },
                    song: &entry.song,
                    artwork,
                }
            });

        let now = Instant::now();
        let mut shown = self.shown.borrow_mut();
        if !should_publish((*shown).as_ref(), track.as_ref().map(|t| &t.frame), now) {
            return;
        }
        self.publish(track.as_ref());
        *shown = Some(Shown {
            frame: track.map(|t| t.frame),
            anchor: now,
        });
    }

    fn artwork(&self, entry: &QueueEntry) -> Option<Retained<NSImage>> {
        if self.art_entry.get() != Some(entry.id) {
            self.art_entry.set(Some(entry.id));
            self.art_cache.bind_art_sized(
                &self.art_probe,
                entry.song.thumbnail_url.as_deref(),
                ART_PX,
                ArtFallbackKind::Song,
            );
        }
        self.art_probe.image()
    }

    fn publish(&self, track: Option<&Track>) {
        let Some(track) = track else {
            unsafe {
                self.info.setNowPlayingInfo(None);
                self.info.setPlaybackState(MPNowPlayingPlaybackState::Stopped);
            }
            return;
        };
        let info = info_dictionary(track);
        let state = if track.frame.playing {
            MPNowPlayingPlaybackState::Playing
        } else {
            MPNowPlayingPlaybackState::Paused
        };
        unsafe {
            self.info.setNowPlayingInfo(Some(&*info));
            self.info.setPlaybackState(state);
        }
    }
}

fn on_command(
    command: &MPRemoteCommand,
    handler: impl Fn(NonNull<MPRemoteCommandEvent>) -> MPRemoteCommandHandlerStatus + 'static,
) {
    let block: RcBlock<dyn Fn(NonNull<MPRemoteCommandEvent>) -> MPRemoteCommandHandlerStatus> =
        RcBlock::new(handler);
    unsafe {
        command.setEnabled(true);
        // The command center copies the block, so the token can go.
        let _target = command.addTargetWithHandler(&block);
    }
}

fn info_dictionary(track: &Track) -> Retained<NSDictionary<NSString, AnyObject>> {
    let song = track.song;
    let info = NSMutableDictionary::<NSString, AnyObject>::new();
    let rate = if track.frame.playing { 1.0 } else { 0.0 };

    let title = NSString::from_str(&song.title);
    info.insert(unsafe { MPMediaItemPropertyTitle }, &title);

    let artist = NSString::from_str(&song.artist_names());
    info.insert(unsafe { MPMediaItemPropertyArtist }, &artist);

    if let Some(album) = song.album_name() {
        info.insert(unsafe { MPMediaItemPropertyAlbumTitle }, &NSString::from_str(album));
    }

    if let Some(duration) = track.frame.duration_secs {
        info.insert(
            unsafe { MPMediaItemPropertyPlaybackDuration },
            &NSNumber::numberWithDouble(duration),
        );
    }

    info.insert(
        unsafe { MPNowPlayingInfoPropertyElapsedPlaybackTime },
        &NSNumber::numberWithDouble(track.frame.position_secs),
    );
    info.insert(
        unsafe { MPNowPlayingInfoPropertyPlaybackRate },
        &NSNumber::numberWithDouble(rate),
    );

    if let Some(image) = &track.artwork {
        let size = image.size();
        let owned = image.clone();
        // The block holds the image, so the pointer it returns stays valid.
        let handler: RcBlock<dyn Fn(NSSize) -> NonNull<NSImage>> =
            RcBlock::new(move |_: NSSize| NonNull::from(&*owned));
        let artwork = unsafe {
            MPMediaItemArtwork::initWithBoundsSize_requestHandler(
                MPMediaItemArtwork::alloc(),
                size,
                &handler,
            )
        };
        info.insert(unsafe { MPMediaItemPropertyArtwork }, &artwork);
    }

    info.into_super()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn frame(position_secs: f64) -> Frame {
        Frame {
            entry: EntryId(1),
            playing: true,
            duration_secs: Some(200.0),
            artwork: false,
            position_secs,
        }
    }

    fn shown(frame: Frame, anchor: Instant) -> Shown {
        Shown {
            frame: Some(frame),
            anchor,
        }
    }

    #[test]
    fn nothing_shown_and_nothing_next_is_quiet() {
        assert!(!should_publish(None, None, Instant::now()));
    }

    #[test]
    fn first_track_publishes() {
        assert!(should_publish(None, Some(&frame(0.0)), Instant::now()));
    }

    #[test]
    fn clearing_publishes_once() {
        let t0 = Instant::now();
        let before = shown(frame(10.0), t0);
        let cleared = Shown {
            frame: None,
            anchor: t0,
        };
        assert!(should_publish(Some(&before), None, t0));
        assert!(!should_publish(Some(&cleared), None, t0));
    }

    #[test]
    fn steady_playback_does_not_republish() {
        let t0 = Instant::now();
        let s = shown(frame(10.0), t0);
        let next = frame(11.0);
        assert!(!should_publish(Some(&s), Some(&next), t0 + Duration::from_secs(1)));
    }

    #[test]
    fn seek_republishes() {
        let t0 = Instant::now();
        let s = shown(frame(10.0), t0);
        let next = frame(60.0);
        assert!(should_publish(Some(&s), Some(&next), t0 + Duration::from_secs(1)));
    }

    #[test]
    fn paused_position_does_not_drift() {
        let t0 = Instant::now();
        let mut paused = frame(10.0);
        paused.playing = false;
        let s = shown(paused.clone(), t0);
        assert!(!should_publish(Some(&s), Some(&paused), t0 + Duration::from_secs(30)));
    }

    #[test]
    fn state_entry_duration_and_artwork_changes_republish() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(1);
        let s = shown(frame(10.0), t0);

        let mut paused = frame(11.0);
        paused.playing = false;
        assert!(should_publish(Some(&s), Some(&paused), later));

        let mut other_entry = frame(11.0);
        other_entry.entry = EntryId(2);
        assert!(should_publish(Some(&s), Some(&other_entry), later));

        let mut longer = frame(11.0);
        longer.duration_secs = Some(300.0);
        assert!(should_publish(Some(&s), Some(&longer), later));

        let mut with_art = frame(11.0);
        with_art.artwork = true;
        assert!(should_publish(Some(&s), Some(&with_art), later));
    }
}
