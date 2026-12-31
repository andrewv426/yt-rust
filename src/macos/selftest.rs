mod appkit;
mod fixtures;

pub use fixtures::{FixturePlayback, fixture, fixture_song};

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, Message as _};
use objc2_app_kit::{NSAppearanceCustomization, NSApplication, NSEventModifierFlags, NSEventType, NSWindow};
use objc2_foundation::{NSSize, NSTimer, ns_string};
use objc2_quartz_core::CALayer;

use crate::app::{LoadGeneration, Message};
use crate::audio::PlayerError;
use crate::model::{Credit, PlaylistId, Song, VideoId};
use crate::queue::RepeatMode;


struct SelfTestRunner {
    mtm: MainThreadMarker,
    window: Retained<NSWindow>,
    out_dir: PathBuf,
    dispatch: Rc<dyn Fn(Message)>,
    load_gen: Rc<dyn Fn() -> LoadGeneration>,
    passed: Vec<String>,
    failed: Vec<String>,
    skipped: Vec<String>,
}

impl SelfTestRunner {
    fn new(
        mtm: MainThreadMarker,
        window: Retained<NSWindow>,
        out_dir: PathBuf,
        dispatch: Rc<dyn Fn(Message)>,
        load_gen: Rc<dyn Fn() -> LoadGeneration>,
    ) -> Self {
        Self {
            mtm,
            window,
            out_dir,
            dispatch,
            load_gen,
            passed: Vec::new(),
            failed: Vec::new(),
            skipped: Vec::new(),
        }
    }

    fn set_player_state(
        &self,
        song: Song,
        state: FixturePlayback,
        position_secs: f64,
        duration_secs: f64,
    ) -> LoadGeneration {
        fixtures::apply_player_state(
            self.dispatch.as_ref(),
            self.load_gen.as_ref(),
            song,
            state,
            position_secs,
            duration_secs,
        )
    }

    fn run_step(&mut self, name: &str, f: impl FnOnce(&mut Self) -> Result<String, String>) {
        println!("[selftest] running: {name}");
        let result = f(self);
        fixtures::set_mock_player(false);
        match result {
            Ok(detail) => {
                let line = if detail.is_empty() {
                    format!("pass {name}")
                } else {
                    format!("pass {name} ({detail})")
                };
                println!("[selftest] {line}");
                self.passed.push(line);
            }
            Err(err) => {
                let line = format!("fail {name}: {err}");
                eprintln!("[selftest] {line}");
                self.failed.push(line);
            }
        }
    }

    fn write_report(&self) {
        let mut lines = Vec::new();
        lines.extend(self.passed.iter().cloned());
        lines.extend(self.failed.iter().cloned());
        lines.extend(self.skipped.iter().cloned());
        lines.push(format!(
            "RESULT pass={} fail={} skip={}",
            self.passed.len(),
            self.failed.len(),
            self.skipped.len()
        ));
        let body = format!("{}\n", lines.join("\n"));
        if let Err(err) = fs::write(self.out_dir.join("result.txt"), body) {
            eprintln!("[selftest] failed to write result.txt: {err}");
        }
    }

    fn run_all(&mut self) {
        let app = NSApplication::sharedApplication(self.mtm);
        // the resize check leaves a small saved frame behind for the next run
        self.window.setContentSize(NSSize::new(1024.0, 680.0));
        self.window.makeKeyAndOrderFront(None);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        appkit::pump_run_loop(0.35);

        if oauth_browser_test() {
            self.run_step("Connect via the guest browser and handle denied access", Self::check_browser_sign_in);
            self.write_report();
            app.terminate(None);
            return;
        }

        self.run_step("launch search focus and signed-out state", Self::check_launch_state);
        self.run_step("search space insertion, results, and metadata", Self::check_search_results);
        self.run_step("keyboard navigation and search continuation", Self::check_search_navigation_and_continuation);
        self.run_step("artist and album pages from matches and row links", Self::check_catalog_navigation);
        self.run_step("empty search and network error retry", Self::check_empty_and_error_retry);
        self.run_step("playback, queue, transport, and visibility", Self::check_playback_and_queue);
        self.run_step("account sign-in cancel/connect and playlist edits", Self::check_account_and_playlists);
        self.run_step("minimum resize, rail mode, and accessibility", Self::check_resize_and_accessibility);
        self.run_step("Home from the View menu and play from a row", Self::check_home_shelves);
        self.run_step("search suggestions, keyboard navigation, and slash shortcut", Self::check_search_suggestions);
        self.run_step("Add to playlist picker short and long states", Self::check_add_to_playlist_pickers);
        self.run_step("context menus with mouse and keyboard", Self::check_context_menus);
        self.run_step("player strip states", Self::check_player_strip_states);
        self.run_step("listening room, queue column, and keyboard reorder", Self::check_room_and_queue_ui);
        self.run_step("room flight, mid-flight reversal, resize, and track slides", Self::check_room_motion);
        self.run_step("panel spring, quick toggle, and queue drag auto-scroll", Self::check_panels_motion);
        self.run_step("cover accent, paused drain, morph flight, focus ring, and selection", Self::check_accent_and_focus);
        self.run_step("live appearance switch updates layers, room, picker, and suggestions", Self::check_live_appearance_switch);
        // ends with an expired account, so nothing that edits playlists can follow it
        self.run_step("page states, banner, scrolled header, and reconnect states", Self::check_page_states);

        self.write_report();
        app.terminate(None);
    }

    fn check_browser_sign_in(&mut self) -> Result<String, String> {
        let account = appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.account")
            .ok_or("missing Connect button")?;
        if !appkit::extract_text(&account).contains("Connect") {
            return Err("expected to start signed out".into());
        }
        appkit::click_control(&account)?;
        appkit::wait_until("browser denial returned to the app", Duration::from_secs(45), || {
            let denied = appkit::find_visible_view_by_id(self.mtm, &self.window, "banner")
                .is_some_and(|banner| appkit::extract_text(&banner).contains("access_denied"));
            denied && appkit::extract_text(&account).contains("Connect")
        })?;
        Ok("signed out after the loopback callback".into())
    }

