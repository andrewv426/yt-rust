// The VM runner installs this as the binary entry point in its disposable copy.
use std::{
    error::Error,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use yt_rust::{
    audio::{
        PlayerCommand, PlayerError, PlayerEvent, PlayerGeneration, engine::AudioPlayer,
        resolver::{AudioAuth, StreamResolver},
    },
    auth::{CredentialStore, KeychainStore},
    model::VideoId,
};

fn main() -> Result<(), Box<dyn Error>> {
    let output = PathBuf::from(std::env::var("YTRUST_SELFTEST")?);
    let mut tally = Tally::default();
    let result = run_checks(&mut tally);
    let report = match &result {
        Ok(()) => format!("RESULT pass={} fail=0 skip={}\n", tally.pass, tally.skip),
        Err(error) => format!(
            "fail {error}\nRESULT pass={} fail=1 skip={}\n",
            tally.pass, tally.skip
        ),
    };
    fs::write(output.join("result.txt"), report)?;
    result
}

#[derive(Default)]
struct Tally {
    pass: usize,
    skip: usize,
}

fn run_checks(tally: &mut Tally) -> Result<(), Box<dyn Error>> {
    let store = KeychainStore::new(
        "app.ytrust.YtRust.integration-probe",
        std::process::id().to_string(),
    );
    if store.load_refresh_token()?.is_some() {
        return Err("Probe Keychain item already exists".into());
    }
    store.save_refresh_token("synthetic-marker")?;
    let read_result = store.load_refresh_token();
    store.delete_refresh_token()?;
    if read_result?.as_deref() != Some("synthetic-marker") || store.load_refresh_token()?.is_some()
    {
        return Err("Keychain round-trip failed".into());
    }
    tally.pass += 1;
    println!("pass Keychain save, read, delete");

    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let http = reqwest::Client::new();
    let resolver = Arc::new(StreamResolver::new(
        http.clone(),
        AudioAuth::new(),
        std::env::temp_dir().join("yt-rust-probe-ejs"),
    ));
    let player = AudioPlayer::new(
        resolver,
        http,
        Arc::new(move |event| {
            println!("{event:?}");
            let _ = tx.lock().unwrap().send(event);
        }),
    )?;

    let generation = PlayerGeneration(1);
    let video_id = VideoId("M7lc1UVf-VE".into());
    player.preload(Some(video_id.clone()));
    player.send(PlayerCommand::Load {
        generation,
        video_id,
        start_seconds: 0.,
        autoplay: true,
    });
    wait_for(&rx, "anonymous stream resolved", |e| {
        matches!(e, PlayerEvent::StreamResolved { quality, .. } if quality.bitrate_kbps > 0)
    })?;
    tally.pass += 1;

    // the guest boots with --no-audio, so a missing output device is expected there
    let playing = wait_for(&rx, "playing with advancing position", |e| match e {
        PlayerEvent::Error {
            error: PlayerError::Output { .. },
            ..
        } => true,
        PlayerEvent::Progress { position_secs, .. } => *position_secs > 0.5,
        _ => false,
    })?;
    if matches!(playing, PlayerEvent::Error { .. }) {
        println!("skip playback checks: no audio output device in this guest");
        tally.skip += 2;
        return Ok(());
    }
    tally.pass += 1;

    player.send(PlayerCommand::Seek {
        generation,
        seconds: 15.,
    });
    wait_for(&rx, "playback continuing after seek", |e| {
        matches!(e, PlayerEvent::Progress { position_secs, .. } if (15.2..20.0).contains(position_secs))
    })?;
    tally.pass += 1;
    player.shutdown();
    Ok(())
}

fn wait_for(
    rx: &mpsc::Receiver<PlayerEvent>,
    label: &str,
    predicate: impl Fn(&PlayerEvent) -> bool,
) -> Result<PlayerEvent, Box<dyn Error>> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(event) if predicate(&event) => {
                println!("pass {label}");
                return Ok(event);
            }
            Ok(PlayerEvent::Error { error, .. }) => {
                return Err(format!("{label}: player error {error:?}").into());
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Err(format!("Timed out waiting for {label}").into())
}
