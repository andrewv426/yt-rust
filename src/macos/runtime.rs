pub mod oauth_config;
pub mod workers;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex as StdMutex;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibilityAnnouncementKey, NSAccessibilityAnnouncementRequestedNotification,
    NSAccessibilityNotificationUserInfoKey, NSAccessibilityPostNotificationWithUserInfo,
    NSAccessibilityPriorityKey, NSAccessibilityPriorityLevel, NSAlert, NSAlertFirstButtonReturn,
    NSAlertStyle, NSAppearance, NSAppearanceNameDarkAqua,
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationDidHideNotification, NSApplicationDidUnhideNotification, NSModalResponseOK,
    NSOpenPanel, NSWindowDidDeminiaturizeNotification, NSWindowDidMiniaturizeNotification,
    NSWorkspace,
};
use objc2_foundation::{
    ns_string, NSArray, NSBundle, NSDictionary, NSNotification, NSNotificationCenter, NSNumber,
    NSObjectNSThreadPerformAdditions, NSRunLoopCommonModes, NSString, NSURL,
};
use url::Url;

use crate::app::{
    AccountGeneration, AccountState, App, Effect, LoadGeneration, Message, PlaybackStatus,
    SidebarSelection,
};
use crate::macos::player::{
    ObservedPlaybackState, PlayerCommand, PlayerConfig, PlayerError, PlayerEvent,
    PlayerGeneration, WebKitPlayer,
};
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

    impl AppLifecycleDelegate {
        #[unsafe(method(handleWindowDidMiniaturize:))]
        fn handle_window_did_miniaturize(&self, _notification: &NSNotification) {
            dispatch_to_controller(Message::WindowMinimizedChanged(true));
        }

        #[unsafe(method(handleWindowDidDeminiaturize:))]
        fn handle_window_did_deminiaturize(&self, _notification: &NSNotification) {
            dispatch_to_controller(Message::WindowMinimizedChanged(false));
        }

        #[unsafe(method(handleAppDidHide:))]
        fn handle_app_did_hide(&self, _notification: &NSNotification) {
            dispatch_to_controller(Message::AppHiddenChanged(true));
        }

        #[unsafe(method(handleAppDidUnhide:))]
        fn handle_app_did_unhide(&self, _notification: &NSNotification) {
            dispatch_to_controller(Message::AppHiddenChanged(false));
        }
    }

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

fn dispatch_to_controller(msg: Message) {
    let ctrl = MAIN_CONTROLLER.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade));
    if let Some(ctrl) = ctrl {
        ctrl.dispatch(msg);
    }
}