    fn check_launch_state(&mut self) -> Result<String, String> {
        if !self.window.isVisible() {
            return Err("main window is not visible".to_string());
        }
        let want_dark = match std::env::var("YTRUST_SELFTEST_APPEARANCE").as_deref() {
            Ok("light") => false,
            Ok("dark") => true,
            _ => {
                let app_look = NSApplication::sharedApplication(self.mtm)
                    .effectiveAppearance()
                    .name()
                    .to_string();
                app_look.contains("Dark")
            }
        };
        let is_dark = appkit::is_dark_appearance(&self.window);
        if is_dark != want_dark {
            let expected = if want_dark { "DarkAqua" } else { "Aqua" };
            let actual = self.window.effectiveAppearance().name().to_string();
            return Err(format!("expected window appearance {expected}, got {actual}"));
        }
        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing visible search.field")?;
        if !appkit::is_view_focused(&self.window, &search_field) {
            return Err("search.field is not first responder at launch".to_string());
        }
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions").is_some() {
            return Err("search.suggestions should not open on its own at launch".to_string());
        }
        appkit::wait_until("Home shelves at launch", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "home.song.yBLebDvxH_U").is_some()
        })?;
        let first_row = appkit::find_visible_view_by_id(self.mtm, &self.window, "home.song.yBLebDvxH_U")
            .ok_or("missing the first Trending row")?;
        let row_text = appkit::extract_text(&first_row);
        if !row_text.contains("LA NOCHE PERFECTA") {
            return Err(format!("unexpected first Trending row: '{row_text}'"));
        }

        if appkit::find_visible_view_by_id(self.mtm, &self.window, "library.connect").is_some() {
            return Err("expected a single signed-out Connect button".to_string());
        }
        let account_buttons: Vec<_> = appkit::find_views_by_id(self.mtm, &self.window, "topbar.account")
            .into_iter()
            .filter(|v| appkit::is_view_effectively_visible(v))
            .collect();
        if account_buttons.len() != 1 {
            return Err(format!("expected 1 visible topbar.account button, got {}", account_buttons.len()));
        }
        if !appkit::extract_text(&account_buttons[0]).contains("Connect") {
            return Err("signed-out account button does not read 'Connect'".to_string());
        }
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.home").is_none() {
            return Err("missing visible topbar.home".to_string());
        }

        if appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_some() {
            return Err("player.pane should be hidden at launch".to_string());
        }
        if !appkit::find_webkit_views(self.mtm, &self.window).is_empty() {
            return Err("WKWebView should not exist before playback".to_string());
        }

        for id in [
            "transport.previous",
            "transport.playPause",
            "transport.next",
            "transport.shuffle",
            "transport.repeat",
            "transport.seek",
        ] {
            let view = appkit::find_view_by_id(self.mtm, &self.window, id)
                .ok_or_else(|| format!("missing {id}"))?;
            if appkit::control_is_enabled(&view)? {
                return Err(format!("{id} should be disabled while queue is empty"));
            }
        }

        let shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "01-launch-signed-out.png",
        )?;
        Ok(shot)
    }

    fn check_search_results(&mut self) -> Result<String, String> {
        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;
        appkit::focus_view(&self.window, &search_field);

        // S-8: typing a space in search.field inserts text without triggering playback.
        appkit::set_text_field_value(&self.window, &search_field, " ")?;
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_some() {
            return Err("space in search.field unexpectedly opened player.pane".to_string());
        }

        // S-2: submit query and check header + table rows.
        appkit::submit_search_field(&self.window, &search_field, "daft punk")?;

        appkit::wait_until("search results loaded", Duration::from_secs(5), || {
            let Some(table_view) = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
            else {
                return false;
            };
            appkit::resolve_table_view(&table_view)
                .is_some_and(|t| appkit::table_row_count(&t) > 0)
        })?;

        let table_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
            .ok_or("missing content.table")?;
        let table = appkit::resolve_table_view(&table_view)
            .ok_or("content.table is not an NSTableView")?;
        let rows = appkit::table_row_count(&table);
        let row0 = appkit::table_row_text(&table, 0);
        if row0.trim().is_empty() {
            return Err("first search result row rendered empty text".to_string());
        }

        let shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "02-search-results.png",
        )?;
        Ok(format!("rows={rows}, row0='{row0}', {shot}"))
    }

    fn check_search_navigation_and_continuation(&mut self) -> Result<String, String> {
        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;
        appkit::focus_view(&self.window, &search_field);

        // First Esc clears the submitted text (suggestions closed), then Down on an empty signed-out field enters the table.
        appkit::send_key_event(&self.window, "\u{1b}", 53, NSEventModifierFlags::empty())?;
        appkit::send_key_event(&self.window, "\u{F701}", 125, NSEventModifierFlags::empty())?;

        let table_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
            .ok_or("missing content.table")?;
        let table = appkit::resolve_table_view(&table_view)
            .ok_or("content.table is not an NSTableView")?;

        let initial_rows = appkit::table_row_count(&table);
        if initial_rows == 0 {
            return Err("search table empty before continuation".to_string());
        }
        if table.selectedRow() != 0 || !appkit::is_view_focused(&self.window, &table) {
            return Err("Down Arrow did not focus and select the first result".into());
        }

        // Scroll to bottom to trigger continuation load (S-4).
        appkit::scroll_table_to_last_row(&table)?;
        appkit::wait_until("search continuation rows", Duration::from_secs(5), || {
            appkit::table_row_count(&table) > initial_rows
        })?;
        let after_rows = appkit::table_row_count(&table);
        Ok(format!("rows {initial_rows} -> {after_rows}"))
    }

    fn check_catalog_navigation(&mut self) -> Result<String, String> {
        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;
        appkit::submit_search_field(&self.window, &search_field, "daft punk")?;
        appkit::wait_until("artist match above the songs", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "search.match.0")
                .is_some_and(|b| appkit::extract_text(&b).contains("Daft Punk"))
        })?;
        let matches_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "02a-search-matches.png",
        )?;

        let artist_match = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.match.0")
            .ok_or("missing search.match.0")?;
        appkit::click_control(&artist_match)?;
        let artist_rows = self.wait_for_catalog("Artist", "Daft Punk", 8)?;
        let table = self.content_table()?;
        if !appkit::table_row_text(&table, 0).contains("Instant Crush") {
            return Err(format!("artist page row 0: '{}'", appkit::table_row_text(&table, 0)));
        }
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "02b-artist-page.png")?;

        let back = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.back")
            .ok_or("missing content.back")?;
        appkit::click_control(&back)?;
        appkit::wait_until("search results back with matches", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "search.match.0")
                .is_some_and(|b| appkit::extract_text(&b).contains("Daft Punk"))
                && self.content_table().is_ok_and(|t| appkit::table_row_count(&t) > 0)
        })?;

        let table = self.content_table()?;
        let row = (0..appkit::table_row_count(&table))
            .find(|&r| appkit::table_row_text(&table, r).contains("Harder, Better"))
            .ok_or("no Harder, Better, Faster, Stronger row")?;
        let album_col = table.columnWithIdentifier(objc2_foundation::ns_string!("album"));
        let cell = table
            .viewAtColumn_row_makeIfNecessary(album_col, row as isize, true)
            .ok_or("missing album cell")?;
        let album_link = find_descendant_by_id(&cell, "track.album").ok_or("missing track.album link")?;
        if !appkit::extract_text(&album_link).contains("Discovery") {
            return Err(format!("album link reads '{}'", appkit::extract_text(&album_link)));
        }
        appkit::click_control(&album_link)?;
        self.wait_for_catalog("Album", "Discovery", 14)?;
        let table = self.content_table()?;
        let expected = [
            "One More Time", "Aerodynamic", "Digital Love", "Harder, Better, Faster, Stronger",
            "Crescendolls", "Nightvision", "Superheroes", "High Life", "Something About Us",
            "Voyager", "Veridis Quo", "Short Circuit", "Face to Face", "Too Long",
        ];
        for (i, title) in expected.iter().enumerate() {
            table.scrollRowToVisible(i as isize);
            appkit::pump_run_loop(0.08);
            let text = appkit::table_row_text(&table, i);
            if !text.contains(title) {
                return Err(format!("album row {i} should be '{title}', got '{text}'"));
            }
        }
        table.scrollRowToVisible(0);
        appkit::pump_run_loop(0.08);
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "02c-album-page.png")?;

        let artist_col = table.columnWithIdentifier(objc2_foundation::ns_string!("artist"));
        let cell = table
            .viewAtColumn_row_makeIfNecessary(artist_col, 0, true)
            .ok_or("missing artist cell")?;
        let artist_link = find_descendant_by_id(&cell, "track.artist").ok_or("missing track.artist link")?;
        appkit::click_control(&artist_link)?;
        self.wait_for_catalog("Artist", "Daft Punk", 8)?;
        appkit::invoke_menu_item_by_title(self.mtm, &["Back"])?;
        self.wait_for_catalog("Album", "Discovery", 14)?;
        appkit::invoke_menu_item_by_title(self.mtm, &["Back"])?;
        appkit::wait_until("search results after two Backs", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.back").is_none()
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "search.match.0").is_some()
                && self.content_table().is_ok_and(|t| appkit::table_row_count(&t) > 0)
        })?;
        appkit::submit_search_field(&self.window, &search_field, "discovery daft punk")?;
        appkit::wait_until("album match without song results", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "search.match.0")
                .is_some_and(|button| appkit::extract_text(&button).contains("Discovery"))
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table").is_none()
        })?;
        let album_match = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.match.0")
            .ok_or("missing Discovery search match")?;
        appkit::click_control(&album_match)?;
        self.wait_for_catalog("Album", "Discovery", 14)?;
        appkit::invoke_menu_item_by_title(self.mtm, &["Back"])?;
        Ok(format!("artist rows={artist_rows}, album rows=14 in order, {matches_shot}"))
    }

    fn content_table(&self) -> Result<Retained<objc2_app_kit::NSTableView>, String> {
        let view = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
            .ok_or("missing content.table")?;
        appkit::resolve_table_view(&view).ok_or_else(|| "content.table is not an NSTableView".to_string())
    }

    fn wait_for_catalog(&self, kind: &str, title: &str, rows: usize) -> Result<usize, String> {
        let expected_play = format!("Play {}", kind.to_lowercase());
        appkit::wait_until(&format!("{kind} page for {title}"), Duration::from_secs(5), || {
            let header = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.header")
                .map(|h| appkit::extract_text(&h))
                .unwrap_or_default();
            let play_label = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.play")
                .and_then(|v| objc2_app_kit::NSAccessibility::accessibilityLabel(&*v))
                .map(|s| s.to_string())
                .unwrap_or_default();
            play_label == expected_play
                && header.contains(title)
                && self.content_table().is_ok_and(|t| appkit::table_row_count(&t) == rows)
        })?;
        Ok(rows)
    }

    fn check_empty_and_error_retry(&mut self) -> Result<String, String> {
        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;

        // S-6: empty result state.
        appkit::submit_search_field(&self.window, &search_field, "qqxzv zzkkjw 0000")?;
        appkit::wait_until("empty search state", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.state.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("No songs found"))
        })?;

        // S-7: network error state then Try Again button.
        appkit::submit_search_field(&self.window, &search_field, "error-once")?;
        appkit::wait_until("search network error state", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.state.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("YouTube Music"))
        })?;
        let retry_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.state.action")
            .ok_or("missing Try again button content.state.action")?;
        appkit::click_control(&retry_btn)?;

        appkit::wait_until("search retry loaded results", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
                .and_then(|v| appkit::resolve_table_view(&v))
                .is_some_and(|t| appkit::table_row_count(&t) > 0)
        })?;
        Ok("empty + retry ok".to_string())
    }

    fn check_playback_and_queue(&mut self) -> Result<String, String> {
        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;
        appkit::submit_search_field(&self.window, &search_field, "playable")?;

        appkit::wait_until("playable search results", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
                .and_then(|v| appkit::resolve_table_view(&v))
                .is_some_and(|t| appkit::table_row_count(&t) >= 4)
        })?;

        let table_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
            .ok_or("missing content.table")?;
        let table = appkit::resolve_table_view(&table_view)
            .ok_or("content.table is not NSTableView")?;

        let result_count = appkit::table_row_count(&table);

        // P-1: double-click row 0 ("YouTube Developers Live" / M7lc1UVf-VE) opens neither room nor queue.
        appkit::double_click_table_row(&table, 0)?;
        appkit::pump_run_loop(0.2);
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_some() {
            return Err("double-clicking a song unexpectedly opened player.pane".to_string());
        }
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.table").is_some() {
            return Err("double-clicking a song unexpectedly opened queue.table".to_string());
        }

        let bar_title = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.title")
            .ok_or("missing bar.title")?;
        if !appkit::extract_text(&bar_title).contains("YouTube Developers Live") {
            return Err(format!("bar title mismatch: '{}'", appkit::extract_text(&bar_title)));
        }
        let bar_art = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.artwork")
            .ok_or("missing bar.artwork")?;
        appkit::click_control(&bar_art)?;
        appkit::wait_until("player.pane and player.artwork visible", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_some()
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "player.artwork").is_some()
        })?;
        let player_title = appkit::find_visible_view_by_id(self.mtm, &self.window, "player.title")
            .ok_or("missing player.title")?;
        if !appkit::extract_text(&player_title).contains("YouTube Developers Live") {
            return Err(format!("player title mismatch: '{}'", appkit::extract_text(&player_title)));
        }
        let close_room = appkit::find_visible_view_by_id(self.mtm, &self.window, "player.close")
            .ok_or("missing player.close")?;
        appkit::click_control(&close_room)?;
        appkit::wait_until("player.pane closed", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_none()
        })?;

        // Wait for live audio to begin and advance elapsed time, or for the no-device notice
        // that a guest booted with --no-audio shows instead.
        let no_device = || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.notice.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("No audio output device"))
        };
        appkit::wait_until("live audio playback advancing", Duration::from_secs(25), || {
            if no_device() {
                return true;
            }
            let play_pause = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.playPause");
            let elapsed = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.elapsed");
            let is_playing = play_pause.is_some_and(|v| {
                appkit::extract_text(&v).to_lowercase().contains("pause")
            });
            let elapsed_nonzero = elapsed.is_some_and(|v| {
                let txt = appkit::extract_text(&v);
                let head = txt.split(" / ").next().unwrap_or(&txt);
                !head.is_empty() && head != "0:00" && head != "—"
            });
            is_playing && elapsed_nonzero
        })?;
        let has_output = !no_device();
        if !has_output {
            self.skipped.push(
                "skip live audio, seek and background playback: guest has no audio output device"
                    .to_string(),
            );
        }

        // P-2: Queue rows 1 and 2 (Add to Queue), then Play Next on row 3 via Song menu.
        appkit::focus_view(&self.window, &table);
        appkit::select_table_row(&table, 1)?;
        appkit::invoke_menu_item_by_title(self.mtm, &["Add to Queue"])?;
        appkit::select_table_row(&table, 2)?;
        appkit::invoke_menu_item_by_title(self.mtm, &["Add to Queue"])?;
        appkit::select_table_row(&table, 3)?;
        appkit::invoke_menu_item_by_title(self.mtm, &["Play Next"])?;

        let toggle_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.playerToggle")
            .ok_or("missing bar.playerToggle")?;
        appkit::click_control(&toggle_btn)?;
        let expected_up = result_count + 2;
        appkit::wait_until("queue.header visible with upcoming count", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.header")
                .is_some_and(|v| appkit::extract_text(&v).contains(&expected_up.to_string()))
        })?;

        let queue_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.table")
            .ok_or("missing queue.table")?;
        let queue_table = appkit::resolve_table_view(&queue_view)
            .ok_or("queue.table is not NSTableView")?;
        let expected_queue_count = result_count + 3;
        let queue_count = appkit::table_row_count(&queue_table);
        if queue_count != expected_queue_count {
            return Err(format!("expected {expected_queue_count} queue rows, got {queue_count}"));
        }
        let q1 = appkit::table_row_text(&queue_table, 1);
        if !q1.contains("Back In Black") {
            return Err(format!("Play Next did not place row 3 at index 1 (got '{q1}')"));
        }

        let play_button = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.playPause")
            .ok_or("missing transport")?;
        let search_rect = appkit::view_frame_in_window(&search_field);
        let play_rect = appkit::view_frame_in_window(&play_button);
        if play_rect.origin.y > 72.0 || search_rect.origin.y <= play_rect.origin.y + play_rect.size.height {
            return Err(format!("transport moved over the search bar during playback: {play_rect:?}"));
        }
        let shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "03-now-playing.png",
        )?;

        // P-3: Next and Previous transport buttons.
        let next_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.next")
            .ok_or("missing transport.next")?;
        appkit::click_control(&next_btn)?;
        appkit::wait_until("Next advanced to Back In Black", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("Back In Black"))
        })?;

        let prev_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.previous")
            .ok_or("missing transport.previous")?;
        appkit::click_control(&prev_btn)?;
        appkit::wait_until("Previous returned to YouTube Developers Live", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("YouTube Developers Live"))
        })?;

        let is_playing = |mtm, window: &NSWindow| {
            appkit::find_view_by_id(mtm, window, "transport.playPause")
                .is_some_and(|v| appkit::extract_text(&v).to_lowercase().contains("pause"))
        };
        // Space toggles play/pause wherever focus is, except while typing in the search field.
        {
            let playing = || is_playing(self.mtm, &self.window);
            let focus_targets = [
                ("table", table_view.clone()),
                ("seek slider", appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.seek")
                    .ok_or("missing transport.seek")?),
                ("next button", appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.next")
                    .ok_or("missing transport.next")?),
            ];
            for (name, view) in focus_targets {
                appkit::focus_view(&self.window, &view);
                let before = playing();
                appkit::send_app_key_event(self.mtm, &self.window, " ", 49, NSEventModifierFlags::empty())?;
                if playing() == before {
                    return Err(format!("Space did not toggle playback with {name} focused"));
                }
                appkit::send_app_key_event(self.mtm, &self.window, " ", 49, NSEventModifierFlags::empty())?;
                if playing() != before {
                    return Err(format!("second Space did not restore playback with {name} focused"));
                }
            }
        }

        // Cmd+Right and Cmd+Left skip tracks from the keyboard.
        let bar_title = |mtm, window: &NSWindow| {
            appkit::find_visible_view_by_id(mtm, window, "bar.title")
                .map(|v| appkit::extract_text(&v))
                .unwrap_or_default()
        };
        appkit::focus_view(&self.window, &table_view);
        appkit::send_app_key_event(self.mtm, &self.window, "\u{F703}", 124, NSEventModifierFlags::Command)?;
        if !bar_title(self.mtm, &self.window).contains("Back In Black") {
            return Err("Cmd+Right did not skip to the next track".to_string());
        }
        appkit::send_app_key_event(self.mtm, &self.window, "\u{F702}", 123, NSEventModifierFlags::Command)?;
        if !bar_title(self.mtm, &self.window).contains("YouTube Developers Live") {
            return Err("Cmd+Left did not return to the previous track".to_string());
        }

        // Toggle shuffle and repeat buttons.
        let shuffle_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.shuffle")
            .ok_or("missing transport.shuffle")?;
        appkit::click_control(&shuffle_btn)?;
        let repeat_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.repeat")
            .ok_or("missing transport.repeat")?;
        appkit::click_control(&repeat_btn)?;

        if has_output {
            // P-6: Seek slider to 50% once playing.
            appkit::wait_until("playing before seek", Duration::from_secs(15), || {
                is_playing(self.mtm, &self.window)
            })?;
            let seek_slider = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.seek")
                .ok_or("missing transport.seek")?;
            appkit::set_slider_fraction(&seek_slider, 0.5)?;
            appkit::pump_run_loop(0.6);
        }

        // P-7: audio keeps playing with the queue column closed and the window minimized.
        let toggle_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.playerToggle")
            .ok_or("missing bar.playerToggle")?;
        appkit::click_control(&toggle_btn)?;
        appkit::wait_until("queue.table hidden after toggle", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.table").is_none()
        })?;
        appkit::pump_run_loop(1.0);
        if has_output && !is_playing(self.mtm, &self.window) {
            return Err("playback stopped when queue column closed".to_string());
        }

        appkit::click_control(&toggle_btn)?;
        appkit::wait_until("queue.table reopened", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.table").is_some()
        })?;

        self.window.miniaturize(None);
        appkit::pump_run_loop(1.5);
        let kept_playing = is_playing(self.mtm, &self.window);
        self.window.deminiaturize(None);
        self.window.makeKeyAndOrderFront(None);
        appkit::pump_run_loop(0.3);
        if has_output && !kept_playing {
            return Err("playback stopped when the window was minimized".to_string());
        }

        // Clear queue -> single-line empty state and disabled transport.
        appkit::invoke_menu_item_by_title(self.mtm, &["Clear Queue"])?;
        appkit::wait_until("queue.empty visible after clear", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.empty").is_some()
        })?;
        Ok(shot)
    }

    fn check_account_and_playlists(&mut self) -> Result<String, String> {
        if let Some(close) = appkit::find_visible_view_by_id(self.mtm, &self.window, "player.close") {
            appkit::click_control(&close)?;
        }
        // A-2 step 1: Click topbar.account -> SigningIn -> Cancel.
        let connect_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.account")
            .ok_or("missing topbar.account")?;
        appkit::click_control(&connect_btn)?;
        appkit::wait_until("signing-in cancel state", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.account")
                .is_some_and(|v| appkit::extract_text(&v).contains("Cancel"))
        })?;
        let cancel_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.account")
            .ok_or("missing Cancel button topbar.account")?;
        appkit::click_control(&cancel_btn)?;
        appkit::wait_until("returned to signed-out card", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.account")
                .is_some_and(|v| appkit::extract_text(&v).contains("Connect"))
        })?;

        // A-2 step 2: Connect for real against fixture account.
        let connect_btn2 = appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.account")
            .ok_or("missing topbar.account")?;
        appkit::click_control(&connect_btn2)?;
        appkit::wait_until("connected library playlists loaded", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(
                self.mtm,
                &self.window,
                "library.playlist.PL_DRIVE_001",
            )
            .is_some()
        })?;

        // Select Drive playlist and verify entries, then click search.field (S-9).
        appkit::select_table_row_by_cell_id(
            self.mtm,
            &self.window,
            "library.panel",
            "library.playlist.PL_DRIVE_001",
        )?;
        appkit::wait_until("Drive playlist entries loaded", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.header")
                .is_some_and(|v| appkit::extract_text(&v).contains("Drive"))
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
                    .and_then(|v| appkit::resolve_table_view(&v))
                    .is_some_and(|t| appkit::table_row_count(&t) >= 3)
        })?;

        let drive_title = || {
            let table = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
                .and_then(|view| appkit::resolve_table_view(&view))?;
            let column = table.columnWithIdentifier(objc2_foundation::ns_string!("title"));
            table.viewAtColumn_row_makeIfNecessary(column, 0, false)?.subviews().firstObject()
        };
        let original_title = drive_title().ok_or("missing first Drive title view")?;
        // S-9: clicking search.field keeps the playlist open, and Return shows the results.
        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;
        for how in ["click", "menu"] {
            self.window.makeFirstResponder(None);
            if how == "click" {
                appkit::click_view_at_fraction(self.mtm, &self.window, &search_field, 0.5, 0.5)?;
            } else {
                appkit::invoke_menu_item_by_title(self.mtm, &["Search"])?;
            }
            appkit::pump_run_loop(0.3);
            if !appkit::is_view_focused(&self.window, &search_field) {
                return Err(format!("search.field has no focus after {how}"));
            }
            if !appkit::find_visible_view_by_id(self.mtm, &self.window, "content.header")
                .is_some_and(|v| appkit::extract_text(&v).contains("Drive"))
            {
                return Err(format!("focusing search.field by {how} left the open playlist"));
            }
        }
        appkit::submit_search_field(&self.window, &search_field, "playable")?;
        appkit::wait_until("search results after Return", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.header").is_none()
                && self.content_table().is_ok_and(|t| {
                    appkit::table_row_count(&t) > 0
                        && appkit::table_row_text(&t, 0).contains("YouTube Developers Live")
                })
        })?;

        let reads = fixtures::first_page_reads();
        appkit::select_table_row_by_cell_id(
            self.mtm, &self.window, "library.panel", "library.playlist.PL_DRIVE_001",
        )?;
        appkit::wait_until("cached Drive rows visible", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.header")
                .is_some_and(|v| appkit::extract_text(&v).contains("Drive"))
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
                    .and_then(|v| appkit::resolve_table_view(&v))
                    .is_some_and(|t| appkit::table_row_count(&t) >= 3)
        })?;
        let restored_title = drive_title().ok_or("missing restored Drive title view")?;
        if !std::ptr::eq(&*original_title, &*restored_title) {
            return Err("reopening Drive rebuilt its first title and artwork view".into());
        }
        if fixtures::first_page_reads() != reads {
            return Err("reopening Drive issued another playlist request".into());
        }

        let drive_table = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
            .and_then(|view| appkit::resolve_table_view(&view))
            .ok_or("missing cached Drive table")?;
        appkit::select_table_row(&drive_table, 0)?;
        fixtures::swap_drive_duplicates();
        appkit::invoke_menu_item_by_title(self.mtm, &["Reload"])?;
        appkit::wait_until("selection follows reordered occurrence", Duration::from_secs(3), || {
            drive_table.selectedRow() == 1
        })?;

        // A-3: Create new playlist via library.new button + sheet.
        let new_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "library.new")
            .ok_or("missing library.new")?;
        appkit::click_control(&new_btn)?;
        appkit::wait_until("new playlist sheet open", Duration::from_secs(3), || {
            appkit::find_view_by_id(self.mtm, &self.window, "sheet.newPlaylist.name").is_some()
                && appkit::find_view_by_id(self.mtm, &self.window, "sheet.newPlaylist.create")
                    .is_some()
        })?;
        let name_field = appkit::find_view_by_id(self.mtm, &self.window, "sheet.newPlaylist.name")
            .ok_or("missing sheet.newPlaylist.name")?;
        appkit::set_text_field_value(&self.window, &name_field, "Late night")?;
        appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "07-dialog-new-playlist.png",
        )?;

        appkit::set_text_field_value(&self.window, &name_field, "fail-create")?;
        let create_btn = appkit::find_view_by_id(self.mtm, &self.window, "sheet.newPlaylist.create")
            .ok_or("missing sheet.newPlaylist.create")?;
        appkit::click_control(&create_btn)?;
        appkit::wait_until("new playlist error shown under field", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "sheet.newPlaylist")
                .is_some_and(|v| {
                    descendant_text(&v).contains("Couldn't create the playlist.")
                })
        })?;
        if !appkit::is_view_focused(&self.window, &name_field) {
            return Err("name field lost focus after failed playlist create".into());
        }
        appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "08-dialog-new-playlist-error.png",
        )?;

        appkit::set_text_field_value(&self.window, &name_field, "Road Trip")?;
        appkit::click_control(&create_btn)?;

        appkit::wait_until("new playlist selected and empty", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.state.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("This playlist is empty"))
        })?;

        // Find created playlist row ID.
        let created_row = appkit::find_views_with_prefix(self.mtm, &self.window, "library.playlist.PL_CREATED_")
            .into_iter()
            .next()
            .ok_or("new playlist row did not appear in library")?;
        let created_id = appkit::view_identifier(&created_row)
            .ok_or("missing identifier on created playlist row")?
            .trim_start_matches("library.playlist.")
            .to_string();

        // A-4: Add same search result twice to the new playlist and verify both rows exist.
        appkit::focus_view(&self.window, &search_field);
        appkit::submit_search_field(&self.window, &search_field, "playable")?;
        appkit::wait_until("search rows visible for playlist add", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
                .and_then(|v| appkit::resolve_table_view(&v))
                .is_some_and(|t| appkit::table_row_count(&t) > 0)
        })?;

        // Drive Add to Playlist menu item on the Road Trip destination.
        let table_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
            .ok_or("missing content.table")?;
        let table = appkit::resolve_table_view(&table_view)
            .ok_or("content.table is not NSTableView")?;
        appkit::focus_view(&self.window, &table);
        appkit::select_table_row(&table, 0)?;
        appkit::invoke_menu_item_by_title(self.mtm, &["Road Trip"])?;
        appkit::pump_run_loop(0.2);
        appkit::invoke_menu_item_by_title(self.mtm, &["Road Trip"])?;

        // Open Road Trip playlist and verify 2 duplicate occurrences.
        appkit::select_table_row_by_cell_id(
            self.mtm,
            &self.window,
            "library.panel",
            &format!("library.playlist.{created_id}"),
        )?;

        appkit::wait_until("2 duplicate occurrences in new playlist", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
                .and_then(|v| appkit::resolve_table_view(&v))
                .is_some_and(|t| appkit::table_row_count(&t) == 2)
        })?;

        let shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "04-connected-playlist.png",
        )?;

        // A-5: Select #2 and remove it, confirm dialog if shown, verify 1 row remains.
        let playlist_table = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
            .and_then(|v| appkit::resolve_table_view(&v))
            .ok_or("missing playlist table")?;
        appkit::focus_view(&self.window, &playlist_table);
        appkit::select_table_row(&playlist_table, 1)?;
        appkit::invoke_menu_item_by_title(self.mtm, &["Remove from Playlist", "Remove from Playlist…"])?;
        // If confirmation modal/sheet appeared, capture it and click Remove.
        appkit::wait_until("remove confirmation sheet", Duration::from_secs(3), || {
            self.window.attachedSheet().is_some()
        })?;
        if let Some(sheet) = self.window.attachedSheet() {
            appkit::capture_and_verify_overlay_screenshot(
                &sheet,
                &self.out_dir,
                "09-dialog-remove.png",
            )?;
            if let Some(content) = sheet.contentView() {
                click_button_titled_in_view(&content, "Remove");
            }
        }
        appkit::wait_until("1 row remains after removing #2", Duration::from_secs(5), || {
            appkit::table_row_count(&playlist_table) == 1
        })?;

        appkit::invoke_menu_item_by_title(
            self.mtm,
            &["Disconnect “Test Listener”…", "Disconnect \"Test Listener\"…"],
        )?;
        appkit::wait_until("disconnect dialog open", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "sheet.disconnect").is_some()
        })?;
        appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "10-dialog-disconnect.png",
        )?;
        let cancel_disc = appkit::find_visible_view_by_id(
            self.mtm,
            &self.window,
            "sheet.disconnect.cancel",
        )
        .ok_or("missing sheet.disconnect.cancel")?;
        appkit::click_control(&cancel_disc)?;
        appkit::wait_until("disconnect dialog closed", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "sheet.disconnect").is_none()
        })?;

        Ok(shot)
    }

    fn check_add_to_playlist_pickers(&mut self) -> Result<String, String> {
        let _ = appkit::resize_window(&self.window, 1024.0, 680.0);
        self.set_player_state(fixture_song(), FixturePlayback::Playing, 74.0, 243.0);
        let add_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.add")
            .ok_or("missing bar.add")?;
        appkit::click_control(&add_btn)?;
        appkit::wait_until("short picker popover open", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist")
                .is_some()
        })?;
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist.search")
            .is_some()
        {
            return Err("short picker should hide filter field with <= 8 playlists".into());
        }
        let short_pop =
            appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist")
                .ok_or("missing popover.addToPlaylist")?;
        let short_win = short_pop.window().ok_or("short picker has no window")?;
        let short_table =
            appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist.table")
                .ok_or("missing popover.addToPlaylist.table")?;
        if !appkit::is_view_focused(&short_win, &short_table) {
            return Err("short picker should focus playlist table".into());
        }
        let short_shot = appkit::capture_and_verify_overlay_screenshot(
            &short_win,
            &self.out_dir,
            "11-picker-short.png",
        )?;
        appkit::send_key_event(&short_win, "\u{1b}", 53, NSEventModifierFlags::empty())?;
        appkit::wait_until("short picker closed on Esc", Duration::from_secs(3), || {
            !short_win.isVisible()
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist")
                    .is_none()
        })?;
        // let popoverDidClose clear picker.is_open() before checking the menu bar
        appkit::pump_run_loop(0.35);

        fixtures::add_extra_playlists();
        appkit::invoke_menu_item_by_title(
            self.mtm,
            &["Disconnect “Test Listener”…", "Disconnect \"Test Listener\"…"],
        )?;
        appkit::wait_until("disconnect dialog open for reload", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "sheet.disconnect.confirm")
                .is_some()
        })?;
        let confirm_disc = appkit::find_visible_view_by_id(
            self.mtm,
            &self.window,
            "sheet.disconnect.confirm",
        )
        .ok_or("missing sheet.disconnect.confirm")?;
        appkit::click_control(&confirm_disc)?;
        appkit::wait_until("signed out before reconnect", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.account")
                .is_some_and(|v| appkit::extract_text(&v).contains("Connect"))
        })?;
        let connect_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.account")
            .ok_or("missing topbar.account")?;
        appkit::click_control(&connect_btn)?;
        appkit::wait_until("extra playlists loaded", Duration::from_secs(5), || {
            appkit::find_view_by_id(self.mtm, &self.window, "library.playlist.PL_EXTRA_0").is_some()
        })?;

        let add_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.add")
            .ok_or("missing bar.add after reconnect")?;
        appkit::click_control(&add_btn)?;
        appkit::wait_until("long picker filter visible", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist.search")
                .is_some()
        })?;
        let long_pop =
            appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist")
                .ok_or("missing long popover.addToPlaylist")?;
        let long_win = long_pop.window().ok_or("long picker has no window")?;
        let long_search =
            appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist.search")
                .ok_or("missing popover.addToPlaylist.search")?;
        if !appkit::is_view_focused(&long_win, &long_search) {
            return Err("long picker should focus filter field".into());
        }
        let long_shot = appkit::capture_and_verify_overlay_screenshot(
            &long_win,
            &self.out_dir,
            "12-picker-long.png",
        )?;
        appkit::send_key_event(&long_win, "\u{1b}", 53, NSEventModifierFlags::empty())?;
        appkit::wait_until("long picker closed on Esc", Duration::from_secs(3), || {
            !long_win.isVisible()
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist")
                    .is_none()
        })?;

        Ok(format!("{short_shot}, {long_shot}"))
    }

    fn wait_for_menu(&self, id: &str, open: bool) -> Result<(), String> {
        let what = format!("{id} {}", if open { "open" } else { "closed" });
        appkit::wait_until(&what, Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, id).is_some() == open
        })
    }

    fn expect_menu(&self, id: &str, titles: &[&str]) -> Result<(), String> {
        self.wait_for_menu(id, true)?;
        let shown = appkit::menu_titles(self.mtm, &self.window, id);
        if shown != titles {
            return Err(format!("{id} should list {titles:?}, got {shown:?}"));
        }
        Ok(())
    }

    fn menu_window(&self, id: &str) -> Result<Retained<NSWindow>, String> {
        appkit::find_visible_view_by_id(self.mtm, &self.window, id)
            .and_then(|v| v.window())
            .ok_or_else(|| format!("{id} has no window"))
    }

    fn menu_key(&self, chars: &str, code: u16) -> Result<(), String> {
        let window = self.menu_window("menu")?;
        appkit::send_app_key_event(self.mtm, &window, chars, code, NSEventModifierFlags::empty())
    }

    fn click_menu_item(&self, title: &str) -> Result<(), String> {
        let id = format!("menu.item.{title}");
        let item = appkit::find_visible_view_by_id(self.mtm, &self.window, &id)
            .ok_or_else(|| format!("missing {id}"))?;
        let window = item.window().ok_or("menu item has no window")?;
        let pt = appkit::point_in_window_at_fraction(&item, 0.5, 0.5);
        for kind in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
            appkit::send_app_mouse_event(self.mtm, &window, kind, pt, NSEventModifierFlags::empty())?;
        }
        Ok(())
    }

    fn hover_menu_item(&self, title: &str) -> Result<(), String> {
        let id = format!("menu.item.{title}");
        let item = appkit::find_visible_view_by_id(self.mtm, &self.window, &id)
            .ok_or_else(|| format!("missing {id}"))?;
        let window = item.window().ok_or("menu item has no window")?;
        let list = unsafe { item.superview() }.ok_or("menu item has no list")?;
        let row = appkit::view_frame_in_window(&item);
        let all = appkit::view_frame_in_window(&list);
        let fy = (row.origin.y + row.size.height * 0.5 - all.origin.y) / all.size.height;
        let pt = appkit::point_in_window_at_fraction(&list, 0.5, fy);
        appkit::move_mouse_over(&window, &list, pt)
    }

    fn check_context_menus(&mut self) -> Result<String, String> {
        const SONG_MENU: [&str; 7] = [
            "Play now", "Play next", "Add to queue", "Add to playlist", "Go to artist",
            "Go to album", "Open on YouTube",
        ];
        // a wider window would reach past the guest screen, which cuts off the screenshots
        let _ = appkit::resize_window(&self.window, 1024.0, 680.0);
        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;
        appkit::focus_view(&self.window, &search_field);
        appkit::submit_search_field(&self.window, &search_field, "playable")?;
        let find_table = || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
                .and_then(|v| appkit::resolve_table_view(&v))
        };
        appkit::wait_until("search rows for the menu", Duration::from_secs(5), || {
            find_table().is_some_and(|t| appkit::table_row_count(&t) > 2)
        })?;
        let table = find_table().ok_or("missing content.table")?;
        let queue_len = || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.table")
                .and_then(|v| appkit::resolve_table_view(&v))
                .map(|t| appkit::table_row_count(&t))
        };
        let toggle_queue = || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.playerToggle")
                .ok_or("missing bar.playerToggle".to_string())
                .and_then(|t| appkit::click_control(&t))
        };
        if queue_len().is_none() {
            toggle_queue()?;
        }
        appkit::wait_until("queue column open", Duration::from_secs(3), || queue_len().is_some())?;
        appkit::pump_run_loop(0.6);

        // a right click selects the row under it and opens the menu there
        appkit::select_table_row(&table, 0)?;
        appkit::right_click(self.mtm, &self.window, appkit::table_row_point(&table, 1))?;
        self.expect_menu("menu", &SONG_MENU)?;
        if table.selectedRow() != 1 {
            return Err(format!("right click should select row 1, got {}", table.selectedRow()));
        }
        let song_shot =
            appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "70-menu-song.png")?;

        // resting on Add to playlist opens its list, and moving to another item closes it
        self.hover_menu_item("Add to playlist")?;
        self.wait_for_menu("menu.submenu", true)?;
        let listed = appkit::menu_titles(self.mtm, &self.window, "menu.submenu");
        if listed.first().map(String::as_str) != Some("Drive")
            || listed.last().map(String::as_str) != Some("New playlist…")
        {
            return Err(format!("the playlist submenu lists {listed:?}"));
        }
        self.hover_menu_item("Focus")?;
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "71-menu-playlists.png")?;
        self.hover_menu_item("Play next")?;
        self.wait_for_menu("menu.submenu", false)?;

        // Return runs the selected item, not Play Now from the menu bar
        let before = queue_len().ok_or("queue closed")?;
        self.menu_key("\u{f701}", 125)?;
        self.menu_key("\r", 36)?;
        self.wait_for_menu("menu", false)?;
        appkit::wait_until("Add to queue by keyboard", Duration::from_secs(3), || {
            queue_len() == Some(before + 1)
        })?;
        if !self.window.isKeyWindow() {
            return Err("the main window should be key again after a menu closes".into());
        }

        // Right enters the submenu, Left leaves it, Escape closes everything
        let ctrl = NSEventModifierFlags::Control;
        let row_pt = appkit::table_row_point(&table, 2);
        appkit::send_app_mouse_event(self.mtm, &self.window, NSEventType::LeftMouseDown, row_pt, ctrl)?;
        self.expect_menu("menu", &SONG_MENU)?;
        self.menu_key("a", 0)?;
        self.menu_key("d", 2)?;
        self.menu_key("\u{f701}", 125)?;
        self.menu_key("\u{f703}", 124)?;
        self.wait_for_menu("menu.submenu", true)?;
        self.menu_key("\u{f702}", 123)?;
        self.wait_for_menu("menu.submenu", false)?;
        self.menu_key("\u{1b}", 53)?;
        self.wait_for_menu("menu", false)?;

        // a click elsewhere only closes the menu
        appkit::right_click(self.mtm, &self.window, row_pt)?;
        self.wait_for_menu("menu", true)?;
        let other_row = appkit::table_row_point(&table, 0);
        appkit::send_app_mouse_event(
            self.mtm, &self.window, NSEventType::LeftMouseDown, other_row, NSEventModifierFlags::empty(),
        )?;
        self.wait_for_menu("menu", false)?;
        if table.selectedRow() != 2 {
            return Err("a click that closes a menu should not select a row".into());
        }

        // the queue's menu, near the window's right edge
        let queue = appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.table")
            .and_then(|v| appkit::resolve_table_view(&v))
            .ok_or("missing queue.table")?;
        let before = appkit::table_row_count(&queue);
        appkit::right_click(self.mtm, &self.window, appkit::table_row_point(&queue, before - 1))?;
        self.expect_menu("menu", &["Play now", "Add to playlist", "Remove from queue", "Open on YouTube"])?;
        self.hover_menu_item("Remove from queue")?;
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "72-menu-queue.png")?;
        self.click_menu_item("Remove from queue")?;
        self.wait_for_menu("menu", false)?;
        appkit::wait_until("Remove from queue by click", Duration::from_secs(3), || {
            queue_len() == Some(before - 1)
        })?;
        toggle_queue()?;

        // text fields: select all, then cut
        appkit::focus_view(&self.window, &search_field);
        appkit::set_text_field_value(&self.window, &search_field, "daft")?;
        let field_pt = appkit::point_in_window_at_fraction(&search_field, 0.2, 0.5);
        for (choice, left) in [("Select all", "daft"), ("Cut", "")] {
            appkit::right_click(self.mtm, &self.window, field_pt)?;
            self.expect_menu("menu", &["Cut", "Copy", "Paste", "Select all"])?;
            if choice == "Cut" {
                appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "73-menu-text.png")?;
            }
            self.click_menu_item(choice)?;
            self.wait_for_menu("menu", false)?;
            let text = search_field
                .retain()
                .downcast::<objc2_app_kit::NSTextField>()
                .map(|field| field.stringValue().to_string())
                .unwrap_or_default();
            if text != left {
                return Err(format!("after {choice} the search field reads '{text}'"));
            }
        }

        // the two buttons that open menus
        let account = appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.account")
            .ok_or("missing topbar.account")?;
        appkit::click_control(&account)?;
        self.expect_menu("menu", &["Disconnect"])?;
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "74-menu-account.png")?;
        self.menu_key("\u{1b}", 53)?;
        self.wait_for_menu("menu", false)?;

        appkit::select_table_row_by_cell_id(
            self.mtm, &self.window, "library.panel", "library.playlist.PL_DRIVE_001",
        )?;
        appkit::wait_until("playlist page open", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.more").is_some()
        })?;
        let more = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.more")
            .ok_or("missing content.more")?;
        appkit::click_control(&more)?;
        self.expect_menu("menu", &["Add to queue", "Reload", "Open on YouTube"])?;
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "75-menu-playlist.png")?;
        self.menu_key("\u{1b}", 53)?;
        self.wait_for_menu("menu", false)?;

        // a Home row stays lit while its menu is open
        appkit::invoke_menu_item_by_title(self.mtm, &["Home"])?;
        appkit::wait_until("Home rows", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "home.song.spbagny8OjM").is_some()
        })?;
        let row = appkit::find_visible_view_by_id(self.mtm, &self.window, "home.song.spbagny8OjM")
            .ok_or("missing the first Quick pick")?;
        let pt = appkit::point_in_window_at_fraction(&row, 0.4, 0.5);
        appkit::right_click(self.mtm, &self.window, pt)?;
        self.wait_for_menu("menu", true)?;
        self.hover_menu_item("Play next")?;
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "76-menu-home.png")?;
        self.menu_key("\u{1b}", 53)?;
        self.wait_for_menu("menu", false)?;
        Ok(song_shot)
    }

    fn check_home_shelves(&mut self) -> Result<String, String> {
        appkit::invoke_menu_item_by_title(self.mtm, &["Home"])?;
        appkit::wait_until("home.view after View > Home", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "home.view").is_some()
        })?;
        let first_shelf = appkit::find_visible_view_by_id(self.mtm, &self.window, "home.shelf.0")
            .ok_or("missing the first Home shelf")?;
        let first_shelf_title = appkit::extract_text(&first_shelf);
        if !first_shelf_title.contains("Quick picks") {
            return Err(format!("signed-in Home should lead with Quick picks, got '{first_shelf_title}'"));
        }
        appkit::find_visible_view_by_id(self.mtm, &self.window, "home.song.spbagny8OjM")
            .ok_or("missing the first Quick pick")?;
        let shot = appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "06-home.png")?;

        let row = appkit::find_visible_view_by_id(self.mtm, &self.window, "home.song.FPl3OLmWLCY")
            .ok_or("missing the second Trending row")?;
        appkit::press_view(&row)?;
        appkit::wait_until("bar.title shows the pressed row", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("Sazón"))
        })?;
        Ok(shot)
    }

    fn check_page_states(&mut self) -> Result<String, String> {
        if let Some(close) = appkit::find_visible_view_by_id(self.mtm, &self.window, "player.close") {
            appkit::click_control(&close)?;
        }
        let _ = appkit::resize_window(&self.window, 860.0, 640.0);
        appkit::invoke_menu_item_by_title(self.mtm, &["Home"])?;
        appkit::wait_until("home.view before loading state", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "home.view").is_some()
        })?;

        // 1. Loading skeleton stays hidden before 250 ms, then shows still shapes.
        fixtures::set_home_pending(true);
        appkit::invoke_menu_item_by_title(self.mtm, &["Reload"])?;
        appkit::pump_run_loop(0.08);
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "content.loading").is_some() {
            fixtures::set_home_pending(false);
            return Err("loading skeleton appeared before 250 ms".into());
        }
        appkit::wait_until("loading skeleton after 250 ms", Duration::from_secs(2), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.loading").is_some()
        })?;
        let loading_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "13-state-loading.png",
        )?;
        fixtures::set_home_pending(false);
        appkit::invoke_menu_item_by_title(self.mtm, &["Reload"])?;
        appkit::wait_until("home.view after loading", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "home.view").is_some()
        })?;

        // 2. Offline state.
        fixtures::set_home_error(Some(crate::app::SearchErrorKind::Network));
        appkit::invoke_menu_item_by_title(self.mtm, &["Reload"])?;
        appkit::wait_until("offline state", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.state.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("Can't reach YouTube Music"))
        })?;
        let offline_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "14-state-offline.png",
        )?;
        fixtures::set_home_error(None);
        appkit::invoke_menu_item_by_title(self.mtm, &["Reload"])?;
        appkit::wait_until("home.view after offline", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "home.view").is_some()
        })?;

        // 3. Empty playlist state.
        appkit::select_table_row_by_cell_id(
            self.mtm,
            &self.window,
            "library.panel",
            "library.playlist.PL_FOCUS_002",
        )?;
        appkit::wait_until("empty Focus playlist", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.state.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("This playlist is empty"))
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "content.state.action")
                    .is_some_and(|v| appkit::extract_text(&v).contains("Search"))
        })?;
        let empty_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "15-state-empty-playlist.png",
        )?;

        // 4. Not found playlist state.
        fixtures::set_playlist_load_error(Some((
            crate::model::PlaylistId("PL_FOCUS_002".into()),
            crate::app::PlaylistLoadError::NotFound,
        )));
        appkit::invoke_menu_item_by_title(self.mtm, &["Reload"])?;
        appkit::wait_until("playlist not found state", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.state.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("Playlist not found"))
        })?;
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "content.state.action").is_some() {
            fixtures::set_playlist_load_error(None);
            return Err("not found state should not show a retry button".into());
        }
        let not_found_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "16-state-not-found.png",
        )?;
        fixtures::set_playlist_load_error(None);

        // 5. Header scrolled away -> toolbar.title and toolbar.play appear, then hide at top.
        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;
        appkit::submit_search_field(&self.window, &search_field, "discovery daft punk")?;
        appkit::wait_until("Discovery album match", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "search.match.0")
                .is_some_and(|b| appkit::extract_text(&b).contains("Discovery"))
        })?;
        let album_match = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.match.0")
            .ok_or("missing Discovery match")?;
        appkit::click_control(&album_match)?;
        self.wait_for_catalog("Album", "Discovery", 14)?;
        let table = self.content_table()?;
        appkit::scroll_table_to_last_row(&table)?;
        appkit::wait_until("toolbar title and play after scrolling", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "toolbar.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("Discovery"))
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "toolbar.play").is_some()
        })?;
        let scrolled_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "17-state-header-scrolled.png",
        )?;
        table.scrollRowToVisible(0);
        appkit::wait_until("toolbar title hidden back at top", Duration::from_secs(2), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "toolbar.title").is_none()
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "toolbar.play").is_none()
        })?;

        // 6. Banner + reconnect state in sidebar (208 pt) and in rail (76 pt).
        appkit::select_table_row_by_cell_id(
            self.mtm,
            &self.window,
            "library.panel",
            "library.playlist.PL_DRIVE_001",
        )?;
        appkit::wait_until("Drive selected before auth expiry", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.header")
                .is_some_and(|v| appkit::extract_text(&v).contains("Drive"))
        })?;
        fixtures::set_playlist_load_error(Some((
            crate::model::PlaylistId("PL_DRIVE_001".into()),
            crate::app::PlaylistLoadError::AuthExpired,
        )));
        appkit::invoke_menu_item_by_title(self.mtm, &["Reload"])?;
        appkit::wait_until("reconnect banner and sidebar state", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "banner")
                .is_some_and(|v| appkit::extract_text(&v).contains("Reconnect"))
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "banner.action")
                    .is_some_and(|v| appkit::extract_text(&v).contains("Reconnect"))
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.account")
                    .is_some_and(|v| appkit::extract_text(&v).contains("Reconnect"))
        })?;
        fixtures::set_playlist_load_error(None);
        let banner = appkit::find_visible_view_by_id(self.mtm, &self.window, "banner")
            .ok_or("missing banner")?;
        if banner.frame().size.height > 42.0 {
            return Err(format!("banner should be one 40pt line, got {:.1}pt", banner.frame().size.height));
        }
        let banner_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "18-state-banner.png",
        )?;

        let dismiss = find_button_by_ax_label(&banner, "Dismiss")
            .ok_or("missing banner Dismiss button")?;
        appkit::click_control(&dismiss)?;
        appkit::wait_until("banner dismissed", Duration::from_secs(2), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "banner").is_none()
        })?;
        let reconnect_side_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "19-state-reconnect-sidebar.png",
        )?;

        let toggle = appkit::find_visible_view_by_id(self.mtm, &self.window, "library.toggle")
            .ok_or("missing library.toggle")?;
        appkit::click_control(&toggle)?;
        appkit::wait_until("sidebar collapsed to rail", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "library.panel")
                .is_some_and(|p| p.frame().size.width <= 80.0)
        })?;
        let rail_account = appkit::find_visible_view_by_id(self.mtm, &self.window, "topbar.account")
            .ok_or("missing topbar.account in rail")?;
        let tip = rail_account
            .toolTip()
            .map(|s| s.to_string())
            .unwrap_or_default();
        if !tip.to_lowercase().contains("expired") {
            return Err(format!("rail account tooltip should explain problem, got '{tip}'"));
        }
        let reconnect_rail_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "20-state-reconnect-rail.png",
        )?;
        let toggle_back = appkit::find_visible_view_by_id(self.mtm, &self.window, "library.toggle")
            .ok_or("missing library.toggle in rail")?;
        appkit::click_control(&toggle_back)?;
        let _ = appkit::resize_window(&self.window, 1180.0, 740.0);

        Ok(format!(
            "{loading_shot}, {offline_shot}, {empty_shot}, {not_found_shot}, {scrolled_shot}, {banner_shot}, {reconnect_side_shot}, {reconnect_rail_shot}"
        ))
    }

    fn check_search_suggestions(&mut self) -> Result<String, String> {
        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;
        let close_suggestions = || {
            appkit::send_key_event(&self.window, "\u{1b}", 53, NSEventModifierFlags::empty())
        };
        let click_in_view = |view: &objc2_app_kit::NSView| -> Result<(), String> {
            use objc2_app_kit::{NSEvent, NSEventMask, NSEventType};
            use objc2_foundation::{NSDefaultRunLoopMode, NSPoint, NSProcessInfo};
            let rect = appkit::view_frame_in_window(view);
            let pt = NSPoint::new(rect.origin.x + rect.size.width * 0.5, rect.origin.y + rect.size.height * 0.5);
            let uptime = NSProcessInfo::processInfo().systemUptime();
            let down = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                NSEventType::LeftMouseDown, pt, NSEventModifierFlags::empty(), uptime, self.window.windowNumber(), None, 0, 1, 1.0,
            ).ok_or("failed to build mouseDown event")?;
            let up = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                NSEventType::LeftMouseUp, pt, NSEventModifierFlags::empty(), uptime + 0.01, self.window.windowNumber(), None, 0, 1, 0.0,
            ).ok_or("failed to build mouseUp event")?;
            let app = NSApplication::sharedApplication(self.mtm);
            // post mouseUp first so NSTextView's mouseDown tracking loop returns instead of hanging
            app.postEvent_atStart(&up, true);
            app.sendEvent(&down);
            // drain mouseUp when the click landed outside a tracking loop (e.g. content.header)
            if let Some(leftover) = unsafe {
                app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::LeftMouseUp,
                    None,
                    NSDefaultRunLoopMode,
                    true,
                )
            } {
                app.sendEvent(&leftover);
            }
            appkit::pump_run_loop(0.15);
            Ok(())
        };

        let field_value = || {
            search_field
                .retain()
                .downcast::<objc2_app_kit::NSTextField>()
                .map(|tf| tf.stringValue().to_string())
                .unwrap_or_default()
        };

        // Ensure field is empty and suggestions start closed before clicking.
        appkit::focus_view(&self.window, &search_field);
        appkit::set_text_field_value(&self.window, &search_field, "")?;
        close_suggestions()?;
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions").is_some() {
            close_suggestions()?;
        }

        // Click in empty field -> first 4 playlists, no search row.
        click_in_view(&search_field)?;
        appkit::wait_until("empty-field playlist suggestions", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions").is_some()
        })?;
        let empty_rows = appkit::find_views_with_prefix(self.mtm, &self.window, "search.suggestion.");
        if empty_rows.is_empty() || empty_rows.len() > 4 {
            return Err(format!("expected 1..=4 playlist rows on empty field, got {}", empty_rows.len()));
        }
        for row in &empty_rows {
            if appkit::extract_text(row).contains("Search YouTube Music") {
                return Err("empty field should not show the search row".to_string());
            }
        }
        let empty_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "21-suggestions-empty.png",
        )?;

        // Type "d" -> search row, matching songs from cached playlists, and Drive playlist.
        appkit::set_text_field_value(&self.window, &search_field, "d")?;
        appkit::wait_until("typed suggestions for 'd'", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestion.0")
                .is_some_and(|v| appkit::extract_text(&v).contains("Search YouTube Music for \"d\""))
        })?;
        let mut texts = Vec::new();
        for i in 0..10 {
            let id = format!("search.suggestion.{i}");
            let Some(v) = appkit::find_visible_view_by_id(self.mtm, &self.window, &id) else {
                break;
            };
            texts.push(appkit::extract_text(&v));
        }
        if texts.len() < 3 {
            return Err(format!("expected search + song + playlist rows for 'd', got {texts:?}"));
        }
        if !texts.iter().any(|t| t.contains("One More Time")) {
            return Err(format!("missing cached song 'One More Time' for 'd': {texts:?}"));
        }
        let drive_idx = texts
            .iter()
            .position(|t| t.contains("Drive"))
            .ok_or_else(|| format!("missing playlist 'Drive' for 'd': {texts:?}"))?;
        let query_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "22-suggestions-query.png",
        )?;

        // Check popup stays inside window at minimum size 860x640.
        let min_size = appkit::resize_window(&self.window, 860.0, 640.0);
        let pop = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions")
            .ok_or("suggestions disappeared at 860x640")?;
        let pop_rect = appkit::view_frame_in_window(&pop);
        if pop_rect.origin.x < 0.0
            || pop_rect.origin.y < 0.0
            || pop_rect.origin.x + pop_rect.size.width > min_size.width + 1.0
            || pop_rect.origin.y + pop_rect.size.height > min_size.height + 1.0
        {
            return Err(format!("suggestions clipped at 860x640: {pop_rect:?}"));
        }
        let _ = appkit::resize_window(&self.window, 1180.0, 740.0);

        // First Esc closes the list and keeps the text; second Esc clears.
        close_suggestions()?;
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions").is_some() {
            return Err("first Esc did not close suggestions".to_string());
        }
        if field_value() != "d" {
            return Err(format!("first Esc did not keep query text: '{}'", field_value()));
        }

        // Down reopens with row 0 selected; Up wraps to last row, Down wraps back to 0, then move to Drive.
        appkit::send_key_event(&self.window, "\u{F701}", 125, NSEventModifierFlags::empty())?;
        if !appkit::is_view_focused(&self.window, &search_field) {
            return Err("Down arrow stole focus from search.field".to_string());
        }
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions").is_none() {
            return Err("Down arrow did not reopen suggestions".to_string());
        }
        let last_row = appkit::find_visible_view_by_id(
            self.mtm,
            &self.window,
            &format!("search.suggestion.{}", texts.len() - 1),
        )
        .ok_or("missing last suggestion row")?;
        appkit::send_key_event(&self.window, "\u{F700}", 126, NSEventModifierFlags::empty())?;
        if !objc2_app_kit::NSAccessibility::isAccessibilitySelected(&*last_row) {
            return Err("Up from row 0 did not wrap to last row".to_string());
        }
        let first_row = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestion.0")
            .ok_or("missing search.suggestion.0")?;
        appkit::send_key_event(&self.window, "\u{F701}", 125, NSEventModifierFlags::empty())?;
        if !objc2_app_kit::NSAccessibility::isAccessibilitySelected(&*first_row) {
            return Err("Down from last row did not wrap to row 0".to_string());
        }
        for _ in 0..drive_idx {
            appkit::send_key_event(&self.window, "\u{F701}", 125, NSEventModifierFlags::empty())?;
        }
        appkit::send_key_event(&self.window, "\r", 36, NSEventModifierFlags::empty())?;
        appkit::wait_until("Drive opened from suggestion Return", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "content.header")
                .is_some_and(|h| appkit::extract_text(&h).contains("Drive"))
        })?;
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions").is_some() {
            return Err("choosing a suggestion did not close the list".to_string());
        }

        // Return on a song suggestion plays it.
        appkit::focus_view(&self.window, &search_field);
        appkit::set_text_field_value(&self.window, &search_field, "da")?;
        appkit::wait_until("song suggestion for 'da'", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestion.1")
                .is_some_and(|v| appkit::extract_text(&v).contains("One More Time"))
        })?;
        // Down twice: row 0 (Search), then row 1 (One More Time).
        appkit::send_key_event(&self.window, "\u{F701}", 125, NSEventModifierFlags::empty())?;
        appkit::send_key_event(&self.window, "\u{F701}", 125, NSEventModifierFlags::empty())?;
        appkit::send_key_event(&self.window, "\r", 36, NSEventModifierFlags::empty())?;
        appkit::wait_until("One More Time playing from suggestion Return", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("One More Time"))
        })?;

        // '/' focuses search.field from table without opening suggestions or inserting '/'.
        let table = self.content_table()?;
        appkit::focus_view(&self.window, &table);
        appkit::send_app_key_event(self.mtm, &self.window, "/", 44, NSEventModifierFlags::empty())?;
        if !appkit::is_view_focused(&self.window, &search_field) {
            return Err("'/' did not focus search.field".to_string());
        }
        if field_value().contains('/') {
            return Err("'/' was inserted into search.field".to_string());
        }

        // Tab closes suggestions and moves focus away.
        appkit::set_text_field_value(&self.window, &search_field, "da")?;
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions").is_none() {
            return Err("typing 'da' did not open suggestions".to_string());
        }
        appkit::send_key_event(&self.window, "\t", 48, NSEventModifierFlags::empty())?;
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions").is_some() {
            return Err("Tab did not close suggestions".to_string());
        }

        // Second Esc clears search text when suggestions are closed.
        appkit::focus_view(&self.window, &search_field);
        close_suggestions()?;
        if !field_value().is_empty() {
            return Err(format!("Esc with suggestions closed did not clear text: '{}'", field_value()));
        }

        // Click outside closes suggestions.
        appkit::set_text_field_value(&self.window, &search_field, "dr")?;
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions").is_none() {
            return Err("typing 'dr' did not open suggestions".to_string());
        }
        let outside = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.title")
            .ok_or("missing bar.title")?;
        click_in_view(&outside)?;
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions").is_some() {
            return Err("clicking outside did not close suggestions".to_string());
        }

        Ok(format!("{empty_shot}, {query_shot}"))
    }

    fn check_resize_and_accessibility(&mut self) -> Result<String, String> {
        // only the playback step needs the network, an unplayable song would lock the room
        (self.dispatch)(Message::SetQueueOpen(false));
        (self.dispatch)(Message::ClearQueue);
        fixtures::set_mock_player(true);

        // Double-click Drive's first song; neither room nor queue opens automatically.
        let playlist_table = appkit::find_visible_view_by_id(self.mtm, &self.window, "content.table")
            .and_then(|v| appkit::resolve_table_view(&v))
            .ok_or("missing content.table")?;
        appkit::double_click_table_row(&playlist_table, 0)?;
        appkit::pump_run_loop(0.2);
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_some()
            || appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.table").is_some()
        {
            return Err("double-clicking a Drive song unexpectedly opened room or queue".into());
        }

        let bar_art = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.artwork")
            .ok_or("missing bar.artwork")?;
        appkit::click_control(&bar_art)?;
        appkit::wait_until("player.artwork visible for resize test", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.artwork").is_some()
        })?;

        // Attempt to resize smaller than minimum (700x500) to confirm 860x640 enforcement.
        let clamped = self.window.minSize();
        if clamped.width < 859.5 || clamped.height < 639.5 {
            return Err(format!(
                "window allowed shrinking below 860x640: {:.1}x{:.1}",
                clamped.width, clamped.height
            ));
        }
        let min_size = appkit::resize_window(&self.window, 860.0, 640.0);

        let artwork = appkit::find_visible_view_by_id(self.mtm, &self.window, "player.artwork")
            .ok_or("missing player.artwork at minimum size")?;
        let art_frame = artwork.frame();
        if art_frame.size.width < 159.5 || (art_frame.size.width - art_frame.size.height).abs() > 0.5 {
            return Err(format!(
                "player.artwork not a square of at least 160pt at minimum size: {:.1}x{:.1}",
                art_frame.size.width, art_frame.size.height
            ));
        }

        // Open the queue beside the room at minimum size and verify cover stays >= 160 square.
        let toggle = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.playerToggle")
            .ok_or("missing bar.playerToggle")?;
        appkit::click_control(&toggle)?;
        appkit::wait_until("queue.pane open beside room at min size", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.pane").is_some()
        })?;
        let art_with_q = appkit::find_visible_view_by_id(self.mtm, &self.window, "player.artwork")
            .ok_or("missing player.artwork with queue at min size")?
            .frame();
        if art_with_q.size.width < 159.5
            || (art_with_q.size.width - art_with_q.size.height).abs() > 0.5
        {
            return Err(format!(
                "player.artwork not a square of at least 160pt with queue: {:.1}x{:.1}",
                art_with_q.size.width, art_with_q.size.height
            ));
        }

        // Close the room and verify the sidebar folds to the 76pt rail behind the queue.
        let close = appkit::find_visible_view_by_id(self.mtm, &self.window, "player.close")
            .ok_or("missing player.close")?;
        appkit::click_control(&close)?;
        appkit::wait_until("room closed for rail check", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_none()
        })?;
        // wait for the sidebar/queue spring to settle at the minimum width
        appkit::wait_until("sidebar rail and queue settled at min width", Duration::from_secs(2), || {
            let lib_ok = appkit::find_visible_view_by_id(self.mtm, &self.window, "library.panel")
                .is_some_and(|v| v.frame().size.width <= 80.0);
            let q_ok = appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.pane")
                .is_some_and(|v| (v.frame().size.width - 296.0).abs() <= 1.0);
            lib_ok && q_ok
        })?;

        let library_panel = appkit::find_visible_view_by_id(self.mtm, &self.window, "library.panel")
            .ok_or("missing library.panel at minimum size")?;
        let lib_width = library_panel.frame().size.width;
        if lib_width > 80.0 {
            return Err(format!(
                "library.panel did not collapse to 76pt rail at minimum width (width={lib_width:.1})"
            ));
        }
        let queue_pane = appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.pane")
            .ok_or("missing queue.pane at minimum size")?;
        if (queue_pane.frame().size.width - 296.0).abs() > 1.0 {
            return Err(format!("queue.pane width is {:.1}, expected 296", queue_pane.frame().size.width));
        }

        let win_bounds = appkit::window_frame_in_screen(&self.window).size;
        for id in [
            "transport.previous",
            "transport.playPause",
            "transport.next",
            "transport.shuffle",
            "transport.repeat",
            "transport.seek",
            "transport.volume",
            "bar.playerToggle",
        ] {
            let v = appkit::find_visible_view_by_id(self.mtm, &self.window, id)
                .ok_or_else(|| format!("{id} not visible at minimum width"))?;
            let rect = appkit::view_frame_in_window(&v);
            if rect.origin.x < -1.0
                || rect.origin.y < -1.0
                || rect.origin.x + rect.size.width > win_bounds.width + 1.0
                || rect.origin.y + rect.size.height > win_bounds.height + 1.0
            {
                return Err(format!("{id} clipped outside window bounds: {rect:?}"));
            }
        }

        let ax_count = appkit::audit_accessibility(self.mtm, &self.window)?;
        let shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "05-minimum-size.png",
        )?;

        appkit::click_control(&toggle)?;
        let _ = appkit::resize_window(&self.window, 1180.0, 740.0);

        Ok(format!(
            "min={:.0}x{:.0}, art={:.0}x{:.0}, art_q={:.0}x{:.0}, rail={lib_width:.0}, ax_controls={ax_count}, {shot}",
            min_size.width,
            min_size.height,
            art_frame.size.width,
            art_frame.size.height,
            art_with_q.size.width,
            art_with_q.size.height
        ))
    }

    fn check_room_and_queue_ui(&mut self) -> Result<String, String> {
        let _ = appkit::resize_window(&self.window, 1180.0, 740.0);
        // close queue if left open
        if let Some(q) = appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.pane") {
            let _ = q;
            let t = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.playerToggle")
                .ok_or("missing bar.playerToggle")?;
            appkit::click_control(&t)?;
        }

        // seed a playing queue without network so all four screenshots show active state
        let make_song = |id: &str, title: &str, artist: &str, album: &str, dur: u64| {
            crate::model::Song {
                video_id: crate::model::VideoId(id.to_string()),
                title: title.to_string(),
                thumbnail_url: None,
                artists: vec![crate::model::Credit::unlinked(artist)],
                album: Some(crate::model::Credit::unlinked(album)),
                duration_secs: Some(dur),
            }
        };
        self.set_player_state(fixture_song(), FixturePlayback::Playing, 74.0, 243.0);
        let extra = vec![
            make_song("RQ_2", "The Less I Know the Better", "Tame Impala", "Currents", 216),
            make_song("RQ_3", "Electric Feel", "MGMT", "Oracular Spectacular", 229),
            make_song("RQ_4", "Let It Happen", "Tame Impala", "Currents", 467),
            make_song("RQ_5", "One More Time", "Daft Punk", "Discovery", 320),
            make_song("RQ_6", "Get Lucky", "Daft Punk", "Random Access Memories", 369),
        ];
        (self.dispatch)(Message::AddToQueue(extra));
        let lg = (self.load_gen)();
        (self.dispatch)(Message::PlayerStreamResolved {
            load_gen: lg,
            label: "Opus 256 kbps".to_string(),
        });
        appkit::pump_run_loop(0.25);

        // open room via menu shortcut path and confirm focus return on Esc
        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;
        appkit::focus_view(&self.window, &search_field);
        appkit::invoke_menu_item_by_title(self.mtm, &["Open Listening Room"])?;
        appkit::wait_until("room opened from menu", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_some()
        })?;
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "library.panel").is_some()
            || appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field").is_some()
        {
            return Err("sidebar or main view still visible under room".into());
        }
        let room_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "23-room.png",
        )?;

        // open queue beside room via bar.playerToggle
        let toggle = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.playerToggle")
            .ok_or("missing bar.playerToggle")?;
        appkit::click_control(&toggle)?;
        appkit::wait_until("queue open beside room", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.table").is_some()
        })?;
        let room_q_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "24-room-with-queue.png",
        )?;

        // Esc closes room and returns focus to search.field
        appkit::send_key_event(&self.window, "\u{1b}", 53, NSEventModifierFlags::empty())?;
        appkit::wait_until("room closed on Esc", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_none()
        })?;
        if !appkit::is_view_focused(&self.window, &search_field) {
            return Err("Esc from room did not restore focus to search.field".into());
        }

        // Open the queue-alone screenshot on the Drive playlist so rows fill the window.
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "library.playlist.PL_DRIVE_001")
            .is_some()
        {
            let _ = appkit::select_table_row_by_cell_id(
                self.mtm,
                &self.window,
                "library.panel",
                "library.playlist.PL_DRIVE_001",
            );
            appkit::pump_run_loop(0.2);
        }
        let queue_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "25-queue-alone.png",
        )?;

        // Keyboard reorder: select row 2 (Electric Feel), press Opt+Up, confirm it moves to row 1 and plays next.
        let q_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.table")
            .ok_or("missing queue.table")?;
        let q_table = appkit::resolve_table_view(&q_view).ok_or("queue.table not NSTableView")?;
        appkit::focus_view(&self.window, &q_table);
        appkit::select_table_row(&q_table, 2)?;
        appkit::send_key_event(&self.window, "\u{F700}", 126, NSEventModifierFlags::Option)?;
        appkit::wait_until("Opt+Up moved row 2 to row 1", Duration::from_secs(3), || {
            appkit::table_row_text(&q_table, 1).contains("Electric Feel")
        })?;
        appkit::send_key_event(&self.window, "\u{F701}", 125, NSEventModifierFlags::Option)?;
        appkit::wait_until("Opt+Down moved Electric Feel back to row 2", Duration::from_secs(3), || {
            appkit::table_row_text(&q_table, 2).contains("Electric Feel")
        })?;
        appkit::send_key_event(&self.window, "\u{F700}", 126, NSEventModifierFlags::Option)?;
        appkit::wait_until("Opt+Up placed Electric Feel next again", Duration::from_secs(3), || {
            appkit::table_row_text(&q_table, 1).contains("Electric Feel")
        })?;

        let next_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.next")
            .ok_or("missing transport.next")?;
        appkit::click_control(&next_btn)?;
        appkit::wait_until("Next played reordered song Electric Feel", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("Electric Feel"))
        })?;

        // Smallest window with queue open
        let _ = appkit::resize_window(&self.window, 860.0, 640.0);
        appkit::pump_run_loop(0.2);
        let min_q_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "26-min-window-queue.png",
        )?;

        // Big cover click closes room, and verify room fits at 860x640 with queue open.
        let bar_art = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.artwork")
            .ok_or("missing bar.artwork")?;
        appkit::click_control(&bar_art)?;
        appkit::wait_until("room opened from bar.artwork", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_some()
        })?;
        let min_room_q_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "27-room-min-with-queue.png",
        )?;
        let big_art = appkit::find_visible_view_by_id(self.mtm, &self.window, "player.artwork")
            .ok_or("missing player.artwork")?;
        appkit::click_control(&big_art)?;
        appkit::wait_until("room closed from player.artwork", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_none()
        })?;

        appkit::invoke_menu_item_by_title(self.mtm, &["Open Listening Room"])?;
        appkit::wait_until("room reopened before clear", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_some()
        })?;

        // a message takes over the album line, then gives it back without covering the album
        let lg = (self.load_gen)();
        (self.dispatch)(Message::PlayerStreamResolved {
            load_gen: lg,
            label: "Opus 256 kbps".to_string(),
        });
        (self.dispatch)(Message::AddSongsToPlaylist {
            playlist_id: crate::model::PlaylistId("PL_DRIVE_001".to_string()),
            songs: vec![fixture_song()],
        });
        appkit::wait_until("message shown in the room", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "toast").is_some()
        })?;
        appkit::wait_until("message left the room", Duration::from_secs(5), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.quality").is_some()
        })?;
        let album = appkit::find_visible_view_by_id(self.mtm, &self.window, "player.album")
            .ok_or("missing player.album after the message")?
            .frame();
        let quality = appkit::find_visible_view_by_id(self.mtm, &self.window, "player.quality")
            .ok_or("missing player.quality after the message")?
            .frame();
        let album_right = album.origin.x + album.size.width;
        if quality.origin.x < album_right - 3.0 {
            return Err(format!(
                "quality text at {:.0} covers the album, which ends at {album_right:.0}",
                quality.origin.x
            ));
        }

        appkit::invoke_menu_item_by_title(self.mtm, &["Clear Queue"])?;
        appkit::wait_until("Clear Queue closed room and showed empty queue", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_none()
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.empty").is_some()
        })?;

        // Close queue via menu shortcut item and restore default size.
        appkit::invoke_menu_item_by_title(self.mtm, &["Hide Queue"])?;
        appkit::wait_until("Hide Queue closed queue", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.pane").is_none()
        })?;
        let _ = appkit::resize_window(&self.window, 1180.0, 740.0);

        Ok(format!("{room_shot}, {room_q_shot}, {queue_shot}, {min_q_shot}, {min_room_q_shot}"))
    }

    fn check_room_motion(&mut self) -> Result<String, String> {
        use crate::macos::ui::accent::{Lit, current_lit};
        use crate::macos::ui::flight::FLIGHT_COVER_LAYER;

        let find_flight_layer = |win: &NSWindow, name: &str| -> Option<Retained<CALayer>> {
            let root = win.contentView()?.layer()?;
            let subs = unsafe { root.sublayers() }?;
            subs.iter().find(|l| l.name().is_some_and(|n| n.to_string() == name))
        };
        let has_any_flight_layer = |win: &NSWindow| -> bool {
            let Some(root) = win.contentView().and_then(|v| v.layer()) else {
                return false;
            };
            let Some(subs) = (unsafe { root.sublayers() }) else {
                return false;
            };
            subs.iter()
                .any(|l| l.name().is_some_and(|n| n.to_string().starts_with("yt-rust.flight.")))
        };
        let cover_art_opacity = |view: &objc2_app_kit::NSView| -> Option<f32> {
            // CoverSlideHost puts PassiveClipView directly inside the button, and ArtView inside that
            let clip = view.subviews().firstObject()?;
            let art = clip.subviews().firstObject()?;
            art.layer().map(|l| l.opacity())
        };

        let red_path = write_solid_png(&self.out_dir.join("fixture-motion-red.png"), [220, 40, 40, 255])?;
        let blue_path = write_solid_png(&self.out_dir.join("fixture-motion-blue.png"), [40, 100, 225, 255])?;
        let red_song = Song {
            video_id: VideoId("FIXTURE_MOTION_RED".to_string()),
            title: "Motion Study".to_string(),
            thumbnail_url: Some(red_path),
            artists: vec![Credit::unlinked("Daft Punk")],
            album: Some(Credit::unlinked("Discovery")),
            duration_secs: Some(243),
        };
        let blue_song = Song {
            video_id: VideoId("FIXTURE_MOTION_BLUE".to_string()),
            title: "Blue Horizon".to_string(),
            thumbnail_url: Some(blue_path),
            artists: vec![Credit::unlinked("Air")],
            album: Some(Credit::unlinked("Moon Safari")),
            duration_secs: Some(210),
        };

        let _ = appkit::resize_window(&self.window, 1180.0, 740.0);
        (self.dispatch)(Message::SetRoomOpen(false));
        (self.dispatch)(Message::SetQueueOpen(false));
        (self.dispatch)(Message::SetRepeat(RepeatMode::Off));
        (self.dispatch)(Message::SetShuffle(false));

        // preload blue first so both covers are cached when we slide next/prev
        self.set_player_state(blue_song.clone(), FixturePlayback::Playing, 10.0, 210.0);
        appkit::wait_until("blue cover loaded for motion", Duration::from_secs(5), || {
            matches!(current_lit(), Lit::Cover(a) if a.lit_dark.b > a.lit_dark.r)
        })?;
        self.set_player_state(red_song.clone(), FixturePlayback::Playing, 74.0, 243.0);
        (self.dispatch)(Message::AddToQueue(vec![blue_song]));
        appkit::wait_until("red cover loaded for motion", Duration::from_secs(5), || {
            matches!(current_lit(), Lit::Cover(a) if a.lit_dark.r > a.lit_dark.g)
        })?;
        appkit::wait_until("no stale flight layer before start", Duration::from_secs(2), || {
            !has_any_flight_layer(&self.window)
        })?;

        // 1. Opening flight: screenshot mid-flight, check presented geometry at 150 ms, then after landing.
        (self.dispatch)(Message::SetRoomOpen(true));
        appkit::pump_run_loop(0.02);
        let open_mid_shot = appkit::capture_and_verify_screenshot_now(
            &self.window,
            &self.out_dir,
            "40-room-flight-open-mid.png",
        )?;
        appkit::wait_until("opening flight finished", Duration::from_secs(3), || {
            !has_any_flight_layer(&self.window)
        })?;
        let open_landed_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "41-room-flight-open-landed.png",
        )?;

        // Check mid-flight presentation state on a clean open at 150 ms.
        (self.dispatch)(Message::SetRoomOpen(false));
        appkit::wait_until("close before 150ms check finished", Duration::from_secs(3), || {
            !has_any_flight_layer(&self.window)
        })?;
        (self.dispatch)(Message::SetRoomOpen(true));
        appkit::pump_run_loop(0.15);
        let mid_layer = find_flight_layer(&self.window, FLIGHT_COVER_LAYER)
            .ok_or("flight cover layer missing 150 ms into opening flight")?;
        if unsafe { mid_layer.animationForKey(ns_string!("position")) }.is_none()
            || unsafe { mid_layer.animationForKey(ns_string!("bounds")) }.is_none()
            || unsafe { mid_layer.animationForKey(ns_string!("cornerRadius")) }.is_none()
        {
            return Err("flight cover layer lost position/bounds/cornerRadius animation mid-flight".into());
        }
        let mid_w = unsafe { mid_layer.presentationLayer() }
            .map(|p| p.bounds().size.width)
            .unwrap_or_else(|| mid_layer.bounds().size.width);
        if !(mid_w > 45.0 && mid_w < 415.0) {
            return Err(format!(
                "expected flight cover width between 45 and 415 at 150 ms, got {mid_w:.1}"
            ));
        }
        let bar_mid = appkit::find_view_by_id(self.mtm, &self.window, "bar.artwork")
            .ok_or("bar.artwork missing during opening flight")?;
        let room_mid = appkit::find_view_by_id(self.mtm, &self.window, "player.artwork")
            .ok_or("player.artwork missing during opening flight")?;
        if cover_art_opacity(&bar_mid).unwrap_or(1.0) > 0.01
            || cover_art_opacity(&room_mid).unwrap_or(1.0) > 0.01
        {
            return Err("real covers must be hidden via layer opacity while flying".into());
        }
        appkit::wait_until("150ms check flight finished", Duration::from_secs(3), || {
            !has_any_flight_layer(&self.window)
        })?;

        // 2. Slide to next song inside the room.
        (self.dispatch)(Message::Next);
        appkit::pump_run_loop(0.02);
        let big_art = appkit::find_view_by_id(self.mtm, &self.window, "player.artwork")
            .ok_or("missing player.artwork for slide")?;
        if !has_sublayer_animation(&big_art, "transform.translation.x") {
            return Err("room cover did not start slide animation on Next".into());
        }
        let slide_shot = appkit::capture_and_verify_screenshot_now(
            &self.window,
            &self.out_dir,
            "42-room-slide-next.png",
        )?;
        appkit::pump_run_loop(0.65);

        // 3. Resize by 1 pt and back mid-flight keeps the flight animation alive.
        (self.dispatch)(Message::SetRoomOpen(false));
        appkit::wait_until("close before resize test finished", Duration::from_secs(3), || {
            !has_any_flight_layer(&self.window)
        })?;
        (self.dispatch)(Message::SetRoomOpen(true));
        appkit::pump_run_loop(0.05);
        self.window.setContentSize(NSSize::new(1181.0, 740.0));
        self.window.layoutIfNeeded();
        self.window.setContentSize(NSSize::new(1180.0, 740.0));
        self.window.layoutIfNeeded();
        let resized_layer = find_flight_layer(&self.window, FLIGHT_COVER_LAYER)
            .ok_or("flight layer vanished on 1 pt resize and back")?;
        if unsafe { resized_layer.animationForKey(ns_string!("position")) }.is_none()
            || unsafe { resized_layer.animationForKey(ns_string!("bounds")) }.is_none()
        {
            return Err("1 pt resize and back cancelled flight animations".into());
        }
        appkit::wait_until("retargeted flight finished", Duration::from_secs(3), || {
            !has_any_flight_layer(&self.window)
        })?;

        // 4. Esc in mid-flight turns round and ends closed with both covers visible.
        (self.dispatch)(Message::SetRoomOpen(false));
        appkit::wait_until("close before esc test finished", Duration::from_secs(3), || {
            !has_any_flight_layer(&self.window)
        })?;
        (self.dispatch)(Message::SetRoomOpen(true));
        appkit::pump_run_loop(0.15);
        if find_flight_layer(&self.window, FLIGHT_COVER_LAYER).is_none() {
            return Err("flight cover layer missing before mid-flight Esc".into());
        }
        appkit::send_key_event(&self.window, "\u{1b}", 53, NSEventModifierFlags::empty())?;
        appkit::pump_run_loop(0.02);
        let close_mid_shot = appkit::capture_and_verify_screenshot_now(
            &self.window,
            &self.out_dir,
            "43-room-flight-close-mid.png",
        )?;
        appkit::wait_until("mid-flight Esc landed closed", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_none()
                && !has_any_flight_layer(&self.window)
        })?;
        let bar_art = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.artwork")
            .ok_or("bar.artwork not visible after mid-flight Esc")?;
        let room_art = appkit::find_view_by_id(self.mtm, &self.window, "player.artwork")
            .ok_or("player.artwork missing after mid-flight Esc")?;
        if cover_art_opacity(&bar_art).unwrap_or(0.0) < 0.99 {
            return Err("bar.artwork cover layer opacity not restored after Esc".into());
        }
        if cover_art_opacity(&room_art).unwrap_or(0.0) < 0.99 {
            return Err("player.artwork cover layer opacity not restored after Esc".into());
        }

        // 5. Ten fast open and close messages leave no flight layer behind.
        for _ in 0..5 {
            (self.dispatch)(Message::SetRoomOpen(true));
            appkit::pump_run_loop(0.03);
            (self.dispatch)(Message::SetRoomOpen(false));
            appkit::pump_run_loop(0.03);
        }
        appkit::wait_until("fast toggles left no flight layers", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_none()
                && !has_any_flight_layer(&self.window)
        })?;
        if cover_art_opacity(&bar_art).unwrap_or(0.0) < 0.99
            || cover_art_opacity(&room_art).unwrap_or(0.0) < 0.99
        {
            return Err("cover opacity stuck hidden after ten fast toggles".into());
        }

        (self.dispatch)(Message::ClearQueue);
        let _ = appkit::resize_window(&self.window, 1180.0, 740.0);
        Ok(format!("{open_mid_shot}, {open_landed_shot}, {slide_shot}, {close_mid_shot}"))
    }

    fn capture_immediate(&self, filename: &str) -> Result<String, String> {
        use objc2_app_kit::NSBitmapImageFileType;
        use objc2_foundation::NSDictionary;

        let content = self
            .window
            .contentView()
            .ok_or("window has no contentView")?;
        let bounds = content.bounds();
        let rep = content
            .bitmapImageRepForCachingDisplayInRect(bounds)
            .ok_or("failed to allocate snapshot bitmap")?;
        content.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
        let props: Retained<
            NSDictionary<objc2_app_kit::NSBitmapImageRepPropertyKey, objc2::runtime::AnyObject>,
        > = NSDictionary::new();
        let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) }
            .ok_or("failed to encode mid-move PNG")?;
        fs::write(self.out_dir.join(filename), data.to_vec()).map_err(|e| e.to_string())?;
        Ok(filename.to_string())
    }

    fn check_panels_motion(&mut self) -> Result<String, String> {
        use crate::macos::ui::panel_link_running;
        use objc2_app_kit::{NSEvent, NSEventType};
        use objc2_foundation::NSProcessInfo;

        let _ = appkit::resize_window(&self.window, 1180.0, 740.0);
        if appkit::find_visible_view_by_id(self.mtm, &self.window, "library.playlist.PL_DRIVE_001")
            .is_some()
        {
            let _ = appkit::select_table_row_by_cell_id(
                self.mtm,
                &self.window,
                "library.panel",
                "library.playlist.PL_DRIVE_001",
            );
        }
        (self.dispatch)(Message::SetRoomOpen(false));
        (self.dispatch)(Message::SetQueueOpen(false));
        appkit::wait_until("queue closed before motion check", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.pane").is_none()
                && !panel_link_running()
        })?;

        let make_song = |i: usize| Song {
            video_id: VideoId(format!("MOTION_{i:02}")),
            title: format!("Motion Track {i:02}"),
            thumbnail_url: None,
            artists: vec![Credit::unlinked("Test Artist")],
            album: Some(Credit::unlinked("Test Album")),
            duration_secs: Some(180),
        };
        let songs: Vec<Song> = (0..40).map(make_song).collect();
        self.set_player_state(songs[0].clone(), FixturePlayback::Paused, 0.0, 180.0);
        (self.dispatch)(Message::AddToQueue(songs[1..].to_vec()));
        appkit::pump_run_loop(0.1);

        // toggle queue open and sample width at ~100 ms and ~1 s
        (self.dispatch)(Message::SetQueueOpen(true));
        appkit::pump_run_loop(0.10);
        let mid_w = appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.pane")
            .map(|v| v.frame().size.width)
            .unwrap_or(0.0);
        if mid_w <= 1.0 || mid_w >= 295.0 {
            return Err(format!("queue width at 100 ms should be between 0 and 296, got {mid_w:.1}"));
        }
        let mid_shot = self.capture_immediate("50-queue-mid-move.png")?;

        appkit::pump_run_loop(0.90);
        let end_w = appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.pane")
            .map(|v| v.frame().size.width)
            .unwrap_or(0.0);
        if (end_w - 296.0).abs() > 1.0 {
            return Err(format!("queue width at 1 s should be 296, got {end_w:.1}"));
        }
        if panel_link_running() {
            return Err("display link still running after queue settled".into());
        }

        // toggle twice quickly and confirm it ends in the final requested state (open)
        (self.dispatch)(Message::SetQueueOpen(false));
        appkit::pump_run_loop(0.08);
        (self.dispatch)(Message::SetQueueOpen(true));
        appkit::wait_until("quick double toggle settled open", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.pane")
                .is_some_and(|v| (v.frame().size.width - 296.0).abs() <= 1.0)
                && !panel_link_running()
        })?;

        // drag row 1 down to the bottom edge of the 40-song queue and verify auto-scroll
        let q_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.table")
            .ok_or("missing queue.table for drag scroll check")?;
        let q_table = appkit::resolve_table_view(&q_view).ok_or("queue.table not NSTableView")?;
        if appkit::table_row_count(&q_table) != 40 {
            return Err(format!("expected 40 queue rows, got {}", appkit::table_row_count(&q_table)));
        }
        q_table.scrollRowToVisible(0);
        appkit::pump_run_loop(0.1);
        let scroll_view = q_table
            .enclosingScrollView()
            .ok_or("queue.table has no enclosingScrollView")?;
        let clip = scroll_view.contentView();
        let before_y = clip.bounds().origin.y;

        let row1 = q_table.rectOfRow(1);
        let start_local = objc2_foundation::NSPoint::new(row1.origin.x + 60.0, row1.origin.y + 23.0);
        let start_pt = q_table.convertPoint_toView(start_local, None);
        let drag_start_pt = q_table.convertPoint_toView(
            objc2_foundation::NSPoint::new(start_local.x, start_local.y + 12.0),
            None,
        );
        let cb = clip.bounds();
        let edge_pt = clip.convertPoint_toView(
            objc2_foundation::NSPoint::new(cb.origin.x + 60.0, cb.origin.y + cb.size.height - 4.0),
            None,
        );

        let win = self.window.clone();
        let win_num = win.windowNumber();
        let app = NSApplication::sharedApplication(self.mtm);
        let uptime = NSProcessInfo::processInfo().systemUptime();
        let down = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::LeftMouseDown,
            start_pt,
            NSEventModifierFlags::empty(),
            uptime,
            win_num,
            None,
            10,
            1,
            1.0,
        )
        .ok_or("failed to create drag mouseDown")?;

        fn post_ev(
            app: &NSApplication,
            kind: NSEventType,
            pt: objc2_foundation::NSPoint,
            uptime: f64,
            win_num: isize,
            dt: f64,
        ) {
            if let Some(ev) = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                kind,
                pt,
                NSEventModifierFlags::empty(),
                uptime + dt,
                win_num,
                None,
                10,
                1,
                if kind == NSEventType::LeftMouseUp { 0.0 } else { 1.0 },
            ) {
                app.postEvent_atStart(&ev, false);
            }
        }

        let app1 = app.clone();
        let b1 = RcBlock::new(move |_t: std::ptr::NonNull<NSTimer>| {
            post_ev(&app1, NSEventType::LeftMouseDragged, drag_start_pt, uptime, win_num, 0.02);
        });
        let app2 = app.clone();
        let b2 = RcBlock::new(move |_t: std::ptr::NonNull<NSTimer>| {
            post_ev(&app2, NSEventType::LeftMouseDragged, edge_pt, uptime, win_num, 0.05);
        });
        let app3 = app.clone();
        let b3 = RcBlock::new(move |_t: std::ptr::NonNull<NSTimer>| {
            post_ev(&app3, NSEventType::LeftMouseUp, edge_pt, uptime, win_num, 0.45);
        });
        unsafe {
            let _ = NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.02, false, &b1);
            let _ = NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.05, false, &b2);
            let _ = NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.45, false, &b3);
        }
        win.sendEvent(&down);
        appkit::pump_run_loop(0.15);

        let after_y = clip.bounds().origin.y;
        if after_y <= before_y + 20.0 {
            return Err(format!(
                "queue drag near bottom edge did not scroll: before_y={before_y:.1}, after_y={after_y:.1}"
            ));
        }
        let scrolled_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "51-queue-drag-scrolled.png",
        )?;

        // leave queue closed with no display link active
        (self.dispatch)(Message::SetQueueOpen(false));
        appkit::wait_until("queue closed after motion check", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.pane").is_none()
                && !panel_link_running()
        })?;
        (self.dispatch)(Message::ClearQueue);

        Ok(format!(
            "mid_w={mid_w:.1}, end_w={end_w:.1}, scroll={before_y:.1}->{after_y:.1}, {mid_shot}, {scrolled_shot}"
        ))
    }

    fn seam_layers(&self) -> Result<(Retained<CALayer>, Retained<CALayer>), String> {
        let seam = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.seek")
            .ok_or("missing transport.seek")?;
        let root = seam.layer().ok_or("transport.seek has no CALayer")?;
        let subs = unsafe { root.sublayers() }.ok_or("transport.seek layer has no sublayers")?;
        let fill = subs.iter().nth(1).ok_or("missing seam fill layer")?;
        let sweep_clip = subs.iter().nth(2).ok_or("missing seam sweep clip layer")?;
        let sweep = unsafe { sweep_clip.sublayers() }
            .and_then(|s| s.firstObject())
            .ok_or("missing seam sweep layer")?;
        Ok((fill, sweep))
    }

    fn seam_fill_width(&self) -> Result<f64, String> {
        let (fill, _) = self.seam_layers()?;
        let shown = unsafe { fill.presentationLayer() }
            .map(|p| p.bounds().size.width)
            .unwrap_or_else(|| fill.bounds().size.width);
        Ok(shown)
    }

    fn check_player_strip_states(&mut self) -> Result<String, String> {
        appkit::invoke_menu_item_by_title(self.mtm, &["Home"]).ok();
        let _ = self.window.makeFirstResponder(None);
        (self.dispatch)(Message::SetQueueOpen(false));
        (self.dispatch)(Message::SetShuffle(false));
        (self.dispatch)(Message::SetRepeat(RepeatMode::Off));
        (self.dispatch)(Message::SetVolume(1.0));
        let _ = appkit::resize_window(&self.window, 860.0, 640.0);

        let song = fixture_song();
        let set_state = |s: &Self, item: Song, st: FixturePlayback, pos: f64, dur: f64| {
            s.set_player_state(item, st, pos, dur);
            (s.dispatch)(Message::SetQueueOpen(false));
        };
        let elapsed_text = |mtm, win: &NSWindow| {
            appkit::find_visible_view_by_id(mtm, win, "transport.elapsed")
                .map(|v| appkit::extract_text(&v))
                .unwrap_or_default()
        };

        // 1. Playing at 1:14 / 4:03, seam fill moves over time
        set_state(self, song.clone(), FixturePlayback::Playing, 74.0, 243.0);
        appkit::pump_run_loop(0.2);
        let clk = elapsed_text(self.mtm, &self.window);
        if clk != "1:14 / 4:03" {
            return Err(format!("expected clock '1:14 / 4:03' while playing, got '{clk}'"));
        }
        let (fill, sweep) = self.seam_layers()?;
        if unsafe { fill.animationForKey(ns_string!("fill")) }.is_none() {
            return Err("seam fill has no running animation while playing".to_string());
        }
        if unsafe { sweep.animationForKey(ns_string!("sweep")) }.is_some() || !sweep.isHidden() {
            return Err("seam sweep should be stopped and hidden while playing".to_string());
        }
        let w0 = self.seam_fill_width()?;
        appkit::pump_run_loop(1.0);
        let w1 = self.seam_fill_width()?;
        if w1 <= w0 + 1.0 {
            return Err(format!("seam fill did not move while playing: {w0:.2} -> {w1:.2}"));
        }
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "strip-playing.png")?;

        // 2. Paused, seam fill stands still
        set_state(self, song.clone(), FixturePlayback::Paused, 74.0, 243.0);
        appkit::pump_run_loop(0.2);
        let (fill, _) = self.seam_layers()?;
        if unsafe { fill.animationForKey(ns_string!("fill")) }.is_some() {
            return Err("seam fill animation should stop when paused".to_string());
        }
        let p0 = self.seam_fill_width()?;
        appkit::pump_run_loop(0.8);
        let p1 = self.seam_fill_width()?;
        if (p1 - p0).abs() > 0.1 {
            return Err(format!("seam fill moved while paused: {p0:.2} -> {p1:.2}"));
        }
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "strip-paused.png")?;

        // 3. Buffering, sweep runs
        set_state(self, song.clone(), FixturePlayback::Buffering, 0.0, 243.0);
        appkit::pump_run_loop(0.2);
        let (fill, sweep) = self.seam_layers()?;
        if unsafe { fill.animationForKey(ns_string!("fill")) }.is_some() {
            return Err("seam fill should not animate while buffering".to_string());
        }
        if unsafe { sweep.animationForKey(ns_string!("sweep")) }.is_none() || sweep.isHidden() {
            return Err("seam sweep should animate while buffering".to_string());
        }
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "strip-buffering.png")?;

        // 4. Pointer on the seam with its time showing
        set_state(self, song.clone(), FixturePlayback::Playing, 74.0, 243.0);
        let seam = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.seek")
            .ok_or("missing transport.seek")?;
        appkit::hover_view_at_fraction(&self.window, &seam, 74.0 / 243.0, 0.5)?;
        appkit::pump_run_loop(0.25);
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "strip-seeking.png")?;
        appkit::exit_view(&self.window, &seam)?;

        // Click at half of the seam seeks to half of the song (121.5 s -> 2:01)
        appkit::click_view_at_fraction(self.mtm, &self.window, &seam, 0.5, 0.5)?;
        appkit::pump_run_loop(0.2);
        let after_seek = elapsed_text(self.mtm, &self.window);
        if after_seek != "2:01 / 4:03" && after_seek != "2:02 / 4:03" {
            return Err(format!("half-seam click sought to '{after_seek}', expected '2:01 / 4:03'"));
        }

        // Left and right arrows on focused seam move 5 s
        set_state(self, song.clone(), FixturePlayback::Playing, 74.0, 243.0);
        appkit::focus_view(&self.window, &seam);
        appkit::send_key_event(&self.window, "\u{F703}", 124, NSEventModifierFlags::empty())?;
        let right = elapsed_text(self.mtm, &self.window);
        if right != "1:19 / 4:03" {
            return Err(format!("Right Arrow on seam moved to '{right}', expected '1:19 / 4:03'"));
        }
        appkit::send_key_event(&self.window, "\u{F702}", 123, NSEventModifierFlags::empty())?;
        let left = elapsed_text(self.mtm, &self.window);
        if left != "1:14 / 4:03" {
            return Err(format!("Left Arrow on seam moved to '{left}', expected '1:14 / 4:03'"));
        }

        // Tab reaches the seam, Mute and the volume slider
        let repeat_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.repeat")
            .ok_or("missing transport.repeat")?;
        let vol_slider = appkit::find_view_by_id(self.mtm, &self.window, "transport.volume")
            .ok_or("missing transport.volume")?;
        let vol_area = unsafe { vol_slider.superview() }.ok_or("volume slider has no superview")?;
        let mute_btn = vol_area
            .subviews()
            .iter()
            .find(|v| v.retain().downcast::<objc2_app_kit::NSButton>().is_ok())
            .ok_or("missing mute button inside volume area")?;
        appkit::focus_view(&self.window, &repeat_btn);
        appkit::send_key_event(&self.window, "\t", 48, NSEventModifierFlags::empty())?;
        if !appkit::is_view_focused(&self.window, &seam) {
            return Err("Tab from repeat did not focus transport.seek".to_string());
        }
        appkit::send_key_event(&self.window, "\t", 48, NSEventModifierFlags::empty())?;
        if !appkit::is_view_focused(&self.window, &mute_btn) {
            return Err("Tab from transport.seek did not focus Mute".to_string());
        }
        appkit::send_key_event(&self.window, "\t", 48, NSEventModifierFlags::empty())?;
        if !appkit::is_view_focused(&self.window, &vol_slider) {
            return Err("Tab from Mute did not focus transport.volume".to_string());
        }

        // 5. Volume open via hover over speaker, and scroll wheel changes volume
        let _ = self.window.makeFirstResponder(None);
        appkit::hover_view_at_fraction(&self.window, &mute_btn, 0.5, 0.5)?;
        appkit::pump_run_loop(0.15);
        if vol_slider.alphaValue() < 0.99 {
            return Err("volume slider did not open on speaker hover".to_string());
        }
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "strip-volume.png")?;

        let vol_before = appkit::slider_value(&vol_slider)?;
        appkit::scroll_wheel_at_view(self.mtm, &self.window, &mute_btn, -4)?;
        let vol_after = appkit::slider_value(&vol_slider)?;
        if vol_after >= vol_before - 1.0 {
            return Err(format!("scroll wheel over speaker did not lower volume: {vol_before:.1} -> {vol_after:.1}"));
        }
        appkit::exit_view(&self.window, &vol_area)?;
        (self.dispatch)(Message::SetVolume(1.0));

        // 6. Message replaces artist line, then returns to artist
        set_state(self, song.clone(), FixturePlayback::Playing, 74.0, 243.0);
        (self.dispatch)(Message::AddSongsToPlaylist {
            playlist_id: PlaylistId("PL_DRIVE_001".to_string()),
            songs: vec![song.clone()],
        });
        appkit::wait_until("toast Added to Drive", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "toast")
                .is_some_and(|v| appkit::extract_text(&v).contains("Added to Drive"))
        })?;
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "strip-message.png")?;
        appkit::wait_until("artist returned after toast", Duration::from_secs(4), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "toast").is_none()
                && appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.subtitle")
                    .is_some_and(|v| appkit::extract_text(&v) == "M83")
        })?;

        // 7. Shuffle and repeat on
        (self.dispatch)(Message::SetShuffle(true));
        (self.dispatch)(Message::SetRepeat(RepeatMode::All));
        appkit::pump_run_loop(0.15);
        appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "strip-shuffle-repeat.png",
        )?;

        // 8. Song that cannot play
        (self.dispatch)(Message::SetShuffle(false));
        (self.dispatch)(Message::SetRepeat(RepeatMode::Off));
        set_state(
            self,
            song.clone(),
            FixturePlayback::Error(PlayerError::Unplayable {
                reason: "fixture".to_string(),
            }),
            0.0,
            243.0,
        );
        (self.dispatch)(Message::AddToQueue(vec![song.clone()]));
        appkit::wait_until("cant play notice", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.notice.title")
                .is_some_and(|v| appkit::extract_text(&v).contains("Can't play this song"))
        })?;
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "strip-cant-play.png")?;

        // 9. Very long title and artist
        let long_song = Song {
            video_id: VideoId("FIXTURE_STRIP_LONG".to_string()),
            title: "A Very Long Song Title That Should Truncate Cleanly Before Reaching The Transport Controls".to_string(),
            thumbnail_url: None,
            artists: vec![Credit::unlinked(
                "An Equally Long Artist Name Featuring Several Other Musicians And Collaborators",
            )],
            album: Some(Credit::unlinked("Long Album")),
            duration_secs: Some(243),
        };
        set_state(self, long_song, FixturePlayback::Playing, 74.0, 243.0);
        appkit::pump_run_loop(0.15);
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "strip-long.png")?;

        // 10. Nothing playing
        (self.dispatch)(Message::ClearQueue);
        appkit::pump_run_loop(0.15);
        appkit::capture_and_verify_screenshot(&self.window, &self.out_dir, "strip-empty.png")?;

        let _ = appkit::resize_window(&self.window, 1180.0, 740.0);
        Ok(format!(
            "fill {w0:.1}->{w1:.1} playing, {p0:.1}->{p1:.1} paused, seek='{after_seek}', arrows='{right}'/'{left}', vol {vol_before:.0}->{vol_after:.0}, 10 shots"
        ))
    }

    fn check_accent_and_focus(&mut self) -> Result<String, String> {
        use crate::macos::ui::accent::{Lit, current_lit};
        use crate::macos::ui::theme::keyboard_focus_active;

        let cover_color = || match current_lit() {
            Lit::Cover(accent) => Some(accent),
            Lit::Plain | Lit::Quiet => None,
        };
        let red_path = write_solid_png(&self.out_dir.join("fixture-red.png"), [220, 40, 40, 255])?;
        let blue_path = write_solid_png(&self.out_dir.join("fixture-blue.png"), [40, 100, 225, 255])?;
        let grey_path = write_solid_png(&self.out_dir.join("fixture-grey.png"), [128, 128, 128, 255])?;

        let _ = appkit::resize_window(&self.window, 1024.0, 680.0);
        // keep Drive open so the duplicate One More Time rows show the equalizer and title tint
        let _ = appkit::select_table_row_by_cell_id(
            self.mtm,
            &self.window,
            "library.panel",
            "library.playlist.PL_DRIVE_001",
        );
        appkit::pump_run_loop(0.2);

        let song_with_cover = |vid: &str, title: &str, path: &str| Song {
            video_id: VideoId(vid.to_string()),
            title: title.to_string(),
            thumbnail_url: Some(path.to_string()),
            artists: vec![Credit::unlinked("Daft Punk")],
            album: Some(Credit::unlinked("Discovery")),
            duration_secs: Some(243),
        };
        let red_song = song_with_cover("FGBhQbmPwH8", "One More Time", &red_path);
        let blue_song = song_with_cover("FIXTURE_BLUE_01", "Midnight City", &blue_path);
        let grey_song = song_with_cover("FIXTURE_GREY_01", "Mono Study", &grey_path);

        // 1. Red cover playing, with shuffle & repeat dots enabled.
        self.set_player_state(red_song.clone(), FixturePlayback::Playing, 74.0, 243.0);
        if let Some(shuf) = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.shuffle") {
            let _ = appkit::click_control(&shuf);
        }
        if let Some(rep) = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.repeat") {
            let _ = appkit::click_control(&rep);
        }
        appkit::wait_until("red cover accent", Duration::from_secs(5), || {
            cover_color().is_some_and(|a| a.lit_dark.r > a.lit_dark.g && a.lit_dark.r > a.lit_dark.b)
        })?;
        appkit::pump_run_loop(0.75);
        let red_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "30-accent-red-playing.png",
        )?;

        // 2. Blue cover playing.
        self.set_player_state(blue_song, FixturePlayback::Playing, 120.0, 243.0);
        appkit::wait_until("blue cover accent", Duration::from_secs(5), || {
            cover_color().is_some_and(|a| a.lit_dark.b > a.lit_dark.r)
        })?;
        appkit::pump_run_loop(0.75);
        let blue_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "31-accent-blue-playing.png",
        )?;

        // 3. Grey cover playing -> falls back to ink.
        self.set_player_state(grey_song, FixturePlayback::Playing, 60.0, 243.0);
        appkit::pump_run_loop(0.75);
        if current_lit() != Lit::Plain {
            return Err(format!("grey cover should show ink, got {:?}", current_lit()));
        }
        let grey_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "32-accent-grey-playing.png",
        )?;

        // 4. Pause drains red back to ink, and layout_all mid-flight keeps animations alive.
        self.set_player_state(red_song.clone(), FixturePlayback::Playing, 74.0, 243.0);
        appkit::wait_until("red cover cached before pause", Duration::from_secs(5), || {
            cover_color().is_some_and(|a| a.lit_dark.r > a.lit_dark.g)
        })?;
        appkit::pump_run_loop(0.75);
        self.set_player_state(red_song.clone(), FixturePlayback::Paused, 74.0, 243.0);
        if current_lit() != Lit::Quiet {
            return Err(format!("pausing should drain the colour to grey, got {:?}", current_lit()));
        }
        // trigger layout_all mid-flight before the 180/600 ms transitions finish
        self.window.setContentSize(NSSize::new(1028.0, 680.0));
        self.window.layoutIfNeeded();
        self.window.setContentSize(NSSize::new(1024.0, 680.0));
        self.window.layoutIfNeeded();
        let seek_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.seek")
            .ok_or("missing transport.seek")?;
        let seam_anim = has_sublayer_animation(&seek_view, "backgroundColor");
        if !seam_anim {
            return Err("layout_all cancelled seam backgroundColor drain animation mid-flight".into());
        }
        let play_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.playPause")
            .ok_or("missing transport.playPause")?;
        if !has_sublayer_animation(&play_view, "path") {
            return Err("layout_all cancelled play/pause path morph animation mid-flight".into());
        }
        appkit::pump_run_loop(0.75);
        let paused_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "33-accent-paused.png",
        )?;

        // 5. Keyboard focus shows ring on round icon button; mouse click hides it.
        let prev_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.previous")
            .ok_or("missing transport.previous")?;
        appkit::focus_view(&self.window, &prev_btn);
        appkit::send_app_key_event(self.mtm, &self.window, "\t", 48, NSEventModifierFlags::empty())?;
        if !keyboard_focus_active() {
            return Err("Tab key did not activate keyboard focus ring mode".into());
        }
        let focus_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "34-focus-ring-keyboard.png",
        )?;
        // post mouse-up before sending mouse-down so AppKit tracking never hangs
        send_safe_click(self.mtm, &self.window, objc2_foundation::NSPoint::new(760.0, 656.0))?;
        if keyboard_focus_active() {
            return Err("mouse click did not clear keyboard focus ring mode".into());
        }

        // 6. Quiet ink text selection in search field.
        let search = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;
        appkit::set_text_field_value(&self.window, &search, "daft punk")?;
        if let Ok(ctrl) = search.retain().downcast::<objc2_app_kit::NSControl>()
            && let Some(editor) = ctrl.currentEditor()
            && let Ok(tv) = editor.downcast::<objc2_app_kit::NSTextView>()
        {
            tv.setSelectedRange(objc2_foundation::NSRange::new(0, 9));
            let attrs = tv.selectedTextAttributes();
            if let Some(bg_obj) = attrs.objectForKey(unsafe { objc2_app_kit::NSBackgroundColorAttributeName })
                && let Ok(bg) = bg_obj.downcast::<objc2_app_kit::NSColor>()
                && let Some(rgb) = bg.colorUsingColorSpace(&objc2_app_kit::NSColorSpace::sRGBColorSpace())
            {
                let spread = (rgb.redComponent() - rgb.blueComponent()).abs();
                if spread > 0.08 {
                    return Err(format!(
                        "search selection background is tinted instead of ink: r={:.3} g={:.3} b={:.3}",
                        rgb.redComponent(),
                        rgb.greenComponent(),
                        rgb.blueComponent()
                    ));
                }
            }
        }
        let sel_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "35-search-selection.png",
        )?;

        // 7. The room, the strip under it and the queue beside it share the cover's dark shade.
        let _ = appkit::resize_window(&self.window, 1180.0, 740.0);
        self.set_player_state(red_song.clone(), FixturePlayback::Playing, 74.0, 243.0);
        (self.dispatch)(Message::SetRoomOpen(true));
        (self.dispatch)(Message::SetQueueOpen(true));
        appkit::pump_run_loop(0.75);
        let room_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "36-room-red-playing.png",
        )?;
        self.set_player_state(red_song, FixturePlayback::Paused, 74.0, 243.0);
        appkit::pump_run_loop(0.75);
        let room_paused_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "37-room-red-paused.png",
        )?;
        (self.dispatch)(Message::SetRoomOpen(false));
        (self.dispatch)(Message::SetQueueOpen(false));

        Ok(format!(
            "{red_shot}, {blue_shot}, {grey_shot}, {paused_shot}, {focus_shot}, {sel_shot}, {room_shot}, {room_paused_shot}"
        ))
    }

    fn check_live_appearance_switch(&mut self) -> Result<String, String> {
        use objc2_app_kit::{
            NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
        };
        use crate::macos::ui::accent::{Lit, current_lit};

        struct RestoreAppearance {
            mtm: MainThreadMarker,
            original: Option<Retained<NSAppearance>>,
        }
        impl Drop for RestoreAppearance {
            fn drop(&mut self) {
                NSApplication::sharedApplication(self.mtm)
                    .setAppearance(self.original.as_deref());
                appkit::pump_run_loop(0.15);
            }
        }

        let lum = |c: (f64, f64, f64, f64)| 0.2126 * c.0 + 0.7152 * c.1 + 0.0722 * c.2;

        let app = NSApplication::sharedApplication(self.mtm);
        let original = app.appearance();
        let start_dark = appkit::is_dark_appearance(&self.window);
        let _restore = RestoreAppearance {
            mtm: self.mtm,
            original: original.clone(),
        };

        let red_path = write_solid_png(&self.out_dir.join("fixture-red-live.png"), [220, 40, 40, 255])?;
        let red_song = Song {
            video_id: VideoId("FGBhQbmPwH8".to_string()),
            title: "One More Time".to_string(),
            thumbnail_url: Some(red_path),
            artists: vec![Credit::unlinked("Daft Punk")],
            album: Some(Credit::unlinked("Discovery")),
            duration_secs: Some(243),
        };

        let _ = appkit::resize_window(&self.window, 1180.0, 740.0);
        (self.dispatch)(Message::SetRoomOpen(false));
        (self.dispatch)(Message::SetQueueOpen(true));
        let _ = appkit::select_table_row_by_cell_id(
            self.mtm,
            &self.window,
            "library.panel",
            "library.playlist.PL_DRIVE_001",
        );
        self.set_player_state(red_song.clone(), FixturePlayback::Playing, 74.0, 243.0);
        appkit::wait_until("red cover accent ready", Duration::from_secs(5), || {
            matches!(current_lit(), Lit::Cover(a) if a.lit_dark.r > a.lit_dark.g)
        })?;
        appkit::pump_run_loop(0.75);

        let bar_art = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.artwork")
            .ok_or("missing bar.artwork")?;
        let strip_layer = unsafe { bar_art.superview() }
            .and_then(|v| v.layer())
            .ok_or("missing strip layer")?;
        let seam = appkit::find_visible_view_by_id(self.mtm, &self.window, "transport.seek")
            .ok_or("missing transport.seek")?;
        let seam_subs = seam
            .layer()
            .and_then(|l| unsafe { l.sublayers() })
            .ok_or("missing seam sublayers")?;
        let rail_layer = seam_subs.iter().nth(0).ok_or("missing seam rail layer")?;
        let fill_layer = seam_subs.iter().nth(1).ok_or("missing seam fill layer")?;
        let queue_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "queue.pane")
            .ok_or("missing queue.pane")?;
        let queue_layer = queue_view.layer().ok_or("missing queue layer")?;

        let strip_before = appkit::layer_bg_srgb(&strip_layer)
            .ok_or("strip layer has no backgroundColor before switch")?;
        let fill_before = appkit::layer_bg_srgb(&fill_layer)
            .ok_or("seam fill layer has no backgroundColor before switch")?;

        let target_name = if start_dark {
            unsafe { NSAppearanceNameAqua }
        } else {
            unsafe { NSAppearanceNameDarkAqua }
        };
        let target_look = NSAppearance::appearanceNamed(target_name)
            .ok_or("could not load target appearance")?;
        app.setAppearance(Some(&target_look));
        appkit::pump_run_loop(0.35);

        let after_dark = appkit::is_dark_appearance(&self.window);
        if after_dark == start_dark {
            return Err(format!("window did not switch appearance live (still dark={after_dark})"));
        }

        let strip_after = appkit::layer_bg_srgb(&strip_layer)
            .ok_or("strip layer has no backgroundColor after switch")?;
        let rail_after = appkit::layer_bg_srgb(&rail_layer)
            .ok_or("seam rail layer has no backgroundColor after switch")?;
        let fill_after = appkit::layer_bg_srgb(&fill_layer)
            .ok_or("seam fill layer has no backgroundColor after switch")?;
        let queue_after = appkit::layer_bg_srgb(&queue_layer)
            .ok_or("queue layer has no backgroundColor after switch")?;

        let (b_lum, a_lum) = (lum(strip_before), lum(strip_after));
        let qa_lum = lum(queue_after);
        if after_dark {
            if a_lum > 0.08 || qa_lum > 0.08 || lum(rail_after) < 0.70 || lum(fill_after) <= lum(fill_before) {
                return Err(format!(
                    "switched to dark but layers stayed light: strip={strip_after:?}, queue={queue_after:?}, rail={rail_after:?}, fill={fill_before:?}->{fill_after:?}"
                ));
            }
        } else if a_lum < 0.85 || qa_lum < 0.85 || lum(rail_after) > 0.25 || lum(fill_after) >= lum(fill_before) {
            return Err(format!(
                "switched to light but layers stayed dark: strip={strip_after:?}, queue={queue_after:?}, rail={rail_after:?}, fill={fill_before:?}->{fill_after:?}"
            ));
        }
        let playlist_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "60-live-switch-playlist.png",
        )?;

        (self.dispatch)(Message::SetRoomOpen(true));
        appkit::wait_until("room open after switch", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane").is_some()
        })?;
        appkit::pump_run_loop(0.35);
        let room_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "player.pane")
            .ok_or("missing player.pane")?;
        let room_layer = room_view.layer().ok_or("missing room layer")?;
        let room_bg = appkit::layer_bg_srgb(&room_layer)
            .ok_or("room layer has no backgroundColor")?;
        let room_lum = lum(room_bg);
        if after_dark && room_lum > 0.15 {
            return Err(format!("room layer stayed light after switch to dark: {room_bg:?}"));
        }
        if !after_dark && room_lum < 0.65 {
            return Err(format!("room layer stayed dark after switch to light: {room_bg:?}"));
        }
        let room_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "61-live-switch-room.png",
        )?;
        (self.dispatch)(Message::SetRoomOpen(false));
        appkit::wait_until("room closed after switch", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.add").is_some()
        })?;
        appkit::pump_run_loop(0.25);

        let add_btn = appkit::find_visible_view_by_id(self.mtm, &self.window, "bar.add")
            .ok_or("missing bar.add")?;
        appkit::click_control(&add_btn)?;
        appkit::wait_until("picker open after switch", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist")
                .is_some()
        })?;
        let pop_view = appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist")
            .ok_or("missing popover.addToPlaylist")?;
        let pop_win = pop_view.window().ok_or("picker has no window")?;
        if appkit::is_dark_appearance(&pop_win) != after_dark {
            return Err(format!(
                "picker popover did not follow switched appearance: {}",
                pop_win.effectiveAppearance().name()
            ));
        }
        let picker_shot = appkit::capture_and_verify_overlay_screenshot(
            &pop_win,
            &self.out_dir,
            "62-live-switch-picker.png",
        )?;
        appkit::send_key_event(&pop_win, "\u{1b}", 53, NSEventModifierFlags::empty())?;
        appkit::wait_until("picker closed after switch", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "popover.addToPlaylist")
                .is_none()
        })?;
        appkit::pump_run_loop(0.25);

        let search_field = appkit::find_visible_view_by_id(self.mtm, &self.window, "search.field")
            .ok_or("missing search.field")?;
        appkit::focus_view(&self.window, &search_field);
        appkit::set_text_field_value(&self.window, &search_field, "daft")?;
        appkit::wait_until("suggestions open after switch", Duration::from_secs(3), || {
            appkit::find_visible_view_by_id(self.mtm, &self.window, "search.suggestions")
                .is_some()
        })?;
        let sug_shot = appkit::capture_and_verify_screenshot(
            &self.window,
            &self.out_dir,
            "63-live-switch-suggestions.png",
        )?;
        appkit::send_key_event(&self.window, "\u{1b}", 53, NSEventModifierFlags::empty())?;
        appkit::set_text_field_value(&self.window, &search_field, "")?;
        (self.dispatch)(Message::SetQueueOpen(false));
        let _ = self.window.makeFirstResponder(None);

        app.setAppearance(original.as_deref());
        appkit::pump_run_loop(0.25);
        let strip_restored = appkit::layer_bg_srgb(&strip_layer)
            .ok_or("strip layer has no backgroundColor after restore")?;
        if (lum(strip_restored) - b_lum).abs() > 0.05 {
            return Err(format!(
                "strip layer did not revert after restoring appearance: before={b_lum:.3}, restored={:.3}",
                lum(strip_restored)
            ));
        }
        Ok(format!(
            "strip lum {b_lum:.3}->{a_lum:.3}, room lum {room_lum:.3}, {playlist_shot}, {room_shot}, {picker_shot}, {sug_shot}"
        ))
    }
}

