# yt-rust for macOS

Build one Rust application with an AppKit window, a native playlist sidebar, a searchable track list, and a native audio engine that streams YouTube's audio-only formats. A strip along the bottom holds the current song and the transport. The queue opens as a column on the right, and the listening room shows the large cover with the stream's codec and bitrate. Playback continues while the window is minimized or the app is hidden. [UI-DESIGN.md](UI-DESIGN.md) describes the interface. Google sign-in connects the user's YouTube library. The app needs a registered Google desktop OAuth client and the YouTube Data API enabled in its project.

## What the client can play

Search the public YouTube Music catalog using the web client's Songs filter. Label the results “Songs” and show the title, artists, and album when supplied. Use signed-out search even after the user connects a Google account. Results can differ from the signed-in website, including which releases appear. The “My playlists” sidebar reads playlists owned by the signed-in channel and edits writable playlists through the official YouTube Data API. [ytm-rs song search](https://github.com/grapedjuice/ytm-rs/blob/8829632e40c1bafc2acbd6a165c37cb22ac8dfa5/src/ytm.rs#L230-L275) · [Playlists](https://developers.google.com/youtube/v3/docs/playlists/list)

Rust owns the whole transport: play, pause, seek, volume, next, previous, shuffle and repeat. `audio/resolver.rs` asks InnerTube's `/player` endpoint for a stream URL in one of two ways:

