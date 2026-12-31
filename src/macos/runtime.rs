pub mod oauth_config;
pub mod workers;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibilityAnnouncementKey, NSAccessibilityAnnouncementRequestedNotification,
    NSAccessibilityNotificationUserInfoKey, NSAccessibilityPostNotificationWithUserInfo,
    NSAccessibilityPriorityKey, NSAccessibilityPriorityLevel, NSAlert, NSAlertFirstButtonReturn,
    NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSModalResponseOK, NSOpenPanel, NSWorkspace,
};
use objc2_foundation::{
    ns_string, NSArray, NSBundle, NSDictionary, NSNotification, NSNumber,
    NSObjectNSThreadPerformAdditions, NSRunLoopCommonModes, NSString, NSURL,
};
use url::Url;

use crate::app::{
    AccountGeneration, AccountState, App, Effect, LoadGeneration, Message, PlaybackStatus,
};
use crate::audio::engine::AudioPlayer;
use crate::audio::jsc::JsChallengeSolver;
use crate::audio::resolver::{AudioAuth, StreamResolver};
use crate::audio::{ObservedPlaybackState, PlayerCommand, PlayerError, PlayerEvent, PlayerGeneration};
use crate::macos::ui::Ui;

use oauth_config::{
    install_google_client_file,
    is_readonly_env, load_oauth_config, ConfigLoadError,
};
use workers::{RuntimeEvent, WorkerPool};
use crate::control::{self, Snapshot};

thread_local! {
    static MAIN_CONTROLLER: RefCell<Option<Weak<RuntimeController>>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct DispatcherIvars {
    queue: StdMutex<VecDeque<RuntimeEvent>>,
    scheduled: AtomicBool,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[ivars = DispatcherIvars]
    struct MainDispatcher;

    impl MainDispatcher {
        #[unsafe(method(drainEvents:))]
        fn drain_events(&self, _sender: Option<&AnyObject>) {
            let Some(_mtm) = MainThreadMarker::new() else {
                return;
            };
            loop {
                self.ivars().scheduled.store(false, Ordering::SeqCst);
                let batch: Vec<RuntimeEvent> = {
                    let mut guard = self.ivars().queue.lock().expect("main queue lock poisoned");
                    guard.drain(..).collect()
                };
                if batch.is_empty() {
                    break;
                }
                let ctrl = MAIN_CONTROLLER.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade));
                if let Some(ctrl) = ctrl {
                    for ev in batch {
                        ctrl.handle_runtime_event(ev);
                    }
                }
            }
        }
    }
);

// SAFETY: `MainDispatcher` uses `#[thread_kind = AnyThread]` and its Rust ivars (`Mutex` and
// `AtomicBool`) are `Send + Sync`; `performSelectorOnMainThread:` is thread-safe in AppKit.
unsafe impl Send for MainDispatcher {}
unsafe impl Sync for MainDispatcher {}

impl MainDispatcher {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(DispatcherIvars::default());
        unsafe { msg_send![super(this), init] }
    }

    fn post(&self, event: RuntimeEvent) {
        {
            let mut guard = self.ivars().queue.lock().expect("main queue lock poisoned");
            guard.push_back(event);
        }
        if !self.ivars().scheduled.swap(true, Ordering::SeqCst) {
            let modes = NSArray::from_slice(&[unsafe { NSRunLoopCommonModes }]);
            unsafe {
                self.performSelectorOnMainThread_withObject_waitUntilDone_modes(
                    sel!(drainEvents:),
                    None,
                    false,
                    Some(&modes),
                );
            }
        }
    }
}

#[derive(Default)]
struct AppLifecycleIvars;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = AppLifecycleIvars]
    struct AppLifecycleDelegate;

    unsafe impl NSObjectProtocol for AppLifecycleDelegate {}

    #[allow(non_snake_case)]
    unsafe impl NSApplicationDelegate for AppLifecycleDelegate {
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn applicationShouldTerminateAfterLastWindowClosed(&self, _sender: &NSApplication) -> bool {
            true
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn applicationWillTerminate(&self, _notification: &NSNotification) {
            let ctrl = MAIN_CONTROLLER.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade));
            if let Some(ctrl) = ctrl {
                ctrl.shutdown();
            }
        }
    }
);

