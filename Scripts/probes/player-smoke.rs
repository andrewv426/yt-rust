// The VM runner installs this as the binary entry point in its disposable copy.
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSDate, NSPoint, NSRect, NSRunLoop, NSSize};
use std::{
    error::Error,
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};
use yt_rust::{
    auth::{CredentialStore, KeychainStore},
    macos::player::{
        ObservedPlaybackState, PlayerCommand, PlayerConfig, PlayerGeneration, WebKitPlayer,
    },
    model::VideoId,
};

fn main() -> Result<(), Box<dyn Error>> {
    let output = PathBuf::from(std::env::var("YTRUST_SELFTEST")?);
    let mut passed = 0;
    let result = run_checks(&mut passed);
    let report = match &result {
        Ok(()) => format!("RESULT pass={passed} fail=0 skip=0\n"),
        Err(error) => format!("fail {error}\nRESULT pass={passed} fail=1 skip=0\n"),
    };
    fs::write(output.join("result.txt"), report)?;
    result
}

fn run_checks(passed: &mut usize) -> Result<(), Box<dyn Error>> {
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
    *passed += 1;
    println!("pass Keychain save, read, delete");

    let mtm = MainThreadMarker::new().ok_or("AppKit requires the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.finishLaunching();
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::new(50., 50.), NSSize::new(800., 450.)),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Miniaturizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    let player = WebKitPlayer::new(mtm, PlayerConfig::default(), |event| println!("{event:?}"))
        .map_err(|error| format!("Player initialization failed: {error:?}"))?;
    window.setContentView(Some(&player.view()));
    window.makeKeyAndOrderFront(None);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    if player.is_initialized() || player.identity().bundle_id != "app.ytrust.YtRust" {
        return Err("Expected a lazy web view and the packaged app identity".into());
    }
    *passed += 1;
    println!("pass lazy WebKit and bundle identity");

    let generation = PlayerGeneration(1);
    player.send(PlayerCommand::Load {
        generation,
        video_id: VideoId("M7lc1UVf-VE".into()),
        start_seconds: 0.,
        autoplay: true,
    });
    wait_for("playing with advancing position", || {
        let snapshot = player.snapshot();
        snapshot.observed_state == ObservedPlaybackState::Playing
            && snapshot.current_time_secs > 0.5
    })?;
    *passed += 1;
    player.send(PlayerCommand::Seek {
        generation,
        seconds: 15.,
    });
    wait_for("playback continuing after seek", || {
        let snapshot = player.snapshot();
        snapshot.observed_state == ObservedPlaybackState::Playing
            && (15.2..20.0).contains(&snapshot.current_time_secs)
    })?;
    *passed += 1;
    window.miniaturize(None);
    wait_for("pause on minimize", || {
        let snapshot = player.snapshot();
        !snapshot.host_visible && snapshot.observed_state == ObservedPlaybackState::Paused
    })?;
    *passed += 1;
    Ok(())
}

fn wait_for(label: &str, predicate: impl Fn() -> bool) -> Result<(), Box<dyn Error>> {
    let run_loop = NSRunLoop::mainRunLoop();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.1));
        if predicate() {
            println!("pass {label}");
            return Ok(());
        }
    }
    Err(format!("Timed out waiting for {label}").into())
}
