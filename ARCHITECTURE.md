# yt-rust for macOS

Build one Rust application with an AppKit window, a native playlist sidebar, a searchable track list, and one system WebKit view for the YouTube player. Keep the player visible beside the list so a listener can browse and build a queue during playback. Google sign-in connects the user's YouTube library. The app needs a registered Google desktop OAuth client and the YouTube Data API enabled in its project.

## What the client can play

Search the public YouTube Music catalog using the web client's Songs filter. Label the results “Songs” and show the title, artists, and album when supplied. Use signed-out search even after the user connects a Google account. Results can differ from the signed-in website, including which releases appear. The “My playlists” sidebar reads playlists owned by the signed-in channel and edits writable playlists through the official YouTube Data API. [ytm-rs song search](https://github.com/grapedjuice/ytm-rs/blob/8829632e40c1bafc2acbd6a165c37cb22ac8dfa5/src/ytm.rs#L230-L275) · [Playlists](https://developers.google.com/youtube/v3/docs/playlists/list)

Use the official embedded player for play, pause, seek, volume, and position. Rust supplies next, previous, shuffle, and repeat. Playback pauses when the player is hidden or the window is minimized. An account grant for playlist access does not sign the player into a Premium session. These boundaries matter if the primary use case is listening with the window closed. [Player API](https://developers.google.com/youtube/iframe_api_reference) · [Playback policies](https://developers.google.com/youtube/terms/developer-policies-guide)

## Two native designs

| | Rust with AppKit bindings | SwiftUI shell with a Rust library |
|---|---|---|
| Entry point | A Cargo binary starts the AppKit event loop. | A Swift application embeds a Rust static library. |
| UI contract | AppKit delegates call `App::update` with typed messages. | Swift sends commands through UniFFI and subscribes to view snapshots. |
| Platform work | Isolate AppKit delegates, main-thread constraints, and WebKit messaging in one module. | Swift owns views and WebKit. Both languages must agree on event types, cancellation, and library packaging. |

**Choose Rust with AppKit bindings.** For one OS and one window, Rust can own the queue from the moment a row is selected until playback ends, with ordinary function calls across the UI boundary. The cost is writing the AppKit delegate glue. Start with one Cargo package and a small bundled HTML player page. [AppKit Rust bindings](https://docs.rs/objc2-app-kit/latest/objc2_app_kit/struct.NSTableView.html) · [WebKit Rust bindings](https://docs.rs/objc2-web-kit/latest/objc2_web_kit/struct.WKWebView.html)

## Modules and ownership

| Module | Owns | Interface |
|---|---|---|
| `app.rs` | Main-thread application state, active query and page, library selection, and queue. Serializes input from views, workers, and player callbacks. | `App::update(&mut self, message: Message) -> Vec<Effect>` |
| `queue.rs` | Queue order, selected entry, shuffle history, and repeat mode. One instance lives in `App`. | `Queue::advance(&mut self, cause: AdvanceCause) -> Option<EntryId>` |
| `auth.rs` | Pending browser sign-in, Keychain refresh credential, access-token expiry, and one refresh operation shared by concurrent callers. | `Session::access_token(&self) -> Result<AccessToken, AuthError>` (async) |
| `song_search.rs` | Signed-out YouTube Music requests, the Songs filter, response parsing, and search continuation tokens. | Async `search_songs(query: &str) -> Result<Page<Song>, SearchError>` and `more_songs(token: &str) -> Result<Page<Song>, SearchError>` |
| `youtube.rs` | One reusable YouTube Data API client, playlist requests, pagination, and conversion of responses into domain types. | Async `my_playlists`, `playlist_entries`, `create_playlist`, `add_video`, `remove_entry` |
| `macos/` | Window, menus, row views, and a single lazily created WKWebView. The embed owns media time and observed transport state. | Render from `App`, execute player effects, and return typed player events. |

Give `VideoId`, `PlaylistId`, `PlaylistItemId`, and local queue `EntryId` distinct Rust types. Two entries can reference the same video. Removing a playlist row uses its server-issued playlist-item ID, while skipping a queued occurrence uses its local entry ID. Preserve playlist order and represent unavailable rows explicitly. Each collection read returns `Page<T> { items, next_page_token }`.

## Three paths through the app

**Connect the library.** Bind an ephemeral loopback port before opening the system browser. Use authorization code with PKCE S256, a fresh state value, and a bounded callback lifetime. Exchange the code in Rust and store the refresh token in macOS Keychain. Request `youtube.force-ssl` for the release that includes playlist editing, or `youtube.readonly` for the initial read-only build. On disconnect, revoke the grant, clear the local credential and account-derived state, and invalidate in-flight responses. Keep tokens out of the player page. [Desktop OAuth](https://developers.google.com/identity/protocols/oauth2/native-app) · [Playlist write scopes](https://developers.google.com/youtube/v3/docs/playlistItems/insert)

**Find and organize music.** On Return, send the query to InnerTube, YouTube Music's internal web API, with the Songs filter. Parse song rows in server order into `Song` values with a `VideoId`, title, artist credits, and optional album and duration. Use that same ID to queue the recording, play it in the embed, or add it to a playlist. Fetch the next page on demand with the returned continuation token. Tag first-page and continuation requests with the query generation so a late page cannot append to a newer search. If the internal response format changes, surface a search error distinct from a valid empty result. [ytm-rs first-page and continuation parsing](https://github.com/grapedjuice/ytm-rs/blob/8829632e40c1bafc2acbd6a165c37cb22ac8dfa5/src/ytm.rs#L175-L243)

Load the sidebar with `playlists.list(mine=true)` and the selected playlist with `playlistItems.list`. Support creating a private playlist and adding or removing a selected occurrence. Serialize edits per playlist. If a write times out after submission, reload the affected collection before offering a retry to avoid duplicate inserts. [Playlist entries](https://developers.google.com/youtube/v3/docs/playlistItems/list)

**Play a selection.** Double-clicking a row selects its queue entry and opens the player. Load a bundled page using an HTTPS base URL derived from the installed bundle ID so the embed receives its client identity. Keep the native controls outside the video. Route menu commands and buttons through the same update function. Reflect actual play/pause changes from the embed, including clicks on its built-in controls. Tag each player load with a generation and accept its end event only once. Repeat-one applies on natural end, while explicit Next advances. Previous follows actual play history in shuffle mode. On a blocked embed, keep the row selected and offer Skip or Open on YouTube. If WebKit exits, recreate the view and cue the selected entry for manual resume. [Embed requirements](https://developers.google.com/youtube/terms/required-minimum-functionality) · [Player events](https://developers.google.com/youtube/iframe_api_reference)

## First build and performance checks

1. **Prove playback in a packaged Mac app first.** Load one known embeddable video, play it, seek, switch entries during buffering, and minimize the window. Check client identity, user-gesture handling, stale events, and pause-on-hide on a real Mac. Verify video status handling, including made-for-kids content, before enabling general catalog playback. [Video status guide](https://developers.google.com/youtube/v3/guides/made_for_kids_status)
2. **Verify search and connect one real account.** Compare a query with the signed-out website's Songs tab in the same locale. Check recording IDs, artist credits, ordering, and a continuation page. Change the query while that page is loading. Then sign in, add a search result to a private playlist, play that recording, and relaunch with the saved credential. Exercise cancellation, a revoked token, an empty playlist, a second playlist page, and a quota error. Network and Keychain operations run off the main thread.
3. **Finish editing and transport.** Add a video twice, remove only the second occurrence, and verify the result against YouTube. Test natural end, rapid Next presses, shuffle history, and repeat with a fake player before repeating the flow with WebKit.
4. **Measure “fast.”** On an Apple silicon Mac in a release build, target p95 under one second from launch to interactive search field and under 100 ms from a local queue command to visible selection. Record hardware, OS, and 30 runs. Measure network search and time to first playback separately. Inspect idle CPU and total memory including WebKit helper processes. Start WebKit on first playback, reuse table rows, and stop progress polling while paused. These are design targets awaiting measurement.

## Subagent assignments

Each row is an implementation brief. The paths are the agent's write scope. The UI handoff incorporates the Spotify-inspired layout and artwork revision. The search and playlist agents own optional thumbnail URLs in provider results. The native UI agent owns asynchronous image loading, row reuse and the missing-art fallback. [Native interface design](UI-DESIGN.md)

| Owner and paths | Deliverable and handoff | Acceptance evidence |
|---|---|---|
| Core and integration · `Cargo.toml`, `Cargo.lock`, `src/{main,app,model,queue}.rs` | Publish the ID types, paged results, messages, effects and view state first. Own package dependencies, main-thread dispatch, query/account generations and queue transitions. Wire adapters as they arrive. | Reducer tests cover stale replies, repeated video IDs, rapid Next followed by a late end event, and shuffle history. |
| Search · `src/song_search.rs`, `fixtures/search/` | Implement the signed-out Songs queries behind the page interface. Hand the core agent normalized recordings and opaque continuations. | Fixtures cover a first page, continuation, missing album, valid empty result, and unrecognized response. Compare a live guest search with the signed-out site. |
| Account and playlists · `src/{auth,youtube}.rs`, `fixtures/library/` | Own browser OAuth, Keychain, refresh and playlist operations. Return typed entries, expiry and mutation results to core. | Exercise one refresh shared by concurrent requests, disconnect during a read, duplicate entries, and a write whose response is lost. Use a disposable playlist for the live guest check. |
| Playback · `src/macos/player.rs`, `resources/player.html` | Supply the UI agent with one native player view and a typed command/event interface. Carry load identity through callbacks. | In a packaged guest window, verify play, seek, hide/minimize, blocked embeds and recovery. Compare the native control state with the embed after a user click. |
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
| `Scripts/vm-selftest.sh --player-smoke` | Exercise the live WebKit player and an isolated guest Keychain item. |
| `Scripts/vm-selftest.sh --oauth-smoke` | Press Connect in the packaged debug app. A disposable loopback provider receives the guest browser's OAuth request and returns a denial. Check the signed-out UI and callback error. |
| `Scripts/vm-selftest.sh --verify-image [path]` | Verify, mount and copy a release app, eject the image, launch the copy and capture its window. Defaults to `dist/yt-rust.dmg`. |

The source-test archive includes build inputs and fixtures. It excludes the developer's OAuth client registration. Use a dedicated guest test account for live Google consent and playlist writes. Testing audio output, a personal account or a physical display on Andrew's desktop requires explicit permission for that check. [Project testing instructions](AGENTS.md)

## Principal-engineer review

**Codex owns integration review and the final verdict.** Each implementation agent hands over its changed paths, the contract it provides or consumes, its exact test invocation, and any unresolved behavior. I review the actual code and reproduce the integrated paths before signing off.

| Review point | What I verify |
|---|---|
| Contracts before parallel work | One owner per piece of mutable state. Playlist occurrence IDs, queue entry IDs and recording IDs remain distinct. UI and player callbacks cannot mutate queue state independently. |
| First playable build | Launch the packaged app in Tart. Inspect player identity and readiness, pause on hide, late callbacks, and a blocked recording. Record which tests reached the real embed. |
| Search and account integration | Follow the selected recording ID from a Songs result into the queue, player and a private playlist. Inspect out-of-order pagination, token isolation and ambiguous write recovery. |
| UI acceptance | Compare guest screenshots and foreground interactions with the Opus spec. Verify keyboard, VoiceOver semantics, resizing and accessibility of errors through the native controls. |
| Final decision | Read the code, guest results, logs, screenshots, live checks and performance measurements. Publish **accept** or **changes requested**, with file references, reproduction steps and an owner for each blocking finding. Document outstanding external checks explicitly. |

### Release decision

**Accepted for personal use on Apple silicon.** The release targets macOS 14 or later. Open the disk image, drag the app into Applications, and launch it. Public Songs search and playback work while signed out. Run `Scripts/dmg.sh` to rebuild the ad-hoc-signed disk image. [Release image](dist/yt-rust.dmg)

**Connect Google Account** opens the system browser. A configured installation goes directly to Google consent. On a fresh installation without a registered client, the browser opens Google Cloud's client setup. Enable YouTube Data API v3 in the project, configure its OAuth audience (add your Google account as a test user for an external app in testing), and create a **Desktop app** client. Download its JSON, return to yt-rust, and choose **Import Downloaded JSON…**. The app saves this registration and opens the browser for consent. To ship future builds with that one-time setup already complete, place the app's own desktop client file at `resources/google-client.json` before packaging. [Google desktop OAuth](https://developers.google.com/identity/protocols/oauth2/native-app)

| Check on the macOS 26.6.2 Tart guest | Observed result |
|---|---|
| Rust and native UI | 84 unit tests and seven foreground scenarios passed. The scenarios covered keyboard search and pagination, transport and queue order, window resizing, and creating a fixture playlist, adding a duplicate song and removing the selected occurrence. [Unit tests](.build/vm-selftest/yt-rust.WQUE2Va1/build.log) · [Foreground results](.build/vm-selftest/yt-rust.WQUE2Va1/result.txt) |
| Catalog and artwork | Live signed-out search returned two pages of 20 songs and downloaded a song thumbnail. [Guest results](.build/vm-selftest/yt-rust-headless.ufQ1cLwi/summary.log) |
| Playback and credentials | The official player reported advancing time, played after a seek, and paused on minimize. The guest Keychain round-trip used an isolated test credential. [Player and Keychain log](.build/vm-selftest/yt-rust.NuekbCRE/app.log) |
| Final disk image | Verified the image checksum and app signature, copied the release, ejected the disk image, then opened the copied app and captured its search window. [Install check](.build/vm-selftest/yt-rust-release.CPb94rpZ/verify.log) · [Installed app](.build/vm-selftest/yt-rust-release.CPb94rpZ/release.png) |

During review, playback progress updates moved the transport over the search field, and the video host painted over the Now Playing header. The transport now preserves its origin and the video host clips painting to its own bounds. The guest screenshot shows both controls during playback. [Now Playing](.build/vm-selftest/yt-rust.WQUE2Va1/03-now-playing.png)

Production Google consent and playlist writes still need a configured account. The guest ran without audio output. Listening on hardware, release latency and power measurements, and runtime compatibility on macOS 14 remain unverified. This personal build uses ad-hoc signing and has no Apple notarization ticket.