fn write_solid_png(path: &Path, rgba: [u8; 4]) -> Result<String, String> {
    use objc2::AnyThread;
    use objc2_app_kit::{NSBitmapFormat, NSBitmapImageFileType, NSBitmapImageRep, NSCalibratedRGBColorSpace};
    use objc2_foundation::NSDictionary;

    let side: isize = 64;
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            side,
            side,
            8,
            4,
            true,
            false,
            NSCalibratedRGBColorSpace,
            NSBitmapFormat::empty(),
            0,
            32,
        )
    }
    .ok_or("failed to allocate fixture bitmap")?;
    let ptr = rep.bitmapData();
    let stride = rep.bytesPerRow() as usize;
    for y in 0..side as usize {
        for x in 0..side as usize {
            unsafe {
                let p = ptr.add(y * stride + x * 4);
                *p = rgba[0];
                *p.add(1) = rgba[1];
                *p.add(2) = rgba[2];
                *p.add(3) = rgba[3];
            }
        }
    }
    let props: Retained<NSDictionary<objc2_app_kit::NSBitmapImageRepPropertyKey, objc2::runtime::AnyObject>> =
        NSDictionary::new();
    let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props) }
        .ok_or("failed to encode fixture PNG")?;
    fs::write(path, data.to_vec()).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().into_owned())
}