impl AppLifecycleDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(AppLifecycleIvars);
        unsafe { msg_send![super(this), init] }
    }
}

struct RuntimeController {
    mtm: MainThreadMarker,
    app: Rc<RefCell<App>>,
    player: AudioPlayer,
    audio_auth: AudioAuth,
    ui: Ui,
    workers: WorkerPool,
    #[cfg(debug_assertions)]
    dispatcher: Retained<MainDispatcher>,
    pending_messages: RefCell<VecDeque<Message>>,
    is_draining: Cell<bool>,
    /// What the control socket answers from, refreshed after every update.
    control_snapshot: std::sync::Arc<StdMutex<Snapshot>>,
    control_socket: RefCell<Option<PathBuf>>,
    #[cfg(debug_assertions)]
    selftest_active: bool,
}

impl RuntimeController {
    fn dispatch(&self, msg: Message) {
        self.pending_messages.borrow_mut().push_back(msg);
        self.drain_loop();
    }

    fn handle_runtime_event(&self, event: RuntimeEvent) {
        match event {
            RuntimeEvent::AppMessage(msg) => self.dispatch(msg),
            RuntimeEvent::StartupRestoreReady { channel_name } => {
                let can_restore = {
                    let app = self.app.borrow();
                    app.account == AccountState::SignedOut
                        && app.account_gen == AccountGeneration(0)
                };
                if can_restore {
                    self.dispatch(Message::RestoreSession { channel_name });
                }
            }
            RuntimeEvent::StartupRestoreAuthExpired => {
                let can_expire = {
                    let app = self.app.borrow();
                    app.account == AccountState::SignedOut
                        && app.account_gen == AccountGeneration(0)
                };
                if can_expire {
                    self.dispatch(Message::AuthExpired {
                        generation: AccountGeneration(0),
                    });
                }
            }
        }
    }

    fn drain_loop(&self) {
        if self.is_draining.get() {
            return;
        }
        self.is_draining.set(true);
        struct DrainGuard<'a>(&'a Cell<bool>);
        impl Drop for DrainGuard<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _guard = DrainGuard(&self.is_draining);

