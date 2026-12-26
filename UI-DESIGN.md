# yt-rust UI design

[Open the interactive desktop mockups](UI-PREVIEW.html)

This spec covers the interaction and layout of the single AppKit window described in [ARCHITECTURE.md](ARCHITECTURE.md). It adds no modules, services, or persistence. Every control, menu item, and shortcut sends one `Message` through `App::update`. Views render from `App` state. All view code lives in `macos/`.

## Spotify desktop references

The December 3, 2026 desktop capture from a user running Spotify for Windows 1.3.11.2657 shows square covers above titles on a flat, dark surface. The artwork distinguishes records before the listener reads a label. Use that cue in yt-rust’s existing library and song lists. Keep one results table and one global search field. [Desktop capture with artwork loaded](https://ca.v-cdn.net/6038735/uploads/4NSQ5SPESANV/spotifystuff2.png) · [Capture date, version and context](https://community.spotify.com/forum/en/discussion/7564723/home-page-cards-pop-in-blank-while-scrolling-on-1-3-11-2657-smooth-on-an-earlier-version)

A November 2026 Mac report on Spotify 1.3.6.1921 identifies the current song at bottom left and the right-hand Now Playing view. Spotify’s June 2026 moderator reply illustrates the desktop playlist picker with small covers beside destination names. Borrow those placements. In yt-rust the right pane keeps the YouTube video visible, and choosing a destination adds the selected occurrences to a writable YouTube playlist. [Mac desktop report](https://community.spotify.com/forum/en/discussion/7562545/dj-mode-like-save-add-to-playlist-button-missing-on-desktop) · [Moderator’s picker screenshot](https://ca.v-cdn.net/6038735/uploads/images/209200i2ECBE733175C85FD/OrderPlaylistsView.jpg) · [Picker discussion](https://community.spotify.com/forum/en/discussion/7480528/change-order-of-playlists-when-you-click-add-to-playlist-on-desktop)

Use Inter for text, with SF Symbols and native controls. Artwork provides the main color. Use the mocha accent sparingly. The playlist play button is a brown fill, and the current track and active transport modes are beige.

## Window layout

```
┌───────────────────────────────────────────────────────────────────────────────────────┐
│ ● ● ●                    ( 🔍  Search songs                  )         [ Connect ]    │ top bar 64
├────────────────┬──────────────────────────────────────────────┬───────────────────────┤
│ ▤ Playlists  + │                                              │ Now playing     ⋯  ✕  │
│ ┌──┐ Drive     │  ┌──────┐ Playlist                           │ ┌───────────────────┐ │
│ └──┘ Playlist  │  │  art │ Drive                              │ │  YouTube embed    │ │
│ ┌──┐ Focus   ◌ │  └──────┘ Private · 24 videos                 │ │      16:9         │ │
│ └──┘ Playlist  │  (▶)  ⋯                                      │ └───────────────────┘ │
│                │  #  Title                     Album     🕒   │ One More Time      (+)│
│                │  1  ┌┐ One More Time          Discovery 5:20 │ Daft Punk             │
│                │  2  └┘ Daft Punk                             │ ┌ Queue · 4 ────────┐ │
│                │  …                                           │ │ ▮▮ One More Time   │ │
│                │                                              │ │    Around the World│ │
├────────────────┴──────────────────────────────────────────────┴───────────────────────┤
│ ┌──┐ One More Time (+)     ⤨  ⏮  (⏸)  ⏭  ↻          ▣ Now playing   🔈 ━━━━━━○      │ player bar 72
│ └──┘ Daft Punk           1:02 ━━━━━○──────── 5:20                                     │
└───────────────────────────────────────────────────────────────────────────────────────┘
```

**Window chrome:**

- The window uses `fullSizeContentView`, a transparent titlebar, and a hidden title.
- The traffic lights sit in the top bar, and empty top-bar space drags the window.
- The window background is the black base color. The three panels are 8 pt rounded rectangles, separated by 8 pt gaps.
- An `NSSplitViewController` provides the panels, with `dividerThickness` 8 and dividers drawn as base color. Panel widths are autosaved.

| Region | Contents | Width (pt) |
|---|---|---|
| Top bar | Traffic lights, a centered search pill, and the account control on the right. | full width, 64 tall |
| Library panel | The playlist list, or the signed-out card. Collapses to a 72 pt tile rail. | 280 by default, 240 to 400, or a 72 pt rail |
| Main panel | Home, the search view, or a playlist view. Absorbs resizing (lowest holding priority). | at least 360 |
| Now Playing panel | Embed, title and artist, notices, and the queue card. | 420 by default, 392 to 560 |
| Player bar | Track info, transport, progress, the panel toggle, and volume. | full width, 72 tall |

**Lifecycle:** closing the window quits the app, and playback without a window is out of scope. The window frame and panel widths are autosaved. The queue is not restored at launch.

## Top bar

- **Search pill:** centered on the window, 48 pt tall, up to 480 pt wide, and shrinks with the window.
  - It is an `NSSearchField` with a custom rounded background and a leading magnifier. The placeholder is “Search songs”.
  - Hover lightens the background. Keyboard focus draws a 2 pt ring in the text color.
- **Account control** (`topbar.account`), at the right edge. It shows the stage of sign-in:

| State | Appearance |
|---|---|
| Signed out | Solid pill button reading “Connect Google Account”. |
| Signing in | Pill with a spinner and “Waiting for browser…”, plus an adjacent “Cancel” text button. |
| Connected | 32 pt circle holding the channel’s initial, on a color derived from the channel ID. Clicking it opens a menu with the channel name (disabled) and “Disconnect…”. |
| Credential expired | Solid pill “Reconnect”. |

- **Home button** (`topbar.home`): a 48 pt circle on the elevated color, 8 pt left of the search pill. The button and pill are centered as one group. It shows `house.fill` while Home is showing and `house` otherwise, and highlights on hover.
- Clicking the search pill, or pressing ⌘F, returns the main panel to the search view and keeps the last query and results. Before the first search, Home stays. The top bar has no other navigation, and no back or forward buttons.

## Library panel

- **Header:**
  - A library glyph button (`library.toggle`) collapses and expands the panel, like ⌃⌘S.
  - The title “Playlists” is 15 pt semibold.
  - A trailing 32 pt round “+” button (`library.new`) opens New Playlist. It is hidden in the read-only build and disabled when signed out.
- **Rows** (`library.playlist.<PlaylistId>`):
  - Each row is 64 pt tall: a 48 pt playlist cover, the title (15 pt), and “Playlist · <privacy>” (13 pt, subdued). Read privacy from the playlist summary and omit unavailable metadata.
  - Rows appear in server order. Every page of `playlists.list` is fetched automatically, so the Add to Playlist menu is complete.
  - A row highlights on hover. The selected row gets a lighter fill.
  - A trailing small spinner shows while edits to that playlist are pending, and a trailing `lock` marks a playlist that is not writable.
- **Rail mode:** only the 48 pt tiles show, each with a tooltip and an AX label carrying the playlist name. The “+” button stays at the top.
- **Card states** (`library.card`, with its button `library.connect`): when there is no playlist list to show, the panel shows one rounded card with a title, a sentence, and a solid pill button.

| State | Card title / text | Button |
|---|---|---|
| Signed out | “Bring your YouTube playlists” / “Connect your Google account to see and edit your playlists.” | Connect Google Account |
| Signing in | “Finish signing in in your browser” / spinner | Cancel |
| Timed out | “Sign-in timed out” / “The browser didn’t finish signing in.” | Try Again |
| Loading | Three skeleton rows: gray tile and two gray bars | none |
| Failed | “Couldn’t load playlists” / “Check your connection.” | Retry |
| Empty | “Create your first playlist” / “It’s private to you.” | New Playlist (write builds only) |
| Expired | “Reconnect your Google account” / “Your access expired or was removed.” | Reconnect |

## Home

- Launch opens Home while the search field stays first responder. Fetching Home must not delay that focus.
- View ▸ Home (⇧⌘H) and the Home button show it. Leaving a playlist because of disconnect or expired access also returns to Home.
- **Source:** YouTube Music's signed-out Explore page (`FEmusic_explore`), fetched once per launch and again on ⌘R. Home shows the Trending shelf. Album, mood and podcast shelves are skipped until there is a view to open them, and music videos are left out. Shelf titles come from the server.
- **Quick picks (signed in):** the first shelf is the listener's YouTube “My Mix”. The app fetches it through YouTube's TV client with its existing Google sign-in when the account connects, and again on ⌘R. Rows show the thumbnail, title, artist and duration, with no rank, and hover dims the thumbnail under a play glyph. If the mix can't load, Home shows the Explore shelves alone. Disconnecting removes it.
- **Layout:** the main panel scrolls as one unit with 20 pt side padding and 36 pt between shelves. Each shelf has a 22 pt semibold title and a trailing Show all / Show less text button (`home.shelf.<n>.showAll`) when items are collapsed.
  - **Trending rows** are 56 pt: rank, a 40 pt thumbnail, the title (14 pt medium) over "Artist · 3.6M views" (13 pt, subdued), and a "⋯" that appears on hover. At 640 pt of content width or more, rows run in two columns. Collapsed shows 5 rows per column.
- **Interaction:** a click, Return, or VoiceOver press plays the song (Play Now). There is no selection on Home. "⋯" and right-click open the Song menu for that song. The current entry shows the equalizer and an accent title.
- **States:** "Loading Home" with a spinner after 250 ms. Errors use the centered state: “Can’t reach YouTube Music” / “Check your connection and try again.” or “Home isn’t working right now” / “YouTube Music sent a page this version can’t read.”, each with Try Again.

## Search (search-first)

- At launch, the search field is first responder and the main panel shows Home. Focusing the field must not wait for Keychain, network, or WebKit.
- Return submits the query. There is no search-as-you-type (`sendsWholeSearchString = YES`). Esc clears the field text but keeps the current results.
- ↓ in the field moves focus to the track list and selects row 1.
- Submitting clears the list immediately and shows a loading state. A response from an older query generation is never displayed.
- **Results header:** “Songs” at 22 pt semibold, with `Results for “<query>”` beneath it at 14 pt, subdued.
- **Continuation:** when the last loaded row scrolls into view, the next page is requested. A centered spinner row sits at the bottom of the list. At most one continuation request is in flight.

### Track list (shared by search and playlists)

The track list is an `NSTableView` with custom row and cell views. It has a plain style, a clear background, no grid lines, and a custom header row.

| Column | Contents |
|---|---|
| `#` (40, right-aligned, subdued) | Search: result index. Playlist: server position, which tells duplicate occurrences apart. On hover: a play button (Play Now). On the current entry’s video: equalizer bars in accent, or a static `speaker.wave.2.fill` when Reduce Motion is on. |
| Title (flexible, min 180) | A 40 pt recording thumbnail, then the title (14 pt medium) above the artists (13 pt, subdued, joined with “, ”). On the current entry’s video, the title is in accent. |
| Album (flexible, min 120) | 14 pt, subdued, or “—” when absent. Hidden while the main panel is narrower than 560 pt. |
| Duration (64, right-aligned, header shows a `clock` glyph) | Monospaced digits, or “—” when absent. On hover, a “⋯” button appears before the duration and opens the row’s context menu. |

- Rows are 56 pt tall with a 4 pt radius.
- Keyboard focus reveals the same row actions as hover. Hovering a row adds a light fill. Selection adds a stronger fill, and the selected title stays in the text color.
- Multiple selection is allowed. Headers do not sort, columns cannot be reordered, and server order is preserved.
- **Unavailable rows** (private, deleted, or otherwise unplayable) show “Private video” or “Deleted video” in subdued text, with a warning glyph on a neutral tile. There is no hover play button.
  - Play actions are disabled, and double-clicking an unavailable row beeps.
  - Unavailable rows can still be removed.

## Playlists

- **Playlist header:** the top of the scrolling main panel, about 210 pt tall.
  - Use the same flat surface as the track list. Keep the cover and title on a single baseline at the bottom.
  - A 160 pt playlist cover sits 20 pt from the title. It shrinks to 112 pt when the main panel is narrower than 600 pt.
  - Next to the tile, top to bottom:
    - The label “Playlist”.
    - The title in semibold, 40 pt (28 pt when narrow), at most 2 lines.
    - The summary from the current playlist, e.g. “Unlisted · 24 videos” or “Private · 1 video · Read-only”. Use the known item count, which includes unavailable occurrences. Omit the count while it is unknown.
- **Action row:**
  - A 56 pt accent play button (`content.play`) starts the playlist. Queue loaded playable occurrences in server order and play the first. As later pages arrive, insert their playable occurrences after this batch. Give the button the AX label “Play playlist” and show its loading state during pagination.
  - A trailing ellipsis groups Add to Queue, Reload and Open on YouTube.
- Selecting a playlist loads its first page. Further pages load on scroll, as in search.
- **New Playlist** (⌘N, the “+” button, or the bottom item of Add to Playlist) opens a dark sheet aligned to the main panel:
  - Keep sheets, menus and success toasts clear of the playing video. Pause before presenting a native modal if the available geometry would cover the video. Dismissing it leaves playback paused.
  - The sheet has the title “New playlist”, a Name field (required, trimmed, at most 150 characters), and the text “Private — only you can see it.”
  - It has a “Cancel” text button and a solid “Create” pill. Create stays disabled while the name is blank.
  - While the request is submitting, the Create pill shows a spinner and every control is disabled.
  - On success from ⌘N or “+”, the playlist appears in the library and is selected.
  - On success from Add to Playlist, the selected songs are added to the new playlist and the view does not change.
  - On failure, the sheet stays open with an inline error.
- **Add to Playlist ▸:** show a compact destination picker anchored to the initiating control in the main panel. Keep writable playlists in library order, each with a small cover and name. A local Find a playlist field filters the loaded destinations. A separated New Playlist… item opens the existing create sheet. Type or use the arrow keys, Return chooses, and Esc restores focus to the source row.
  - Selected rows are inserted in selection order. Adding a song that is already in the playlist is allowed.
  - The library row shows its spinner while the inserts run. When they finish, a toast reads “Added to Drive”, and a visible target playlist reloads.
- **Remove from Playlist** (Delete key, Song menu, or context menu in a writable playlist) acts on the selected occurrences, identified by their playlist-item IDs:
  - A dark modal asks `Remove “<title>” from “<playlist>”?` (or “Remove 3 songs…”), with the text “This changes the playlist on YouTube.”
  - It has a solid “Remove” pill and a “Cancel” text button. Cancel is the default button and holds the focus ring.
  - After confirmation, the rows drop to 40 % opacity with a spinner in the duration cell until the server confirms. Then they disappear, and a toast reads “Removed from Drive”.
  - On failure, the rows are restored and the error banner appears.
- **Edit serialization:** edits to the same playlist run one after another. The UI does not block further edits. It keeps the spinner until the queue of edits is drained.
- **Write timeout:** the banner reads “Checking “Drive”…” while the playlist reloads. It then reads “Couldn’t confirm the change to “Drive”. The playlist was reloaded — check it before trying again.” with Try Again and a close button.
- **Signed out:** Add to Playlist and New Playlist are disabled.
- **Read-only build (`youtube.readonly`):** Add to Playlist, New Playlist, Remove from Playlist, and the “+” buttons are hidden entirely.

## Queue and playback

**Song actions** come from the Song menu, the row context menu, the row “⋯” button, and the keyboard. They apply to the focused list’s selection, in order:

| Action | Trigger | Effect |
|---|---|---|
| Play Now | Double-click, Return, hover play button | On a single row in Search or a playlist, replaces the queue with that whole list and starts at the row. Otherwise (multi-select, and the menu’s Play Now) inserts new entries right after the current entry, makes the first one current, and plays it. |
| Play Next | Menu | Inserts right after the current entry. The newest Play Next ends up first. Playback is not interrupted. Toast: “Playing next”. |
| Add to Queue | Menu | Appends to the end. Playback is not interrupted. Toast: “Added to queue”. |
| Open on YouTube | Menu | Opens `youtube.com/watch?v=<id>` in the default browser, and pauses first if the song is the current entry. |
| Remove from Queue | Delete key in the queue card | Removes those entries. Removing the current entry acts as Next first. If the queue becomes empty, playback stops and the panel shows its placeholder. |

- Play Now, Play Next and Add to Queue create new `EntryId`s, so the same song can be queued twice.
- Previous restarts the current track when it is more than 3 s in or there is no history. Otherwise it goes back to the previous entry.
- In the queue card, double-click or Return plays that entry.
- When the queue was empty, Play Next and Add to Queue make the first entry current but do not play it. The Now Playing panel opens, and the placeholder reads “Press play to start”. WebKit starts only when playback starts.
- **Visible selection:** a queue command updates the current-entry highlight, the panel and bar titles, and the artist synchronously, before the embed loads. This keeps the 100 ms target.

### Now Playing panel, top to bottom

The header and embed stay fixed. At normal height, only the queue card scrolls. The compact-height fallback is specified under Resizing.

1. **Header (56):** “Now playing” at 15 pt semibold. On the right:
   - A “⋯” button with a menu: Add to Playlist, Remove from Queue, and Open on YouTube.
   - A close ✕ button. It hides the panel, which pauses playback.
2. **Embed:** inset 16 pt on each side, 16:9, on black. It has no corner rounding and nothing overlaps it.
   - The embed’s own controls stay on, and its own full-screen button is off (`fs=0`).
   - Before WebKit starts, a placeholder tile with a `music.note` glyph reads “Nothing playing” or “Press play to start”.
3. **Title block:** the title at 20 pt semibold (one line, tail truncation), with the artists beneath it at 14 pt, subdued. A trailing 32 pt outlined “+” circle opens Add to Playlist.
4. **Notice card:** present only when needed, and pushes the queue card down. It is an inline notice with a warning glyph:
   - **Blocked embed:** “This video can’t be played here.” with a solid “Skip” pill and an “Open on YouTube” text button. The entry stays current, and nothing advances automatically.
   - **WebKit restarted:** “Player restarted. Press play to resume.” The entry is cued at its last observed position, rounded down to whole seconds.
5. **Queue card:**
   - A section on the panel surface, separated from metadata by a 1 pt divider. Its header “Queue · N” is 15 pt semibold, and it has a trailing “Clear” text button.
   - A 48 pt queue row contains the title and artist. Use the leading space for the current-entry indicator.
   - The current entry has an accent title, with an equalizer beside the title.
   - Played entries above it use muted text.
   - The current entry scrolls into view when it changes. The display order is the queue order, and shuffle does not reorder the rows.

### Player bar (always visible)

The bar is 72 pt tall on the base color, in three zones.

- **Left (30 %):**
  - A 56 pt recording thumbnail, the title (14 pt, `bar.title`), and the artists (12 pt, subdued, `bar.subtitle`).
  - An outlined “+” circle (`bar.add`) opens Add to Playlist.
  - The zone is empty when nothing is current.
- **Center (40 %, at most 720):**
  - **Button row:** `shuffle`, `backward.end.fill`, a play/pause button (32 pt solid circle with a dark glyph), `forward.end.fill`, and `repeat`/`repeat.1`.
  - Active shuffle and repeat are drawn in accent with a 4 pt dot beneath them.
  - Previous is disabled when there is no history. Next is disabled when `Queue` has nothing to advance to.
  - The play/pause glyph reflects the state the embed reports, including clicks on the embed’s own controls.
  - **Progress row:** the elapsed time, a 4 pt track, and the total duration, with the times at 11 pt, subdued, in monospaced digits.
    - The track fills in the text color. On hover the fill turns accent and a knob appears.
    - Dragging seeks the embed, and the bar does not jump back while it is being dragged.
    - A small spinner replaces the elapsed time while the video buffers.
    - Polling stops while playback is paused.
- **Right (30 %):**
  - A Now Playing panel toggle (`bar.playerToggle`), drawn in accent with a dot beneath it while the panel is shown.
  - A speaker glyph that toggles mute, and a 96 pt volume track that drives the embed’s volume.
- With an empty queue, every transport control is disabled and drawn in muted color.

### Visibility invariant

Whenever the embed is playing, the Now Playing panel is visible, the embed is at least 360×202 pt, and the window is on screen and not minimized.

- Pausing triggers: minimizing the window, hiding the app (⌘H), or hiding the panel (⌥⌘P, the panel ✕, or `bar.playerToggle`). Restoring any of them does not resume playback.
- A play command (Space, Play/Pause, Next, Previous, Play Now) issued while the panel is hidden shows the panel first, then plays.
- **End of queue with repeat off:** playback stops, the last entry stays current, and Play replays it.
- With Repeat One, the entry replays on natural end only. Next still advances.

## Resizing

| Rule | Value |
|---|---|
| Default window size | 1180×740 |
| Minimum window size | 860×640 |
| Width at minimum | 8 + rail 72 + 8 + main 360 + 8 + panel 392 + 8 = 856 |
| Embed at minimum panel width | (392 − 32) × 16:9 = 360×202, which meets the RMF 200×200 minimum |
| Height at minimum | top bar 64 + panel (header 56, embed 202, title 64, queue header 44, 2 rows 96, gaps 26) + 8 + player bar 72 ≈ 632 |

- Derive the header and column layout from the main panel’s actual width after each resize. Below 600 pt the playlist tile shrinks. Below 560 pt the Album column hides. Both return when space allows.
- When the main panel would fall below 360 pt, collapse the library to its 72 pt rail. If a user-expanded player would still crowd the main panel, reduce the player toward 392 pt. At 860 pt the three panel widths are 72, 364 and 392 pt, with 32 pt left for margins and gaps.
- The Now Playing panel does not collapse automatically.
- With the panel hidden, the library stays expanded down to the minimum window width.
- At minimum height, keep the header and video fixed. If a wide player or a wrapped notice crowds the queue, let the area below the video scroll as a unit. Queue actions and the complete notice remain reachable by keyboard.
- **Full screen (⌃⌘F):** uses the same layout. The panel keeps its 560 pt maximum.

## Visual design

The theme is dark only. The window forces `NSAppearance.darkAqua`, so native menus, the menu bar extras of the window, and sheets match. The neutrals carry a slight warm cast, so the mocha accent belongs to the palette rather than sitting on top of it. Every value lives in `macos/ui/theme.rs`. View code calls a token function and never writes a hex value.

| Token | Value | Use |
|---|---|---|
| base | #0C0B0A | Window background, panel gaps, top bar, player bar |
| surface | #161412 | Panels and the text field in the create sheet |
| elevated | #201D1A | Cards and search pill |
| highlight | #2B2723 | Selected library row, pill hover, notice card |
| dialog / popover | #221F1C / #26231F | Sheets / Add to Playlist popover |
| tile | #27231F | Artwork placeholder |
| control | #35302A | The privacy toggle well and the popover filter field |
| tint | #F4EFE8 at an alpha | Every translucent overlay: row hover 7 %, row selected 18 %, divider 10 %, button hover 8 to 15 % |
| text | #F4EFE8 | Titles and the focus ring |
| subdued | #B3AA9F | Artists, metadata, header labels, times |
| subdued-selected | #DCD4CA | Artists on a selected queue row |
| muted | #776E65 | Disabled controls |
| accent | #D9C29E (beige) | Now-playing title and equalizer, active shuffle, repeat and panel toggle, hovered progress fill |
| accent-fill / hover / disabled | #8B6646 / #9A7352 / #3E3128 (brown) | Big play button |
| on-accent | #F4EAD9 | Glyph on the accent fill. A disabled accent circle draws its glyph in muted. |
| pill / pill-hover | #EEE6DA / #F8F2EA | Solid pills, the transport play button and the toast |
| on-pill | #1F1913 | Text and glyphs on a pill |
| track / track-disabled | #4A443E / #2E2A26 | Progress and volume track |
| avatar | #7A5C3E, #8A6A4A, #6B4E36, #5E6B4E, #7A4E44, #4E5A63, #6E5A6E | Channel initial circle, chosen by a hash of the channel ID |

WCAG contrast on surface is 16.1:1 for text, 8.0:1 for subdued and 10.6:1 for accent. The accent fill is 3.6:1 against surface and its glyph 4.3:1 against the fill, both above the 3:1 floor for graphics. On-pill on pill is 14.1:1.

**Type:** Inter 4.1, bundled in `resources/Fonts` and registered through `ATSApplicationFontsPath`. Text under 20 pt uses the Inter text cut. Semibold at 20 pt and above uses Inter Display, which is drawn for title sizes. Nothing is bold, and semibold is the heaviest weight. When the bundled font is missing, as in an unbundled `cargo run`, each helper falls back to the system font at the same weight.

- Page title: 40 pt semibold, or 28 pt when narrow.
- Section and state title: 22 pt semibold.
- Now Playing title: 20 pt semibold. Sheet titles: 20 pt and 17 pt semibold.
- Panel title: 15 pt semibold.
- Row title: 14 pt medium.
- Secondary text: 13 pt.
- Bar title: 13.5 pt medium, and bar artists 12 pt.
- Times and track numbers: Inter with tabular figures, at 11 pt and 13 pt.
- Button labels: 12.5 pt semibold on pills, 12.5 pt medium on text buttons.

**Shapes:**

- Panels and cards have an 8 pt radius. Rows and small tiles have a 4 pt radius.
- Buttons are pills or circles.
- SF Symbols use the semibold weight.
- The embed is never rounded.

### Artwork

| Surface | Image placement |
|---|---|
| Library and playlist header | Reuse the playlist cover at 48 pt in the library or rail and 160 pt in the header. A small cover next to a destination name helps distinguish similarly named playlists in Add to Playlist. |
| Search and playlist rows | Put one 40 pt thumbnail beside the title and artist. Square album art fills the slot. Fit landscape video thumbnails on a neutral background so subjects and embedded text remain visible. |
| Playback | Repeat the current item’s thumbnail once, at the bottom left where it identifies the transport. The right-hand pane already has the video. Keep its metadata, queue and error notice text-led. |
| Missing art | Keep the slot size and show one subdued music or playlist glyph on a plain neutral tile. For private or deleted entries, use the unavailable glyph. Text, selection and play actions render immediately. |

The current Rust song and playlist summaries lack image URLs. Carry an optional thumbnail from the existing provider response through its adapter and model. Load visible images asynchronously, keep decoded thumbnails in memory for reuse, and check the represented ID when a reused cell receives an image. Use the returned image from the matching recording or playlist. Opening an edit sheet, searching and playing all work with missing artwork. Decorative thumbnails are excluded from VoiceOver.

**Controls:**

- Every clickable element is an `NSButton` subclass, or a standard control with a custom layer, so AX roles come for free.
- Hover uses `NSTrackingArea`.
- Keyboard focus draws a 2 pt ring in the text color.

**Feedback:**

- **Toast** (`toast`): success messages appear in a solid rounded pill with dark 13.5 pt medium text, centered within the main panel, 16 pt above the player bar, for 3 s.
- **Banner** (`banner`): errors appear in an inline elevated card at the top of the main panel. It has a warning glyph, text, an optional solid pill action, and a close button.
  - There is a single slot, and the newest banner replaces the previous one.
  - Errors never dismiss themselves.
- Spinners appear only after 250 ms of loading.

**Accessibility settings:**

- **Increase Contrast:** subdued becomes #D6CEC4, muted becomes #A69C91, row hover and selection rise to 11 % and 24 %, and dividers rise to 25 %.
- **Reduce Motion:** the equalizer is static, toasts fade without sliding, and panel collapse is not animated.

## Loading, empty, and error states

Main-panel states are centered (`content.state`). Each has a 40 pt SF Symbol (subdued), a title (22 pt semibold), a sentence (14 pt, subdued), and an optional solid pill button.

| Surface | State | Title / sentence | Action |
|---|---|---|---|
| Home | Loading | Spinner, with “Loading Home” | none |
| Home | Network error | “Can’t reach YouTube Music” / “Check your connection and try again.” | Try Again |
| Home | Unreadable response | “Home isn’t working right now” / “YouTube Music sent a page this version can’t read.” | Try Again |
| Search | Loading | Spinner, with `Searching for “q”…` | none |
| Search | Empty | “No songs found” / `Nothing matched “q”. Check the spelling or try fewer words.` | none |
| Search | Network error | “Can’t reach YouTube Music” / “Check your connection and try again.” | Try Again |
| Search | Unreadable response | “Search isn’t working right now” / “YouTube Music sent results this version can’t read.” | Try Again |
| Search / playlist | Continuation failed | Bottom row: “Couldn’t load more.” | Try Again (outlined pill) |
| Playlist | Loading | The header renders immediately with the known title, and spinner rows appear below it | none |
| Playlist | Empty | Header, then “This playlist is empty” / “Find songs with search, then use Add to Playlist.” | none |
| Any account call | Credential expired or revoked | Banner “Reconnect your Google account to see your playlists.” The library shows the Expired card, and the account control shows “Reconnect”. | Reconnect |
| Any account call | Quota exceeded | Banner “YouTube’s daily request limit for yt-rust was reached. Try again later.” | none |
| Disconnect | Confirm | Modal “Disconnect your Google account?” / “Your playlists will be removed from this Mac. Nothing changes on YouTube.” | Disconnect / Cancel |

Library states are listed under [Library panel](#library-panel).

The unreadable-response state and the empty state must never be confused. Their VoiceOver announcements differ as well.

**Disconnect** clears the library and drops pending edit spinners silently. If a playlist is showing, the view switches to search. The queue and playback stay as they are, because queue entries carry only video data.

## Menus and keyboard

| Menu | Items (shortcut) |
|---|---|
| yt-rust | About · Connect Google Account… / Disconnect “<channel>”… · Hide (⌘H) · Quit (⌘Q) |
| File | New Playlist… (⌘N) · Close Window (⌘W, quits) |
| Edit | Standard items · Find ▸ Search (⌘F) |
| View | Home (⇧⌘H) · Collapse/Expand Library (⌃⌘S) · Show/Hide Now Playing (⌥⌘P) · Reload (⌘R: refetches Home, re-runs the search or reloads the playlist) · Enter Full Screen (⌃⌘F) |
| Song | Play Now (↩) · Play Next · Add to Queue · Add to Playlist ▸ · Remove from Playlist (⌫) · Remove from Queue (⌫) · Open on YouTube |
| Controls | Play/Pause (Space) · Next (⌘→) · Previous (⌘←) · Increase Volume (⌘↑) · Decrease Volume (⌘↓) · Shuffle ✓ · Repeat ▸ Off / All / One · Clear Queue |

- Context menus are native `NSMenu`s in dark appearance, with an SF Symbol on each item. They contain the same Song items, so every action is reachable without a mouse.
- Menu items are disabled, not hidden, when their target is invalid. The read-only build is the exception: it hides edit items.
- Space toggles playback only when the first responder is not a text input.
- **Tab order:** search pill → account control → library → main panel (action row, then track list) → Now Playing panel (header buttons, then queue) → player bar, left to right. This holds with Full Keyboard Access.
- Esc cancels modals. Return activates the default button.

## Accessibility

- **Labels:** every icon-only control has an accessibility label and a tooltip, and the label changes with state:
  - `transport.playPause` reads “Play” or “Pause”.
  - `transport.shuffle` is a toggle with a value of on or off.
  - `transport.repeat` has the value “Off”, “All”, or “One”.
  - Hover-only buttons, such as row play and “⋯”, are always present in the AX tree, even when hidden visually.
- **Seek track:** the label is “Playback position” and the value is “1:02 of 5:20”. Arrow keys move it by 5 s.
- **Volume:** the track’s label is “Volume”. The mute button reads “Mute” or “Unmute”.
- **Rows:** a row’s description combines title, artists, album, and duration. A song row reads “One More Time, Daft Punk, Discovery, 5 minutes 20 seconds”.
  - The current entry is prefixed “Now playing,”, and unavailable rows are prefixed “Unavailable,”.
  - Artwork and fallback glyphs are hidden from AX.
- **WebKit view:** the label is “YouTube player”.
- **Announcements** (`NSAccessibilityAnnouncementRequested`):
  - Search results: “42 songs”.
  - Empty search: “No songs found”.
  - Errors, using the error title.
  - Every toast’s text.
  - A change of track: `Playing “<title>”`.
- **Color is never the only signal:**
  - The now-playing row carries the equalizer or speaker glyph as well as the accent title.
  - Active shuffle, active repeat, and the panel toggle carry a dot as well as their tint.
  - Unavailable rows carry a warning glyph.
- Keep informative text at 4.5:1 or higher on every row background, including selection. Use subdued text for played songs and unavailable titles that the listener can still select. Reserve muted for disabled controls.

### Accessibility identifiers (stable, for UI automation)

`search.field` · `topbar.home` · `topbar.account` · `home.view` · `home.shelf.<n>` · `home.shelf.<n>.showAll` · `home.song.<VideoId>` · `library.panel` · `library.toggle` · `library.new` · `library.card` · `library.connect` · `library.playlist.<PlaylistId>` · `content.header` · `content.play` · `content.table` · `content.state` · `content.state.title` · `content.state.action` · `content.footer` · `banner` · `banner.action` · `toast` · `player.pane` · `player.close` · `player.placeholder` · `player.web` · `player.title` · `player.subtitle` · `player.notice` · `player.notice.skip` · `player.notice.youtube` · `queue.header` · `queue.table` · `bar.title` · `bar.subtitle` · `bar.add` · `bar.playerToggle` · `transport.previous` · `transport.playPause` · `transport.next` · `transport.shuffle` · `transport.repeat` · `transport.seek` · `transport.elapsed` · `transport.remaining` · `transport.volume` · `sheet.newPlaylist.name` · `sheet.newPlaylist.create`

## Acceptance criteria (Tart VM UI run)

### Preconditions

- A Tart macOS VM at the app’s deployment target, with the packaged and signed `.app` installed under its real bundle ID.
- Use the packaged foreground self-test from ARCHITECTURE.md with fixture-backed services. Route input through the window's controls and menus. Capture the default layout, minimum layout, and any visual failure. An external AX driver needs guest Accessibility permission only for the checks it drives.
- Use fixture searches with known results, empty pages, delayed continuations and request failures for S-2 through S-7. Inject the S-7 failure at the search adapter so the VM test connection stays up.
- For live-provider verification, repeat the search and embed paths with guest networking enabled. Run the signed-in account round-trip with a dedicated test account and complete Google consent in the guest browser.
- Timing targets from ARCHITECTURE.md are measured on bare-metal Apple silicon, not in the VM.
- If the VM cannot decode video, the playback criteria (P-*) are run on a real Mac per architecture step 1, and the VM run records them as blocked.

### Search

| ID | Steps | Pass when |
|---|---|---|
| S-1 | Launch. | The window is visible, and `search.field` has AXFocused true. `content.state.title` reads “Search for songs”. `library.card` shows the signed-out card. `player.pane` and `player.web` are absent, and no WebKit content process is running for the app. Every transport control is disabled. |
| S-2 | Type a common artist and press Return. | `content.table` shows at least 1 row with a non-empty title and artist. `content.header` reads “Songs” and contains the query. Duration cells match `m:ss` or “—”. |
| S-3 | Press ↓ in `search.field`. | `content.table` is focused, and row 0 is selected. |
| S-4 | Scroll to the last row. | `content.footer` shows a spinner, then the row count increases. |
| S-5 | Start a continuation load (S-4), then immediately submit a different query. | Only rows for the second query appear. The header names the second query, and the row count is unchanged 3 s after the first load would have finished. |
| S-6 | Submit a nonsense query (for example `qqxzv zzkkjw 0000`). | The empty state reads “No songs found” and is not the error state. |
| S-7 | Make the search fixture return a network failure on the first submit and results on retry. Press `content.state.action`. | The first submit shows “Can’t reach YouTube Music”. After Try Again, results appear. |
| S-8 | Press Space in `search.field`. | A space is inserted, and playback state does not change. |
| S-9 | Open a playlist, click `search.field`, then press Return. | The click keeps the playlist open and focuses the field. Return shows the results for the query. |

The unreadable-response state is covered by parser tests with a fixture, not by the VM run.

### Queue and playback

| ID | Steps | Pass when |
|---|---|---|
| P-1 | Double-click row 0. | `player.pane` and `player.web` appear. `player.title` and `bar.title` equal the row title. `queue.table` has 1 row prefixed “Now playing”, and row 0 in `content.table` is also prefixed “Now playing”. Within 10 s, `transport.playPause` has the label “Pause” and `transport.elapsed` increases. |
| P-2 | Add to Queue on rows 1 and 2, then Play Next on row 3. | `queue.header` reads “Queue · 4”, and the order is [row 0, row 3, row 1, row 2]. `toast` appeared for each action. `transport.elapsed` kept increasing throughout. |
| P-3 | Press ⌘→, then ⌘←. | `player.title`, `bar.title`, and the “Now playing” row move to the row 3 entry, then back. Each change is visible in the next AX snapshot. |
| P-4 | Focus `content.table`, then press Space twice. | The label goes from Pause to Play to Pause. |
| P-5 | Click the center of `player.web` (the embed’s own control). | `transport.playPause` changes label within 1 s. |
| P-6 | Set `transport.seek` to 50 %. | `transport.elapsed` is within 3 s of half the duration. |
| P-7 | While playing, press ⌘M, wait 5 s, and restore. Repeat with ⌘H, with ⌥⌘P, and with `player.close`. | After each, the label is “Play” and the elapsed time did not advance while the player was hidden. After the panel is hidden, pressing Space shows `player.pane` and plays. |
| P-8 | Set Repeat to One, seek to 3 s before the end, and wait. | The same entry restarts, and the queue position is unchanged. |
| P-9 | Set Repeat Off, make the last entry current, seek near its end, and wait. | The label is “Play”, and the last entry is still current. |
| P-10 | Queue a recording recorded in the test plan as embedding-blocked. | `player.notice` is shown with `player.notice.skip` and `player.notice.youtube`, and the entry stays current. Skip advances. |
| P-11 | While playing, kill the app’s WebKit content process. | `player.web` reappears, and `player.notice` reads “Player restarted…”. Play resumes the same entry near its prior position. |
| P-12 | Select the current entry in `queue.table` and press ⌫. | The next entry becomes current. Removing every entry shows `player.placeholder` and disables the transport. |
| P-13 | Run P-1 through P-3 using only the keyboard (⌘F, typing, Return, ↓, Return, Tab, and the menu shortcuts). | All the same pass conditions hold. |

### Layout, appearance, and accessibility

| ID | Steps | Pass when |
|---|---|---|
| L-1 | While playing, resize the window to its minimum. | The window does not go below 860×640. The `player.web` frame is at least 360×202. `library.panel` is 72 pt wide (rail), and the Album column is hidden. Every `transport.*` element has a frame within the window, and playback continues. |
| L-2 | Relaunch. | The window frame and panel widths are restored, and the queue is empty. |
| L-3 | Switch macOS to light mode, then enable Increase Contrast. | The app stays dark, and the colors match the token table (screenshot review). Subdued text gets brighter with Increase Contrast. |
| L-4 | Enumerate the AX tree. | Every identifier in the list above exists when its state applies. No `AXButton` or `AXSlider` has an empty label or description, and hover-only buttons are present. |
| L-5 | Enable Reduce Motion while playing. | The now-playing row shows the static speaker glyph instead of animated bars. |
| L-6 | Supply a playlist cover, a square song image, a wide thumbnail and one missing image through local fixtures. Delay image completion and scroll the rows offscreen and back. | The title, artist, position and row height are stable before and after loading. Each image matches its item, the wide thumbnail retains its full frame, and the missing image shows a neutral glyph. VoiceOver reads the row once. |
| L-7 | Capture signed-out search, connected results, playlist detail, the add picker, removal confirmation, and Now Playing at normal and minimum size. | A single search field and transport retain their positions. Selection and edit focus remain visible, the queue can scroll, and the video is fully exposed whenever playing. |

### Account ★

| ID | Steps | Pass when |
|---|---|---|
| A-1 | Signed out: open the Song menu on a result. | Add to Playlist and New Playlist are disabled. `library.connect` reads “Connect Google Account”, and so does `topbar.account`. |
| A-1a | On a fresh installation without a registered desktop client, click Connect. Switch back to yt-rust, cancel setup, then click Connect again. | The default browser opens Google Cloud's client setup. Cancel returns the app to its signed-out state. The setup sheet can import the downloaded JSON and continue directly to browser authorization. |
| A-2 | Activate `library.connect`, then Cancel. Activate it again and complete sign-in. | After Cancel, the card returns to the signed-out state. After sign-in, `library.playlist.*` rows appear, or the Empty card. `topbar.account` shows the channel initial. |
| A-3 | Click `library.new` and create “yt-rust AC <timestamp>”. | The playlist is selected in the library, and `content.state.title` reads “This playlist is empty”. |
| A-4 | Add the same search result to that playlist twice, then open it. | Two rows, #1 and #2, have the same title. A toast “Added to …” appeared each time. |
| A-5 | Select #2, press ⌫, and confirm Remove. | One row (#1) remains. After ⌘R and on youtube.com, the playlist has exactly one occurrence. |
| A-6 | Open a multi-page fixture playlist and press `content.play`. | The first playable song starts, and the queue eventually contains each playable occurrence in playlist order. |
| A-7 | Quit and relaunch. | `search.field` is focused and accepts a query before the playlists finish loading. The playlists then load without signing in again. |
| A-8 | Revoke the app at Google Account → Security → Third-party access, then press ⌘R on a playlist. | The banner shows “Reconnect your Google account…”, the library shows the Expired card, and `topbar.account` reads “Reconnect”. |
| A-9 | Choose Disconnect from the `topbar.account` menu and confirm. | The library is in the signed-out state, the main panel shows search, and the queue is unchanged. The Keychain lookup for the app’s service fails. |
| A-10 | Read-only build. | Add to Playlist, New Playlist, Remove from Playlist, `library.new`, and `bar.add` are absent. |

Quota errors and write timeouts that occur after submission are verified with the fake `youtube.rs` responses from ARCHITECTURE.md, not in the VM.

## Non-goals

These are out of scope for this design:

- Any Spotify brand asset, including name, logo, Circular or Spotify Mix type, copy, and its brand green.
- Back and forward navigation history, a home feed, browse tiles, or search filter chips other than Songs.
- Lyrics, devices, friend activity, a mini player, Dock or Now Playing (Control Center) integration, or a menu-bar extra.
- Drag and drop, queue reordering, or dragging songs onto the library.
- Renaming or deleting playlists, or reordering playlist rows.
- Cover editing and custom cover uploads.
- Search-as-you-type or search history.
- Background playback.
- Restoring the queue at launch.
- A settings window.
- A light theme.