fn has_sublayer_animation(view: &objc2_app_kit::NSView, key: &str) -> bool {
    let Some(root) = view.layer() else {
        return false;
    };
    let ns_key = objc2_foundation::NSString::from_str(key);
    let mut stack = vec![root];
    while let Some(layer) = stack.pop() {
        if unsafe { layer.animationForKey(&ns_key) }.is_some() {
            return true;
        }
        if let Some(subs) = unsafe { layer.sublayers() } {
            for sub in subs.iter() {
                stack.push(sub);
            }
        }
    }
    false
}

fn send_safe_click(
    mtm: MainThreadMarker,
    window: &NSWindow,
    location: objc2_foundation::NSPoint,
) -> Result<(), String> {
    use objc2_app_kit::{NSEvent, NSEventType};
    use objc2_foundation::NSProcessInfo;

    let app = NSApplication::sharedApplication(mtm);
    let uptime = NSProcessInfo::processInfo().systemUptime();
    let down = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDown,
        location,
        NSEventModifierFlags::empty(),
        uptime,
        window.windowNumber(),
        None,
        0,
        1,
        1.0,
    )
    .ok_or("failed to create mouse down event")?;
    let up = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseUp,
        location,
        NSEventModifierFlags::empty(),
        uptime + 0.01,
        window.windowNumber(),
        None,
        0,
        1,
        0.0,
    )
    .ok_or("failed to create mouse up event")?;
    app.postEvent_atStart(&up, false);
    window.sendEvent(&down);
    appkit::pump_run_loop(0.08);
    Ok(())
}