        loop {
            let mut processed_any = false;
            let mut progress_only = true;
            loop {
                let msg = self.pending_messages.borrow_mut().pop_front();
                let Some(msg) = msg else { break };
                processed_any = true;
                let progress = matches!(msg, Message::PlayerProgress { .. });
                progress_only &= progress;
                let (effects, search_gen, account_gen) = {
                    let mut app = self.app.borrow_mut();
                    let effects = app.update(msg);
                    (effects, app.search_gen, app.account_gen)
                };
                self.workers.sync_generations(search_gen, account_gen);
                if !progress {
                    self.sync_audio_session();
                }
                for effect in effects {
                    self.execute_effect(effect);
                }
            }
            if !processed_any {
                break;
            }
            if progress_only {
                self.ui.render_progress(&self.app.borrow());
            } else {
                let app = self.app.borrow();
                self.ui.render(&app);
                *self
                    .control_snapshot
                    .lock()
                    .expect("control snapshot lock poisoned") = Snapshot::of(&app);
                drop(app);
                self.sync_upcoming_audio();
            }
            if self.pending_messages.borrow().is_empty() {
                break;
            }
        }
    }

    fn sync_audio_session(&self) {
        let connected = matches!(self.app.borrow().account, AccountState::Connected { .. });
        let session = if connected { self.workers.clone_session() } else { None };
        if self.audio_auth.sync_session(session) {
            // Invalidate before submitting a load from this update.
            self.player.preload(None);
            if connected {
                self.player.warm_up();
            }
        }
    }

    fn sync_upcoming_audio(&self) {
        let mut app = self.app.borrow_mut();
        let next = if app.player.stream_label.is_some()
            && app.player.status != PlaybackStatus::Stopped
        {
            app.queue.upcoming().map(|entry| entry.song.video_id.clone())
        } else {
            None
        };
        self.player.preload(next);
    }

    fn execute_effect(&self, effect: Effect) {
        #[cfg(debug_assertions)]
        if self.selftest_active {
            if let Some(replies) = crate::macos::selftest::fixture(&effect) {
                for reply in replies {
                    self.dispatcher.post(RuntimeEvent::AppMessage(reply));
                }
                return;
            }
        }

        match effect {
            Effect::FetchSearchFirstPage { generation, query } => {
                self.workers.fetch_search_first_page(generation, query);
            }
            Effect::FetchSearchContinuation { generation, token } => {
                self.workers.fetch_search_continuation(generation, token);
            }
            Effect::FetchSearchMatches { generation, query } => {
                self.workers.fetch_search_matches(generation, query);
            }
            Effect::FetchCatalog { generation, request } => {
                self.workers.fetch_catalog(generation, request);
            }
            Effect::FetchHome { generation } => {
                self.workers.fetch_home(generation);
            }
            Effect::FetchForYou { generation } => {
                self.workers.fetch_for_you(generation);
            }
            Effect::StartBrowserSignIn { generation } => {
                self.handle_start_browser_sign_in(generation);
            }
            Effect::CancelBrowserSignIn { generation } => {
                self.workers.cancel_browser_sign_in(generation);
            }
            Effect::RevokeAndClearAccount => {
                self.workers.revoke_and_clear_account();
            }
            Effect::FetchPlaylistsPage {
                generation,
                page_token,
            } => {
                self.workers.fetch_playlists_page(generation, page_token);
            }
            Effect::FetchPlaylistEntries {
                account_gen,
                view_gen,
                playlist_id,
                page_token,
                min_items,
            } => {
                self.workers
                    .fetch_playlist_entries(account_gen, view_gen, playlist_id, page_token, min_items);
            }
            Effect::CreatePlaylist { account_gen, title } => {
                self.workers.create_playlist(account_gen, title);
            }
            Effect::AddVideosToPlaylist {
                account_gen,
                mutation_id,
                playlist_id,
                video_ids,
            } => {
                self.workers
                    .add_videos_to_playlist(account_gen, mutation_id, playlist_id, video_ids);
            }
            Effect::RemovePlaylistItems {
                account_gen,
                mutation_id,
                playlist_id,
                item_ids,
            } => {
                self.workers
                    .remove_playlist_items(account_gen, mutation_id, playlist_id, item_ids);
            }
            // the column is layout only; audio keeps playing while it is hidden
            Effect::SetQueueOpen(_) => {}
            Effect::LoadVideo {
                load_gen,
                entry_id: _,
                video_id,
                start_secs,
                autoplay,
            } => {
                self.player.send(PlayerCommand::SetVolume { volume: self.app.borrow().player.volume });
                self.player.send(PlayerCommand::Load {
                    generation: PlayerGeneration(load_gen.0),
                    video_id,
                    start_seconds: start_secs as f64,
                    autoplay,
                });
            }
            Effect::PlayPlayer => {
                let gen_id = PlayerGeneration(self.app.borrow().player.load_gen.0);
                self.player.send(PlayerCommand::Play { generation: gen_id });
            }
            Effect::PausePlayer => {
                let gen_id = PlayerGeneration(self.app.borrow().player.load_gen.0);
                self.player.send(PlayerCommand::Pause { generation: gen_id });
            }
            Effect::StopPlayer => {
                let gen_id = PlayerGeneration(self.app.borrow().player.load_gen.0);
                self.player.send(PlayerCommand::Stop { generation: gen_id });
            }
            Effect::SeekPlayer { secs } => {
                let gen_id = PlayerGeneration(self.app.borrow().player.load_gen.0);
                self.player.send(PlayerCommand::Seek {
                    generation: gen_id,
                    seconds: secs,
                });
            }
            Effect::SetPlayerVolume(volume) => {
                self.player.send(PlayerCommand::SetVolume { volume });
            }
            Effect::OpenExternalUrl(url) => {
                open_external_url(&url);
            }
            Effect::Announce(text) => {
                self.announce_accessibility(&text);
            }
        }
    }

    fn start_initial_auth_restore(&self) {
        if let Ok(config) = load_oauth_config(bundled_google_client_path().as_deref()) {
            self.workers.set_oauth_config(config);
            self.workers.spawn_startup_auth_restore();
        }
    }

    fn handle_start_browser_sign_in(&self, generation: AccountGeneration) {
        if !self.workers.has_account_clients() {
            match load_oauth_config(bundled_google_client_path().as_deref()) {
                Ok(config) => {
                    self.workers.set_oauth_config(config);
                }
                Err(err) => {
                    self.open_google_client_setup(generation, err);
                    return;
                }
            }
        }
        self.workers.start_browser_sign_in(generation);
    }

    fn open_google_client_setup(&self, generation: AccountGeneration, error: ConfigLoadError) {
        const SETUP_URL: &str = "https://console.cloud.google.com/auth/clients/create";

        let alert = NSAlert::new(self.mtm);
        alert.setAlertStyle(NSAlertStyle::Informational);
        alert.setMessageText(ns_string!("Set up Google sign-in for yt-rust"));
        let instructions = "In Google Cloud, enable YouTube Data API v3 for your project and create a Desktop app client. Download its JSON and import it here. yt-rust will then open Google sign-in in your browser.";
        let detail = match error {
            ConfigLoadError::Missing { .. } => instructions.to_owned(),
            ConfigLoadError::Invalid { source, detail } => {
                format!("Could not use the client at {source}. {detail}\n\n{instructions}")
            }
        };
        alert.setInformativeText(&NSString::from_str(&detail));
        alert.addButtonWithTitle(ns_string!("Import Downloaded JSON…"));
        alert.addButtonWithTitle(ns_string!("Cancel"));

        let done = RcBlock::new(move |response| {
            let controller = MAIN_CONTROLLER.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade));
            let Some(controller) = controller else { return };
            if controller.app.borrow().account_gen != generation {
                return;
            }
            if response == NSAlertFirstButtonReturn {
                controller.import_client_and_sign_in(generation);
            } else {
                controller.dispatch(Message::CancelSignIn);
            }
        });
        alert.beginSheetModalForWindow_completionHandler(self.ui.window(), Some(&done));
        if !open_external_url(SETUP_URL) {
            alert.setInformativeText(&NSString::from_str(&format!(
                "Open {SETUP_URL} in your browser.\n\n{detail}"
            )));
        }
    }

    fn import_client_and_sign_in(&self, generation: AccountGeneration) {
        let Some(chosen) = self.pick_google_client_json_file() else {
            self.dispatch(Message::CancelSignIn);
            return;
        };
        match install_google_client_file(&chosen) {
            Ok((_, config)) => {
                self.workers.set_oauth_config(config);
                self.workers.start_browser_sign_in(generation);
            }
            Err(err) => self.dispatch(Message::SignInFailed {
                generation,
                message: format!("Could not import the Google desktop client: {err}"),
            }),
        }
    }

    fn pick_google_client_json_file(&self) -> Option<PathBuf> {
        let panel = NSOpenPanel::openPanel(self.mtm);
        panel.setTitle(Some(ns_string!("Choose Google OAuth Client JSON")));
        panel.setMessage(Some(ns_string!(
            "Select the Desktop OAuth client JSON file downloaded from Google Cloud Console."
        )));
        panel.setPrompt(Some(ns_string!("Use File")));
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(false);
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&NSArray::from_slice(&[ns_string!("json")])));

        if let Some(dir) = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Downloads")).filter(|d| d.is_dir()) {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&dir.to_string_lossy()));
            panel.setDirectoryURL(Some(&url));
        }

        if panel.runModal() == NSModalResponseOK {
            panel
                .URLs()
                .firstObject()
                .and_then(|url| url.path())
                .map(|p| PathBuf::from(p.to_string()))
        } else {
            None
        }
    }

    fn announce_accessibility(&self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let announcement = NSString::from_str(text);
        let priority = NSNumber::numberWithInteger(NSAccessibilityPriorityLevel::High.0);
        let keys: [&NSAccessibilityNotificationUserInfoKey; 2] = unsafe {
            [
                NSAccessibilityAnnouncementKey,
                NSAccessibilityPriorityKey,
            ]
        };
        let announcement_obj: &AnyObject = &announcement;
        let priority_obj: &AnyObject = &priority;
        let objects: [&AnyObject; 2] = [announcement_obj, priority_obj];
        let user_info = NSDictionary::from_slices(&keys, &objects);
        let window_obj: &AnyObject = self.ui.window();
        unsafe {
            NSAccessibilityPostNotificationWithUserInfo(
                window_obj,
                NSAccessibilityAnnouncementRequestedNotification,
                Some(&user_info),
            );
        }
    }

    /// Lets other apps on this Mac (Notched) save the playing song to a playlist. Without the
    /// socket yt-rust works as before, so a failure is only logged.
    fn start_control_socket(&self) {
        let Some(path) = oauth_config::default_google_client_dir()
            .map(|dir| dir.join(control::SOCKET_FILENAME))
        else {
            return;
        };
        match control::bind(&path) {
            Ok(listener) => {
                self.workers
                    .spawn_control_server(listener, std::sync::Arc::clone(&self.control_snapshot));
                *self.control_socket.borrow_mut() = Some(path);
            }
            Err(err) => eprintln!("yt-rust control socket at {}: {err}", path.display()),
        }
    }

    fn shutdown(&self) {
        if let Some(path) = self.control_socket.borrow_mut().take() {
            let _ = std::fs::remove_file(path);
        }
        self.workers.shutdown();
        self.player.shutdown();
    }
}