struct RuntimeController {
    mtm: MainThreadMarker,
    app: RefCell<App>,
    player: WebKitPlayer,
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
            RuntimeEvent::PlaylistEditedElsewhere { playlist_id } => {
                let showing = self.app.borrow().sidebar_selection
                    == SidebarSelection::Playlist(playlist_id);
                if showing {
                    self.dispatch(Message::Reload);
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
                progress_only &= matches!(msg, Message::PlayerProgress { .. });
                let (effects, search_gen, account_gen) = {
                    let mut app = self.app.borrow_mut();
                    let effects = app.update(msg);
                    (effects, app.search_gen, app.account_gen)
                };
                self.workers.sync_generations(search_gen, account_gen);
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
                self.ui.render(&self.app.borrow());
                *self
                    .control_snapshot
                    .lock()
                    .expect("control snapshot lock poisoned") = Snapshot::of(&self.app.borrow());
            }
            if self.pending_messages.borrow().is_empty() {
                break;
            }
        }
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
            } => {
                self.workers
                    .fetch_playlist_entries(account_gen, view_gen, playlist_id, page_token);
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
            Effect::SetPlayerColumnVisible(visible) => {
                if visible {
                    // Reveal and lay out the player view before WebKitPlayer checks visibility.
                    self.ui.render(&self.app.borrow());
                    if let Some(content) = self.ui.window().contentView() {
                        content.layoutSubtreeIfNeeded();
                    }
                    self.player.set_host_visible(true);
                } else {
                    self.player.set_host_visible(false);
                }
            }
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
            Effect::RecreatePlayerAndCue {
                load_gen,
                entry_id: _,
                video_id,
                start_secs,
            } => {
                self.player.send(PlayerCommand::Load {
                    generation: PlayerGeneration(load_gen.0),
                    video_id,
                    start_seconds: start_secs as f64,
                    autoplay: false,
                });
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

    fn pause_before_native_modal(&self) {
        let should_pause = matches!(
            self.app.borrow().player.status,
            PlaybackStatus::Playing | PlaybackStatus::Buffering
        );
        if should_pause {
            let load_gen = {
                let mut app = self.app.borrow_mut();
                app.player.status = PlaybackStatus::Paused;
                app.player.load_gen
            };
            self.player.send(PlayerCommand::Pause {
                generation: PlayerGeneration(load_gen.0),
            });
            self.ui.render(&self.app.borrow());
        }
    }

    fn open_google_client_setup(&self, generation: AccountGeneration, error: ConfigLoadError) {
        const SETUP_URL: &str = "https://console.cloud.google.com/auth/clients/create";
        self.pause_before_native_modal();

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
        self.player.teardown();
    }
}

fn handle_player_event(event: PlayerEvent, send: &Rc<dyn Fn(Message)>) {
    match event {
        PlayerEvent::StateChanged {
            generation,
            video_id: _,
            state,
            current_time_secs,
            duration_secs,
            ..
        } => {
            let load_gen = LoadGeneration(generation.0);
            if duration_secs > 0.0 || current_time_secs > 0.0 {
                send(Message::PlayerProgress {
                    load_gen,
                    position_secs: current_time_secs,
                    duration_secs: (duration_secs > 0.0).then_some(duration_secs),
                });
            }
            let mapped = match state {
                ObservedPlaybackState::Playing => Some(PlaybackStatus::Playing),
                ObservedPlaybackState::Buffering => Some(PlaybackStatus::Buffering),
                ObservedPlaybackState::Paused | ObservedPlaybackState::Cued => {
                    Some(PlaybackStatus::Paused)
                }
                ObservedPlaybackState::Unstarted | ObservedPlaybackState::Ended => None,
            };
            if let Some(status) = mapped {
                send(Message::PlayerStateChanged { load_gen, status });
            }
        }
        PlayerEvent::Progress {
            generation,
            progress,
            ..
        } => {
            send(Message::PlayerProgress {
                load_gen: LoadGeneration(generation.0),
                position_secs: progress.current_time_secs,
                duration_secs: (progress.duration_secs > 0.0).then_some(progress.duration_secs),
            });
        }
        PlayerEvent::Ended { generation, .. } => {
            send(Message::PlayerEnded {
                load_gen: LoadGeneration(generation.0),
            });
        }
        PlayerEvent::Error {
            generation: Some(generation),
            error,
            ..
        } => {
            let load_gen = LoadGeneration(generation.0);
            if error.is_embed_blocked() || matches!(error, PlayerError::InvalidVideo { .. }) {
                send(Message::PlayerBlocked { load_gen });
            } else if !matches!(error, PlayerError::WebContentTerminated) {
                send(Message::PlayerStateChanged {
                    load_gen,
                    status: PlaybackStatus::Paused,
                });
            }
        }
        PlayerEvent::PausedForVisibility { generation, .. } => {
            send(Message::PlayerStateChanged {
                load_gen: LoadGeneration(generation.0),
                status: PlaybackStatus::Paused,
            });
        }
        PlayerEvent::WebContentProcessTerminated { .. } => {
            send(Message::PlayerWebKitExited);
        }
        PlayerEvent::WebViewCreated
        | PlayerEvent::Ready
        | PlayerEvent::Recovered { .. }
        | PlayerEvent::ExternalNavigationBlocked { .. }
        | PlayerEvent::Error {
            generation: None, ..
        } => {}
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
    if let Some(dark) = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }) {
        ns_app.setAppearance(Some(&dark));
    }

    #[cfg(debug_assertions)]
    let selftest_active = std::env::var_os("YTRUST_SELFTEST").is_some_and(|v| !v.is_empty());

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

    let player_send = Rc::clone(&send);
    let player = WebKitPlayer::new(mtm, PlayerConfig::default(), move |event| {
        handle_player_event(event, &player_send);
    })
    .map_err(|err| format!("Failed to initialize WebKitPlayer: {err:?}"))?;

    let player_view = player.view();
    let ui = Ui::new(mtm, Rc::clone(&send), &player_view);

    let controller = Rc::new(RuntimeController {
        mtm,
        app: RefCell::new(App::new(write_enabled)),
        player,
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

    let center = NSNotificationCenter::defaultCenter();
    let window_obj: &AnyObject = controller.ui.window();
    unsafe {
        center.addObserver_selector_name_object(
            &app_delegate,
            sel!(handleWindowDidMiniaturize:),
            Some(NSWindowDidMiniaturizeNotification),
            Some(window_obj),
        );
        center.addObserver_selector_name_object(
            &app_delegate,
            sel!(handleWindowDidDeminiaturize:),
            Some(NSWindowDidDeminiaturizeNotification),
            Some(window_obj),
        );
        center.addObserver_selector_name_object(
            &app_delegate,
            sel!(handleAppDidHide:),
            Some(NSApplicationDidHideNotification),
            None,
        );
        center.addObserver_selector_name_object(
            &app_delegate,
            sel!(handleAppDidUnhide:),
            Some(NSApplicationDidUnhideNotification),
            None,
        );
    }

    controller.ui.render(&controller.app.borrow());
    controller.ui.show();

    #[cfg(debug_assertions)]
    if selftest_active {
        crate::macos::selftest::start(mtm, controller.ui.window());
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

    unsafe {
        center.removeObserver(&app_delegate);
    }
    ns_app.setDelegate(None);
    MAIN_CONTROLLER.with(|slot| {
        *slot.borrow_mut() = None;
    });

    Ok(())
}