fn descendant_text(root: &objc2_app_kit::NSView) -> String {
    let mut parts = Vec::new();
    collect_visible_text(root, &mut parts);
    parts.join(" ")
}

fn collect_visible_text(view: &objc2_app_kit::NSView, out: &mut Vec<String>) {
    if view.isHidden() {
        return;
    }
    if let Ok(tf) = view.retain().downcast::<objc2_app_kit::NSTextField>() {
        let s = tf.stringValue().to_string();
        if !s.trim().is_empty() {
            out.push(s);
        }
    } else if let Ok(btn) = view.retain().downcast::<objc2_app_kit::NSButton>() {
        let t = btn.title().to_string();
        if !t.trim().is_empty() {
            out.push(t);
        }
    }
    for sub in view.subviews().iter() {
        collect_visible_text(&sub, out);
    }
}

fn click_button_titled_in_view(root: &objc2_app_kit::NSView, title: &str) {
    if let Ok(btn) = root.retain().downcast::<objc2_app_kit::NSButton>() {
        if btn.title().to_string() == title || appkit::extract_text(root) == title {
            let _ = appkit::click_control(root);
            return;
        }
    }
    for sub in root.subviews().iter() {
        click_button_titled_in_view(&sub, title);
    }
}

fn find_button_by_ax_label(
    root: &objc2_app_kit::NSView,
    label: &str,
) -> Option<Retained<objc2_app_kit::NSView>> {
    if !root.isHidden()
        && root.retain().downcast::<objc2_app_kit::NSButton>().is_ok()
        && objc2_app_kit::NSAccessibility::accessibilityLabel(root)
            .is_some_and(|s| s.to_string() == label)
    {
        return Some(root.retain());
    }
    root.subviews()
        .iter()
        .find_map(|sub| find_button_by_ax_label(&sub, label))
}