pub(crate) fn player_event_message(event: PlayerEvent) -> Message {
    match event {
        PlayerEvent::StreamResolved { generation, quality } => Message::PlayerStreamResolved {
            load_gen: LoadGeneration(generation.0),
            label: quality.display_label(),
        },
        PlayerEvent::StateChanged { generation, state } => Message::PlayerStateChanged {
            load_gen: LoadGeneration(generation.0),
            status: match state {
                ObservedPlaybackState::Buffering => PlaybackStatus::Buffering,
                ObservedPlaybackState::Playing => PlaybackStatus::Playing,
                ObservedPlaybackState::Paused => PlaybackStatus::Paused,
            },
        },
        PlayerEvent::Progress {
            generation,
            position_secs,
            duration_secs,
        } => Message::PlayerProgress {
            load_gen: LoadGeneration(generation.0),
            position_secs,
            duration_secs: (duration_secs > 0.0).then_some(duration_secs),
        },
        PlayerEvent::Ended { generation } => Message::PlayerEnded {
            load_gen: LoadGeneration(generation.0),
        },
        PlayerEvent::Error { generation, error } => {
            eprintln!("yt-rust: playback error: {error:?}");
            let message = match error {
                PlayerError::Unplayable { .. } => "This song can’t be played here.",
                PlayerError::Playback { .. } => "Playback stopped because the stream failed.",
                PlayerError::Output { .. } => "No audio output device is available.",
            };
            Message::PlayerFailed {
                load_gen: LoadGeneration(generation.0),
                message: message.to_string(),
            }
        }
    }
}