| Path | Request | Formats, best first |
|---|---|---|
| Signed in to YouTube Music | `WEB_REMIX` on music.youtube.com with the session cookies, a `SAPISIDHASH` authorization header and the player's `signatureTimestamp`. Signature and `n` challenges are solved by yt-dlp's [ejs](https://github.com/yt-dlp/ejs) scripts running in the system JavaScriptCore. | 774 (Opus ~256 kbps, Premium) → 141 (AAC 256 kbps, Premium) → 251 → 140 |
| Anonymous fallback | `VISIONOS`, then `IOS`, then `ANDROID_VR` 1.62. These return plain googlevideo URLs with no JS challenge and no PO token. | 251 (Opus ~130–160 kbps) → 140 (AAC 128 kbps) |

The resolver probes a byte range in the middle of the file before accepting a URL, because googlevideo serves the first ~1 MB to clients it later rejects (`ANDROID_VR` 1.65 does this). Any signed-in failure falls back to the anonymous path, so a broken session lowers quality but never blocks playback. Client versions rot. When YouTube retires one, update `ANON_CLIENTS` or `WEB_REMIX_VERSION`.

Two separate Google sign-ins exist. The OAuth grant reads and edits playlists through the YouTube Data API. The YouTube Music web session, captured from a sign-in window, only unlocks Premium audio. Either can be connected without the other.

## Two native designs

| | Rust with AppKit bindings | SwiftUI shell with a Rust library |
|---|---|---|
| Entry point | A Cargo binary starts the AppKit event loop. | A Swift application embeds a Rust static library. |
| UI contract | AppKit delegates call `App::update` with typed messages. | Swift sends commands through UniFFI and subscribes to view snapshots. |
| Platform work | Isolate AppKit delegates, main-thread constraints, and WebKit messaging in one module. | Swift owns views and WebKit. Both languages must agree on event types, cancellation, and library packaging. |

**Choose Rust with AppKit bindings.** For one OS and one window, Rust can own the queue from the moment a row is selected until playback ends, with ordinary function calls across the UI boundary. The cost is writing the AppKit delegate glue. Start with one Cargo package. [AppKit Rust bindings](https://docs.rs/objc2-app-kit/latest/objc2_app_kit/struct.NSTableView.html) · [WebKit Rust bindings](https://docs.rs/objc2-web-kit/latest/objc2_web_kit/struct.WKWebView.html)

## Modules and ownership

| Module | Owns | Interface |
|---|---|---|
| `app.rs` | Main-thread application state, active query and page, library selection, and queue. Serializes input from views, workers, and player callbacks. | `App::update(&mut self, message: Message) -> Vec<Effect>` |
| `queue.rs` | Queue order, selected entry, shuffle history, and repeat mode. One instance lives in `App`. | `Queue::advance(&mut self, cause: AdvanceCause) -> Option<EntryId>` and `Queue::move_entry(id, to_index)` |
| `suggest.rs` | Matching typed text against songs and playlists already in memory, ignoring case and accents. It sends no requests. | `suggest(query, playlists, loaded_playlists) -> Suggestions` |
| `auth.rs` | Pending browser sign-in, saved refresh credential, access-token expiry, and one refresh operation shared by concurrent callers. | `Session::access_token(&self) -> Result<AccessToken, AuthError>` (async) |
| `song_search.rs` | Signed-out YouTube Music requests, the Songs filter, response parsing, and search continuation tokens. | Async `search_songs(query: &str) -> Result<Page<Song>, SearchError>`, `more_songs(token: &str) -> Result<Page<Song>, SearchError>` and `explore() -> Result<HomeFeed, SearchError>` |
| `catalog.rs` | Artist and album pages from the public catalog: top matches from unfiltered signed-out search, artist song lists, album tracks in order, and name lookups for songs without browse IDs. | Async `search_matches(client, query)` and `load_page(client, &CatalogRequest) -> CatalogPage` |
| `explore.rs` | Parsing the signed-out Explore page into Home shelves. A shelf's kind comes from its item renderer, not its title, and shelves the app cannot play are skipped. | `parse_explore(body: &str) -> Result<HomeFeed, SearchError>` |
| `my_mix.rs` | The signed-in listener's My Mix for Home's Quick picks. YouTube Music's web client rejects the app's OAuth token, so this uses the TV client's `next` endpoint, which accepts it. | Async `MixClient::my_mix(access_token: &str) -> Result<Vec<ShelfSong>, SearchError>` |
| `youtube.rs` | One reusable YouTube Data API client, playlist requests, pagination, and conversion of responses into domain types. | Async `my_playlists`, `playlist_entries`, `create_playlist`, `add_video`, `remove_entry` |
| `audio/` | Stream resolution (reusing the Google OAuth session on `TVHTML5` for Premium audio, with anonymous fallbacks), the JavaScriptCore challenge solver, range-buffered HTTP reads, WebM/Opus and MP4/AAC decoding, and the rodio output engine. Owns media time and observed transport state. | `AudioPlayer::send(PlayerCommand)` and a `PlayerEvent` callback tagged with the load generation |
| `macos/` | Window, menus, and views. | Render from `App`, execute effects, and forward player events as messages. |

The views are in `macos/ui/`:

| File | Contents |
|---|---|
| `ui.rs` (one level up) | The window, the menus, the widths of the three columns, and `Ui::render` |
| `library.rs`, `topbar.rs`, `suggestions.rs` | Sidebar, toolbar, and the list under the search field |
| `main_panel.rs`, `home.rs` | Song lists, page headers, banner, loading and error states, and Home |
| `player_bar.rs`, `queue_column.rs`, `room.rs` | Player strip with the playhead, queue, and listening room |
| `sheets.rs` | Dialogs and the playlist picker |
| `popup.rs`, `menu.rs`, `song_menu.rs` | The small window behind menus and the picker, the menus with their pointer and keyboard handling, and what the song, queue and playlist menus contain |
| `theme.rs`, `accent.rs`, `art.rs` | Colour and type tokens, the colour sampled from a cover, and artwork loading |
| `motion.rs`, `highlight.rs`, `flight.rs` | Springs and curves, the gliding row highlight, and the cover's movement between strip and room |

`Ui::render` lays out every view and resets its frame, so an animated view frame would jump. Animate separate `CALayer`s, and start from the presentation layer. The widths of the sidebar and the queue are the exception. A display link steps them through a spring and passes each value to the layout.

Give `VideoId`, `PlaylistId`, `PlaylistItemId`, and local queue `EntryId` distinct Rust types. Two entries can reference the same video. Removing a playlist row uses its server-issued playlist-item ID, while skipping a queued occurrence uses its local entry ID. Preserve playlist order and represent unavailable rows explicitly. Each collection read returns `Page<T> { items, next_page_token }`.

## Playlist cache

Opening a playlist for the first time loads one page. The app keeps the rows, their server order, and the next page token in memory for the 16 most recently visited playlists. A request can finish while another playlist is on screen. Returning to the first playlist reuses that result or the request already in progress. Disconnecting clears the playlist state.

After five minutes, reopening a playlist shows its saved rows while the app checks the pages you previously loaded. **Reload** runs the same check immediately. Each page has its own URL and can have its own ETag, a version identifier supplied by YouTube. The client sends the ETag with its request. A 304 response reuses the saved page body. Changed pages supply new rows and page tokens. The client retains up to 64 tagged page bodies of at most 256 KiB each. [YouTube conditional retrieval](https://developers.google.com/youtube/data/getting-started#etags)

A confirmed append supplies the new playlist-item ID. A confirmed delete identifies the occurrence to remove. The app applies both to complete cached playlists, even when another playlist is visible. If a write changes a partially loaded list, its old continuation token can skip a song. The app refreshes the visible list or discards the inactive copy so the next visit reads the new order.

AppKit retains the title, artist labels, and artwork view for up to 96 recently displayed playlist occurrences. Returning to a playlist reattaches those views to table cells. When the current playlist changes, the table compares playlist-item IDs to find inserted, deleted, and moved rows. Selection and the top visible row follow their item IDs when those items still exist.

## Three paths through the app

**Connect the library.** Bind an ephemeral loopback port before opening the system browser. Use authorization code with PKCE S256, a fresh state value, and a bounded callback lifetime. Exchange the code in Rust and store the refresh token in `~/Library/Application Support/yt-rust/google-sign-in`, a file only this user can read (mode 0600). It is not encrypted beyond FileVault, so any process running as this user can read it. Request `youtube.force-ssl` for the release that includes playlist editing, or `youtube.readonly` for the initial read-only build. On disconnect, revoke the grant, clear the local credential and account-derived state, and invalidate in-flight responses. Keep tokens out of the player page. [Desktop OAuth](https://developers.google.com/identity/protocols/oauth2/native-app) · [Playlist write scopes](https://developers.google.com/youtube/v3/docs/playlistItems/insert)

**Find and organize music.** On Return, send the query to InnerTube, YouTube Music's internal web API, with the Songs filter. Parse song rows in server order into `Song` values with a `VideoId`, title, artist credits, and optional album and duration. Use that same ID to queue the recording, stream it, or add it to a playlist. Fetch the next page on demand with the returned continuation token. Tag first-page and continuation requests with the query generation so a late page cannot append to a newer search. If the internal response format changes, surface a search error distinct from a valid empty result. [ytm-rs first-page and continuation parsing](https://github.com/grapedjuice/ytm-rs/blob/8829632e40c1bafc2acbd6a165c37cb22ac8dfa5/src/ytm.rs#L175-L243)

Load the sidebar with `playlists.list(mine=true)` and the selected playlist with `playlistItems.list`. Support creating a private playlist and adding or removing a selected occurrence. Serialize edits per playlist. If a write times out after submission, reload the affected collection before offering a retry to avoid duplicate inserts. [Playlist entries](https://developers.google.com/youtube/v3/docs/playlistItems/list)

**Play a selection.** Double-clicking a row selects its queue entry and shows it in the player strip. The engine thread resolves a stream, opens a `BufferedHttpStream` that fetches 256 KB ranges with three workers (prioritizing the block the decoder is waiting on), and starts a decoder thread. The decoder demuxes with symphonia (MKV for WebM, ISO-MP4 for M4A), decodes Opus with `rusty-opus` and AAC with symphonia, and fills a 4-second PCM buffer. The rodio source never blocks the output callback. An empty buffer plays silence and reports Buffering. Loud masters are attenuated toward YouTube's `loudnessDb` target, and quiet ones are never boosted. Seeks clear the buffer and reposition the demuxer. Tag each load with a generation and accept its end event only once. Repeat-one applies on natural end, while explicit Next advances. Previous follows actual play history in shuffle mode. If no client can play a song, or the stream or output device fails, keep the row selected and offer Skip or Open on YouTube.

**Publish to macOS Now Playing.** `macos/now_playing_center.rs` sets `MPNowPlayingInfoCenter` for the current entry (title, artists, album, duration, elapsed time, playback rate, and artwork once the thumbnail is cached) and registers `MPRemoteCommandCenter` handlers. Media keys, Control Center and MediaRemote apps such as Notched can then see the track and drive play, pause, next, previous, seek and stop. The center republishes on track, state, artwork or seek changes, not on every progress tick. System consumers only see the app from the bundled `.app`, whose bundle ID (`app.ytrust.YtRust`) identifies it; a bare `cargo run` has no identity. This path is implemented but not yet verified against a live packaged app.

**Unlock Premium audio.** Connecting a Google Account via the single system-browser OAuth flow (`com.yt-rust.oauth`) also authenticates `StreamResolver` against YouTube's `TVHTML5` InnerTube clients with `Authorization: Bearer`. For YouTube Premium accounts this unlocks 256 kbps streams (`774` Opus / `141` AAC) using the 8-digit `*tcl` player script preprocessed once per YouTube player version (about 1.5 s in JavaScriptCore) and cached under `~/Library/Application Support/yt-rust/ejs`. Disconnecting drops back to anonymous playback.

The active song downloads ahead in three workers. They retain compressed blocks in memory for seeking. The decoder keeps about four seconds of PCM ready for the output device. Once the current stream resolves, the engine can resolve the next queue entry and fetch its first 64 KiB. Playback takes over that work even if the request is still running. A different queue choice cancels the speculative request. The engine uses a fresh resolution if the preload failed or is more than five minutes old.

## First build and performance checks

1. **Prove playback in a packaged Mac app first.** Play one known song, seek, switch entries during buffering, and minimize the window while it keeps playing. Check stale events, age-restricted and region-locked songs, and the signed-in path with a Premium account.
2. **Verify search and connect one real account.** Compare a query with the signed-out website's Songs tab in the same locale. Check recording IDs, artist credits, ordering, and a continuation page. Change the query while that page is loading. Then sign in, add a search result to a private playlist, play that recording, and relaunch with the saved credential. Exercise cancellation, a revoked token, an empty playlist, a second playlist page, and a quota error. Network and credential operations run off the main thread.
3. **Finish editing and transport.** Add a video twice, remove only the second occurrence, and verify the result against YouTube. Test natural end, rapid Next presses, shuffle history, and repeat with a fake player before repeating the flow with live audio.
4. **Measure “fast.”** On an Apple silicon Mac in a release build, target p95 under one second from launch to interactive search field and under 100 ms from a local queue command to visible selection. Record hardware, OS, and 30 runs. Measure network search and time to first playback separately. Inspect idle CPU and total memory. Open the audio device on first playback, reuse table rows, and send progress only while it changes. These are design targets awaiting measurement.

## Subagent assignments

Each row is an implementation brief. The paths are the agent's write scope. The UI handoff incorporates the Spotify-inspired layout and artwork revision. The search and playlist agents own optional thumbnail URLs in provider results. The native UI agent owns asynchronous image loading, row reuse and the missing-art fallback. [Native interface design](UI-DESIGN.md)

| Owner and paths | Deliverable and handoff | Acceptance evidence |
|---|---|---|
| Core and integration · `Cargo.toml`, `Cargo.lock`, `src/{main,app,model,queue}.rs` | Publish the ID types, paged results, messages, effects and view state first. Own package dependencies, main-thread dispatch, query/account generations and queue transitions. Wire adapters as they arrive. | Reducer tests cover stale replies, repeated video IDs, rapid Next followed by a late end event, and shuffle history. |
| Search · `src/song_search.rs`, `fixtures/search/` | Implement the signed-out Songs queries behind the page interface. Hand the core agent normalized recordings and opaque continuations. | Fixtures cover a first page, continuation, missing album, valid empty result, and unrecognized response. Compare a live guest search with the signed-out site. |
| Account and playlists · `src/{auth,youtube}.rs`, `fixtures/library/` | Own browser OAuth, saved sign-in, refresh and playlist operations. Return typed entries, expiry and mutation results to core. | Exercise one refresh shared by concurrent requests, disconnect during a read, duplicate entries, and a write whose response is lost. Use a disposable playlist for the live guest check. |
| Playback · `src/audio/`, `resources/ejs/` | Supply core with the typed command/event interface. Carry load identity through callbacks. | Unit tests cover format choice, cipher handling, buffering and seeking. Run the ignored live tests on a networked machine, then verify play, seek and background playback in a packaged guest window. |
| Native UI · `src/macos/` except `player.rs` | Implement the Opus design in AppKit. Mount the playback agent's view, render core state, and send the same commands from menus, keyboard and mouse. | Foreground Tart screenshots at both window sizes and a keyboard-only search → play → queue pass. Check focus after sheets close and accessible names for transport controls. |
| Packaging and VM tests · `Scripts/`, `resources/Info.plist`, `src/selftest/`, `tests/` | Build the macOS bundle, connect the guest self-test entry point through core, and drive the packaged app using deterministic catalog, account and player fixtures. | Supply the guest report, log and screenshots. Identify which provider paths used fixtures and which were exercised live. |

**Integration order.** Core supplies a compiling shell and shared contracts. Playback and packaging pair on the one-video guest milestone first. Search, account, and the native UI can develop against the contracts and fixtures in parallel. Core then connects search → queue → player, followed by account → playlists → player. The principal reviews each integrated path through the packaged app.

## Tart verification

Use the existing `flotion-test` guest on Apple silicon. This project's [VM runner](Scripts/vm-selftest.sh) adapts the foreground LaunchServices test from [Notched](../Notched/Scripts/vm-selftest.sh) and [ArcX](../ArcX/Scripts/vm-selftest.sh), the live guest-agent check from [Flux](../flux/Scripts/vm-selftest.sh), and [Flotion's isolated desktop](../Flotion/CLAUDE.md). Set `YTRUST_VM` to select a different guest.

Run the following commands from the checkout under test. The runner boots a stopped VM with `--no-graphics --no-audio --no-usb-accessories --no-clipboard`. It waits for the guest agent and the required console login, captures artifacts under `.build/vm-selftest/`, and stops the guest it started. An existing headless guest stays running. The runner declines a concurrent yt-rust run or an existing VM whose isolation it cannot verify.

| Command | Guest check |
|---|---|
| `Scripts/vm-selftest.sh` | Unit tests plus the packaged app's foreground UI scenarios, including search, playback, queue actions, playlist edits and resize. Screenshots come from the guest WindowServer. |
| `Scripts/vm-selftest.sh --preflight` | Check the guest session, SDK and Rust tools. |
| `Scripts/vm-selftest.sh --backend-only` | Run the locked Cargo suite without requiring a desktop login. |
| `Scripts/vm-selftest.sh --player-smoke` | Resolve and stream a live song through the audio engine. A guest without an audio device reports the playback checks as skipped. |
| `Scripts/vm-selftest.sh --oauth-smoke` | Press Connect in the packaged debug app. A disposable loopback provider receives the guest browser's OAuth request and returns a denial. Check the signed-out UI and callback error. |
| `Scripts/vm-selftest.sh --verify-image [path]` | Verify, mount and copy a release app, eject the image, launch the copy and capture its window. Defaults to `dist/yt-rust.dmg`. |

The source-test archive includes build inputs and fixtures. It excludes the developer's OAuth client registration. Use a dedicated guest test account for live Google consent and playlist writes. Testing audio output, a personal account or a physical display on Andrew's desktop requires explicit permission for that check. [Project testing instructions](AGENTS.md)

## Principal-engineer review

**Codex owns integration review and the final verdict.** Each implementation agent hands over its changed paths, the contract it provides or consumes, its exact test invocation, and any unresolved behavior. I review the actual code and reproduce the integrated paths before signing off.

| Review point | What I verify |
|---|---|
| Contracts before parallel work | One owner per piece of mutable state. Playlist occurrence IDs, queue entry IDs and recording IDs remain distinct. UI and player callbacks cannot mutate queue state independently. |
| First playable build | Launch the packaged app in Tart. Inspect stream resolution, playback with the window minimized, late callbacks, and an unplayable recording. Record which tests reached live audio. |
| Search and account integration | Follow the selected recording ID from a Songs result into the queue, player and a private playlist. Inspect out-of-order pagination, token isolation and ambiguous write recovery. |
| UI acceptance | Compare guest screenshots and foreground interactions with the Opus spec. Verify keyboard, VoiceOver semantics, resizing and accessibility of errors through the native controls. |
| Final decision | Read the code, guest results, logs, screenshots, live checks and performance measurements. Publish **accept** or **changes requested**, with file references, reproduction steps and an owner for each blocking finding. Document outstanding external checks explicitly. |

### Release decision

**Accepted for personal use on Apple silicon.** The release targets macOS 14 or later. Open the disk image, drag the app into Applications, and launch it. Public Songs search and playback work while signed out. Run `Scripts/dmg.sh` to rebuild the disk image. [Release image](dist/yt-rust.dmg)

`Scripts/bundle.sh` signs with the first Apple Development certificate in the login keychain, so macOS recognizes each build as the same app. Without a certificate it falls back to ad-hoc signing. The app itself does not use Keychain. The certificate name, which includes the Apple ID email, is readable in the signed app. Set `YTRUST_CODESIGN_IDENTITY=-` to sign ad hoc before sharing a build.

**Connect Google Account** opens the system browser. A configured installation goes directly to Google consent. On a fresh installation without a registered client, the browser opens Google Cloud's client setup. Enable YouTube Data API v3 in the project, configure its OAuth audience (add your Google account as a test user for an external app in testing), and create a **Desktop app** client. Download its JSON, return to yt-rust, and choose **Import Downloaded JSON…**. The app saves this registration and opens the browser for consent. To ship future builds with that one-time setup already complete, place the app's own desktop client file at `resources/google-client.json` before packaging. [Google desktop OAuth](https://developers.google.com/identity/protocols/oauth2/native-app)

Google expires the sign-in after 7 days while an external project's publishing status is **Testing**. To stay signed in, choose **Publish app** on the project's Audience page, then connect once more. [Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)

| Check on the macOS 26.6.2 Tart guest | Observed result |
|---|---|
| Rust and native UI | 84 unit tests and seven foreground scenarios passed. The scenarios covered keyboard search and pagination, transport and queue order, window resizing, and creating a fixture playlist, adding a duplicate song and removing the selected occurrence. [Unit tests](.build/vm-selftest/yt-rust.WQUE2Va1/build.log) · [Foreground results](.build/vm-selftest/yt-rust.WQUE2Va1/result.txt) |
| Catalog and artwork | Live signed-out search returned two pages of 20 songs and downloaded a song thumbnail. [Guest results](.build/vm-selftest/yt-rust-headless.ufQ1cLwi/summary.log) |
| Playback and credentials | The official player reported advancing time, played after a seek, and paused on minimize. The guest Keychain round-trip used an isolated test credential. [Player and Keychain log](.build/vm-selftest/yt-rust.NuekbCRE/app.log) |
| Final disk image | Verified the image checksum and app signature, copied the release, ejected the disk image, then opened the copied app and captured its search window. [Install check](.build/vm-selftest/yt-rust-release.CPb94rpZ/verify.log) · [Installed app](.build/vm-selftest/yt-rust-release.CPb94rpZ/release.png) |

During review, playback progress updates moved the transport over the search field, and the video host painted over the Now Playing header. The transport now preserves its origin and the video host clips painting to its own bounds. The guest screenshot shows both controls during playback. [Now Playing](.build/vm-selftest/yt-rust.WQUE2Va1/03-now-playing.png)

Production Google consent and playlist writes still need a configured account. The guest ran without audio output. Listening on hardware, release latency and power measurements, and runtime compatibility on macOS 14 remain unverified. This personal build has no Apple notarization ticket.