fn find_descendant_by_id(root: &objc2_app_kit::NSView, id: &str) -> Option<Retained<objc2_app_kit::NSView>> {
    if appkit::view_identifier(root).as_deref() == Some(id) && !root.isHidden() {
        return Some(root.retain());
    }
    root.subviews().iter().find_map(|sub| find_descendant_by_id(&sub, id))
}

fn oauth_browser_test() -> bool {
    std::env::var("YTRUST_SELFTEST_SCENARIO").as_deref() == Ok("oauth")
}

/// Start the debug foreground UI self-test once `YTRUST_SELFTEST` is set.
/// Schedules execution on the main run loop so `NSApplication::run` is active first.
pub fn start(
    mtm: MainThreadMarker,
    window: &NSWindow,
    dispatch: Rc<dyn Fn(Message)>,
    load_gen: Rc<dyn Fn() -> LoadGeneration>,
) {
    let Some(out_dir) = std::env::var_os("YTRUST_SELFTEST").map(PathBuf::from) else {
        return;
    };
    if !Path::new(&out_dir).exists() {
        let _ = fs::create_dir_all(&out_dir);
    }

    let window = window.retain();
    let block = RcBlock::new(move |_timer: std::ptr::NonNull<NSTimer>| {
        let mut runner = SelfTestRunner::new(
            mtm,
            window.clone(),
            out_dir.clone(),
            dispatch.clone(),
            load_gen.clone(),
        );
        runner.run_all();
    });
    unsafe {
        let _ = NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.3, false, &block);
    }
}