fn bundled_google_client_path() -> Option<PathBuf> {
    let url = NSBundle::mainBundle().URLForResource_withExtension(
        Some(ns_string!("google-client")),
        Some(ns_string!("json")),
    )?;
    url.path().map(|p| PathBuf::from(p.to_string()))
}

fn open_external_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    NSURL::URLWithString(&NSString::from_str(parsed.as_str()))
        .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mtm = MainThreadMarker::new().ok_or("AppKit requires the main thread")?;
    let ns_app = NSApplication::sharedApplication(mtm);
    ns_app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

    #[cfg(debug_assertions)]
    let selftest_active = std::env::var_os("YTRUST_SELFTEST").is_some_and(|v| !v.is_empty());
    #[cfg(debug_assertions)]
    if selftest_active {
        let name = match std::env::var("YTRUST_SELFTEST_APPEARANCE").as_deref() {
            Ok("light") => Some(unsafe { objc2_app_kit::NSAppearanceNameAqua }),
            Ok("dark") => Some(unsafe { objc2_app_kit::NSAppearanceNameDarkAqua }),
            _ => None,
        };
        if let Some(name) = name
            && let Some(look) = objc2_app_kit::NSAppearance::appearanceNamed(name)
        {
            ns_app.setAppearance(Some(&look));
        }
    }

    let write_enabled = !is_readonly_env();

    let dispatcher = MainDispatcher::new();
    let worker_dispatcher = dispatcher.clone();
    let workers = WorkerPool::new(std::sync::Arc::new(move |ev| {
        worker_dispatcher.post(ev);
    }))?;

    let ui_dispatcher = dispatcher.clone();
    let send: Rc<dyn Fn(Message)> = Rc::new(move |message| {
        ui_dispatcher.post(RuntimeEvent::AppMessage(message));
    });

    let audio_auth = AudioAuth::new();
    let http = reqwest::Client::new();
    let resolver = Arc::new(StreamResolver::new(
        http.clone(),
        audio_auth.clone(),
        JsChallengeSolver::default_cache_dir(),
    ));
    let player_dispatcher = dispatcher.clone();
    let player = AudioPlayer::new(
        resolver,
        http,
        Arc::new(move |event| {
            player_dispatcher.post(RuntimeEvent::AppMessage(player_event_message(event)));
        }),
    )?;

    let app = Rc::new(RefCell::new(App::new(write_enabled)));
    let ui = Ui::new(mtm, Rc::clone(&send), Rc::clone(&app));

    let controller = Rc::new(RuntimeController {
        mtm,
        app,
        player,
        audio_auth,
        ui,
        workers,
        #[cfg(debug_assertions)]
        dispatcher,
        pending_messages: RefCell::new(VecDeque::new()),
        is_draining: Cell::new(false),
        control_snapshot: std::sync::Arc::new(StdMutex::new(Snapshot::default())),
        control_socket: RefCell::new(None),
        #[cfg(debug_assertions)]
        selftest_active,
    });

    MAIN_CONTROLLER.with(|slot| {
        *slot.borrow_mut() = Some(Rc::downgrade(&controller));
    });

    let app_delegate = AppLifecycleDelegate::new(mtm);
    ns_app.setDelegate(Some(ProtocolObject::from_ref(&*app_delegate)));

    controller.ui.render(&controller.app.borrow());
    controller.ui.show();
    controller.dispatch(Message::LoadHome);

    #[cfg(debug_assertions)]
    if selftest_active {
        let ctrl_d = Rc::downgrade(&controller);
        let ctrl_g = Rc::downgrade(&controller);
        crate::macos::selftest::start(
            mtm,
            controller.ui.window(),
            Rc::new(move |msg| {
                if let Some(c) = ctrl_d.upgrade() {
                    c.dispatch(msg);
                }
            }),
            Rc::new(move || {
                ctrl_g
                    .upgrade()
                    .map(|c| c.app.borrow().player.load_gen)
                    .unwrap_or(LoadGeneration(0))
            }),
        );
    } else {
        controller.start_control_socket();
        controller.start_initial_auth_restore();
    }

    #[cfg(not(debug_assertions))]
    {
        controller.start_control_socket();
        controller.start_initial_auth_restore();
    }

    ns_app.run();

    ns_app.setDelegate(None);
    MAIN_CONTROLLER.with(|slot| {
        *slot.borrow_mut() = None;
    });

    Ok(())
}
