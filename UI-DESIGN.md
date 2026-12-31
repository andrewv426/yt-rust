# yt-rust UI design

This document describes the single AppKit window of yt-rust: its layout, colours, motion, text and behaviour. [ARCHITECTURE.md](ARCHITECTURE.md) describes the code behind it.

Every control, menu item and shortcut sends one `Message` to `App::update`. Views draw what is in `App`. All view code is in `src/macos/`.

## The idea

**Colour means sound.** The app is black, white and grey. The only colour comes from the cover of the song that is playing, and it shows only while sound is coming out. When you pause, the colour drains to grey.

Four rules follow from that:

- The window is one flat canvas. Hairlines and spacing separate its parts. There are no cards and no floating panels.
- The accent marks only what is playing: the playhead, the title of the current song and the equalizer. Buttons, selection, focus and links use ink.
- Movement shows where something went or came from. Nothing moves for decoration.
- A message appears next to the thing it is about. Nothing covers the list.

## Window

```
┌──────────────┬────────────────────────────────────────────┬──────────────────┐
│ ● ● ●     ▤  │  ‹  Search songs, artists, albums          │ Up next    Clear │ 48
│ ⌂ Home       ├                                            ├                  │
│              │  ┌────┐ Drive                              │ ▮▮ One More Time │
│ Playlists  + │  │    │ Private, 24 songs, 1 hr 38 min     │ ┌┐ Aerodynamic   │
│ ▫ Drive      │  └────┘ (Play) (Shuffle)  ⋯                │ └┘ Digital Love  │
│ ▫ Focus      │                                            │                  │
│              │  #  Title          Artist     Album   Time │                  │
│              │  1  ▫ One More …   Daft Punk  Disco…  5:20 │                  │
│ ◦ Account    │  2  ▫ Aerodynamic  Daft Punk  Disco…  3:27 │                  │
├──────────────┴━━━━━━━━━━━━━━━━━━━━━━━━━━━━──────────────┴──────────────────┤ playhead
│ ▫ One More Time   +          ⤨  ⏮  ⏸  ⏭  ↻           1:02 / 5:20   ◁  ≡     │ 64
│   Daft Punk                                                                 │
└─────────────────────────────────────────────────────────────────────────────┘
```

| Part | Contents | Width in pt |
|---|---|---|
| Sidebar (`library.panel`) | Home, the playlists and the account. It runs the full height of the window, under the traffic lights. | 208, adjustable from 180 to 320, or a 76 pt rail |
| Main column | The toolbar, then Home, search results, a playlist, an artist, an album or the listening room. | What is left, at least 360 |
| Queue (`queue.pane`) | The songs that play next. Closed until you open it. | 296 |
| Player strip | The current song, transport, time, volume and the queue button. The playhead is its top edge. | Full width, 64 tall |

The window opens at 1180×740 and cannot go below 860×640. macOS restores its frame. The app also remembers the sidebar's width and whether it was collapsed. The queue is empty after a relaunch.

Closing the window quits the app. Playback continues while the window is minimized, hidden or behind another window.

### When space runs out

- If the main column would fall below 360 pt, the sidebar becomes a rail. It returns when there is room again.
- When the main column is 600 pt wide or less, the album column hides, the header cover shrinks from 128 to 96 pt, and the page title from 32 to 26 pt.
- Home shows two columns when the main column is at least 720 pt wide, otherwise one.
- The room's cover is 420 pt in a main column of at least 1100 pt, 320 pt from 760 pt, and 220 pt below that. It never goes below 160 pt. The room lists up to five upcoming songs, or three when the main column is narrower than 1000 pt.

## Toolbar

The toolbar is 48 pt tall. Empty toolbar space drags the window.

- **Back** (`content.back`) returns from an artist or album page. ⌘[ does the same.
- **Search** (`search.field`) holds the placeholder "Search songs, artists, albums". It has focus at launch.
- **Page title and play button** (`toolbar.title`, `toolbar.play`) appear after the page's own header scrolls away.

### Search field

Clicking the field, pressing ⌘F or pressing `/` focuses it and keeps the page you are on. Only Return leaves the page.

While you type, a list (`search.suggestions`) opens under the field:

1. `Search YouTube Music for "…"` is always the first row. Return runs it.
2. Up to four songs from playlists already loaded in memory.
3. Up to four playlists whose names match.

An empty field shows the first four playlists. Matching ignores case and accents. Typing sends nothing over the network.

The arrow keys move through the list and open it if it is closed. Return chooses. Esc closes the list, and a second Esc clears the field. When there is nothing to suggest, ↓ goes to the track list and selects its first row.

## Sidebar

- **Home** (`topbar.home`) opens Home.
- **Playlists** lists every playlist in the order YouTube returns. A row (`library.playlist.<PlaylistId>`) has a 20 pt cover and the name. A lock marks a playlist you cannot edit. A spinner shows while an edit to that playlist is running. The + button (`library.new`) creates a playlist.
- **Account** (`topbar.account`) sits at the bottom. Its menu shows the channel name and Disconnect.
- **The toggle** (`library.toggle`) switches to the rail and back, as does ⌃⌘S. The rail shows 28 pt covers with the names as tooltips.

When there are no playlists to show, one line of text and at most one button take their place (`library.card`, `library.connect`):

| State | Text | Button |
|---|---|---|
| Signed out | Connect Google to see your YouTube playlists here. | Connect |
| Signing in | Finish in your browser. | Cancel |
| Timed out | The browser didn't finish signing in. | Try again |
| Access expired | Your access expired or was removed. | Reconnect |
| Loading | Grey shapes where the rows will be | none |
| Failed | Couldn't load your playlists. | Try again |
| No playlists | Your playlists will show here. | New playlist |

## Home

Home opens at launch. View ▸ Home (⇧⌘H) returns to it.

- **Quick picks** is the listener's own YouTube "My Mix". It appears only when an account is connected. If it cannot load, Home shows Trending alone.
- **Trending** comes from YouTube Music's public Explore page, with a rank and view count on each row.

Home loads both once per launch and again on ⌘R. Rows are 52 pt tall with a 40 pt cover. Each section shows as many rows as fit the window, and Show all reveals the rest. A click, Return or a VoiceOver press plays the song. Right-click opens the song menu.

## Song lists

Search results, playlists, artist pages and album pages use the same list (`content.table`). A row is one 40 pt line:

| Column | Contents |
|---|---|
| # | The position. It becomes a play button under the pointer. On the current song it is the equalizer. |
| Title | A 28 pt cover and the title |
| Artist | Links to the artist's page |
| Album | Links to the album's page |
| Time | The length. An Add to playlist button appears before it under the pointer. |

- Double-click or Return plays the song and queues the rest of the list after it.
- One highlight glides between rows as the pointer moves. Selection has its own, stronger fill.
- Several rows can be selected. Lists keep the order YouTube returns and cannot be sorted.
- Private, deleted and otherwise unplayable entries read "Private video", "Deleted video" or "Unavailable video". They cannot be played, but they can be removed from a playlist.
- More rows load when the last one scrolls into view. If that fails, the footer (`content.footer`) says "Couldn't load more." with Try again.

**Search results** show the best artist and album match above the songs (`search.match.<n>`), when there is one.

**Playlist, artist and album pages** start with a cover, the title, one line of facts such as "Private, 24 songs, 1 hr 38 min", and the Play (`content.play`) and Shuffle (`content.shuffle`) buttons. A playlist's ⋯ menu holds Add to queue, Reload and Open on YouTube.

## Menus in the window

Every menu inside the window is drawn by the app (`menu.rs`), in the same colours and type as the rest of it. Only the menu bar at the top of the screen is Apple's.

| Opened from | Items |
|---|---|
| A song, by right-click or Control-click | The song menu below |
| A queue row, the same way | Play now, Add to playlist ▸, Remove from queue, Open on YouTube |
| A playlist's ⋯ button | Add to queue, Reload, Open on YouTube |
| The account button | The channel name, Disconnect, and Try again when the playlists did not load |
| A text field, by right-click or Control-click | Cut, Copy, Paste, Select all |

- A menu opens at the pointer, or next to its button. It flips or moves when the screen has no room, and it may reach past the edge of the window.
- The row it was opened on stays highlighted, and nothing behind the menu reacts to the pointer.
- Resting on an item with ▸ opens its list beside it. The list stays open while the pointer travels toward it.
- Pressing, dragging to an item and letting go chooses that item.
- ↑ and ↓ move and skip disabled items. → opens a list and ← closes it. Return or Space chooses. Typing jumps to the item that starts with those letters.
- Esc, a click elsewhere or switching apps closes the menu. The click that closes a menu does nothing else.
- With several songs selected, the first line reads "3 songs".

### Song menu

The song menu has these items, in this order. The Song menu in the menu bar has the same actions, except the two links.

| Item | Effect |
|---|---|
| Play now | Plays the selected songs right away |
| Play next | Puts them right after the current song |
| Add to queue | Puts them at the end |
| Add to playlist ▸ | Lists writable playlists with their covers, then New playlist… |
| Go to artist, Go to album | Opens that page. Shown for a single song. A song with several artists lists them. |
| Remove from playlist | Asks first. Shown in playlists you can edit. |
| Open on YouTube | Opens the video in the default browser |

Items that do not apply are disabled. A read-only build hides the items that edit playlists.

## Player strip

**Left.** The cover (`bar.artwork`), the title (`bar.title`), the artists (`bar.subtitle`) and Add to playlist (`bar.add`). Clicking the cover opens the listening room.

**Centre.** Shuffle, Previous, Play or Pause, Next and Repeat. Previous restarts the song when it is more than 3 seconds in.

**Right.** Elapsed and total time (`transport.elapsed`), the speaker button and the queue button (`bar.playerToggle`). The volume slider (`transport.volume`) opens when the pointer is over the speaker or the slider has keyboard focus. Clicking the speaker mutes.

**The playhead** (`transport.seek`) is the line between the page and the strip, across the whole window. It thickens under the pointer and shows the time there. Dragging seeks when you let go. With keyboard focus, ← and → move 5 seconds. While the song buffers, a short segment moves along the line.

### Messages

"Playing next", "Added to queue", "Added to "Drive"" and similar messages replace the artist line for 2.2 seconds. The line has the id `toast` during that time. While the room is open, the message replaces the album line there.

When a song cannot play, the line reads "Can't play this song" (`player.notice.title`), or "No audio output device" when the Mac has no output. Skip (`player.notice.skip`) and Open on YouTube (`player.notice.youtube`) stay beside it until the song changes. The app does not skip by itself.

## Queue

The queue button and ⌥⌘U open and close the column. Playing a song does not open it.

- Rows are 46 pt tall with a 32 pt cover. The current song has the equalizer and the accent. Played songs above it are dimmed.
- Drag a row to move it. The other rows make room, and the list scrolls when the pointer is near an edge. ⌥↑ and ⌥↓ move the selected row. VoiceOver has Move up and Move down actions.
- Double-click or Return plays a row. ⌫, or the × under the pointer, removes it. Removing the current song goes to the next one.
- Clear empties the queue and stops playback.
- Shuffle does not reorder the rows. Moving a row does not change the current song.

An empty queue reads "Nothing queued. Play a song to start."

## Listening room

The room (`player.pane`) fills the main column with a dark or pale version of the cover's colour. It shows the cover, the title, the artist, the album, the audio format and bitrate, Add to playlist, and the songs that come next. Clicking an upcoming song plays it.

It opens from the cover in the strip or with ⌥⌘P, when a song is loaded. ×, Esc, ⌥⌘P or the large cover closes it. Going to another page also closes it.

## Dialogs and the playlist picker

Dialogs are 360 pt wide on the raised colour, with one solid button. Esc cancels.

| Dialog | Text | Buttons |
|---|---|---|
| New playlist | A name field and "Private. Only you can see it." | Cancel, Create |
| Remove | "Remove "One More Time" from "Drive"?" and "This changes the playlist on YouTube." | Cancel, Remove |
| Disconnect | "Disconnect your Google account?" and "Disconnecting removes your playlists from this Mac. Nothing changes on YouTube." | Cancel, Disconnect |

If creating a playlist fails, the dialog stays open, keeps the name and explains the problem under the field.

**Add to playlist** opens a small list above or below the button you pressed (`popover.addToPlaylist`). It is the same kind of window as the menus, without an arrow. It holds the playlists you can edit, in sidebar order, then New playlist… A filter field appears when there are more than eight playlists. Adding a song that is already in the playlist is allowed.

A removed row dims until YouTube confirms, then disappears. If the removal fails, the row returns and the banner explains.

## Loading, empty and error states

Loading shows still grey shapes where the rows will be, after a quarter of a second. Other states are a short title, a sentence and at most one button, aligned left (`content.state`):

| Where | Title | Sentence | Button |
|---|---|---|---|
| Home, search, artist, album | Can't reach YouTube Music | Check your connection and try again. Anything already playing will keep going. | Try again |
| Home | Home isn't working right now | YouTube Music sent a page this version can't read. | Try again |
| Search | Search isn't working right now | YouTube Music sent results this version can't read. | Try again |
| Search | No songs found | Nothing matched "…". Check the spelling or try fewer words. | none |
| Artist, album | This page isn't working right now | YouTube Music sent a page this version can't read. | Try again |
| Artist, album | Couldn't find "…" | YouTube Music has no page that matches this name. | none |
| Artist, album | No songs here | YouTube Music doesn't list any songs on this page. | none |
| Playlist | Couldn't load this playlist | Check your connection and try again. Anything already playing will keep going. | Try again |
| Playlist | Playlist not found | It may have been deleted on YouTube. | none |
| Playlist | YouTube request limit reached | Try again later. | Try again |
| Playlist | Reconnect your Google account | Your access expired or was removed. | Reconnect |
| Playlist | This playlist is empty | Find songs with search, then use Add to playlist. | Search |

A response the app cannot read and an empty result always look different.

**The banner** (`banner`) is one line between hairlines under the toolbar. It reports account problems and playlist edits that failed or could not be confirmed. It stays until you act on it or dismiss it. A newer banner replaces an older one.

If YouTube does not answer an edit, the banner reads "Checking "Drive"…" while the playlist reloads. It then asks you to check the list before trying again, so an edit is never sent twice by accident.

## Colour

The app follows the system appearance. Every value is in `src/macos/ui/theme.rs` as a dynamic colour. View code calls the token's function and never writes a hex value.

| Token | Dark | Light | Use |
|---|---|---|---|
| canvas | `#0f0f0e` | `#fbfbf9` | The window |
| raised | `#1b1b19` | `#ffffff` | Dialogs, menus, the picker, suggestions |
| ink | `#edece9` | `#171715` | Text, icons, solid buttons, focus rings |
| ink2 | `#9b9992` | `#5f5d57` | Secondary text |
| ink3 | `#66645e` | `#98968f` | Disabled controls only |
| hairline | ink 10% | ink 11% | Lines between parts |
| hover | ink 5.5% | ink 4.5% | The row or button under the pointer, artwork placeholders |
| selection | ink 12% | ink 9% | Selected rows |

`ink3` has a contrast of about 3:1, so nothing people need to read may use it. With Increase Contrast, ink2 becomes ink and hairlines become ink at 30%.

### The accent

`accent.rs` samples each cover once, at 32×32 pixels, off the main thread. It picks the strongest hue and fixes the lightness, so text in the accent stays readable on any cover:

| Colour | Dark | Light |
|---|---|---|
| Accent | OKLab L 0.80, chroma 0.06 to 0.13 | OKLab L 0.45, chroma 0.06 to 0.13 |
| Room | OKLab L 0.23, chroma at most 0.05 | OKLab L 0.91, chroma at most 0.04 |

At any hue, accent text has at least 4.5:1 contrast on the canvas, in the room and on a selected row, in both appearances. The unit test `accent_text_stays_readable_on_every_row_background` checks this. A grey cover has no accent and uses ink.

| State | What the accent parts show |
|---|---|
| Playing | The cover's colour, or ink for a grey cover |
| Buffering | Ink |
| Paused, stopped or unplayable | Grey |

## Type and sizes

Inter 4.1 is bundled in `resources/Fonts`. Sizes of 20 pt and more use Inter Display. Semibold is the heaviest weight. Times use digits of equal width. Without the bundle, as in a plain `cargo run`, the app uses the system font.

- Room title 40 pt, page title 32 pt, section title 15 pt semibold.
- Body 13 pt, secondary text 12 and 11 pt.
- Corners: small covers 3 pt, large covers 4 pt, rows and buttons 6 pt, dialogs, menus and the picker 8 pt. A highlighted menu item has 5 pt corners.
- Icons are SF Symbols, drawn in ink.

## Motion

`motion.rs` holds every duration, curve and spring.

| What | How | With Reduce Motion |
|---|---|---|
| Hover and press | 120 ms ease-out | The same |
| Page and list content | 220 ms, `cubic-bezier(.2, .8, .2, 1)` | 120 ms fade |
| Sidebar and queue column | Spring, response 0.42 s, damping 0.82 | Instant |
| Row highlight, queue rows making room | Spring, response 0.22 s | Instant |
| Cover from strip to room and back | The panel spring, reversible while it moves | 120 ms fade |
| Cover on Next and Previous | Slides left for Next, right for Previous | Fade |
| Accent change, colour draining on pause | 600 ms cross-fade | Instant |
| Play and pause glyph | One shape morphs into the other in 180 ms | Instant |
| Equalizer | Loops while playing, settles to dots on pause | A still speaker symbol |

The playhead is one linear animation that ends when the song does. It restarts only on play, pause, seek, a new song or a resize, so a playing song does not wake the app to move it.

Every render lays out all views and resets their frames. An animated view frame would therefore jump. Animations run on separate `CALayer`s instead, and start from the position on screen, so an interrupted one continues from there. The sidebar and queue widths are the exception. A display link steps them through their spring during layout.

## Menu bar and keyboard

| Menu | Items |
|---|---|
| yt-rust | About, Connect Google Account… or Disconnect, Hide (⌘H), Quit (⌘Q) |
| File | New Playlist… (⌘N), Close Window (⌘W) |
| Edit | Undo, Redo, Cut, Copy, Paste, Select All, Find ▸ Search (⌘F) |
| View | Home (⇧⌘H), Collapse or Expand Library (⌃⌘S), Show or Hide Queue (⌥⌘U), Open or Close Listening Room (⌥⌘P), Reload (⌘R), Back (⌘[), Enter Full Screen (⌃⌘F) |
| Song | Play Now (↩), Play Next, Add to Queue, Add to Playlist ▸, Remove from Playlist (⌫), Remove from Queue (⌫), Open on YouTube |
| Controls | Play/Pause (Space), Next (⌘→), Previous (⌘←), Increase Volume (⌘↑), Decrease Volume (⌘↓), Shuffle, Repeat ▸ Off, All, One, Clear Queue |

- Space types a space in a text field and controls playback everywhere else.
- Media keys and Control Center also control playback.
- Tab goes through the sidebar, the toolbar, the page, the room, the queue and the player strip, in that order.

## Accessibility

- Every button that shows only an icon has a label and a tooltip. The label follows its state, such as "Play" and "Pause", or "Mute" and "Unmute".
- Shuffle is a toggle with a value. Repeat has the value "Off", "All" or "One".
- Buttons that appear under the pointer are always available to VoiceOver.
- A song row reads its title, artists, album and length. The current song starts with "Now playing", and an unavailable one with "Unavailable".
- The playhead is a slider named "Playback position" with a value such as "1:02 of 5:20". The volume slider is named "Volume".
- VoiceOver announces search results, empty searches, errors, strip messages, moved queue rows and each new song.
- Colour is never the only sign. The current song also has the equalizer or the speaker symbol, and active Shuffle and Repeat also have a dot.
- Covers are hidden from VoiceOver.

### Identifiers

The self-test finds views by these ids, so renaming one means changing the test too.

- **Sidebar:** `library.panel`, `library.toggle`, `library.new`, `library.card`, `library.connect`, `library.playlist.<PlaylistId>`, `topbar.home`, `topbar.account`
- **Toolbar:** `content.back`, `search.field`, `search.suggestions`, `search.suggestion.<n>`, `toolbar.title`, `toolbar.play`
- **Page:** `home.view`, `home.shelf.<n>`, `home.shelf.<n>.showAll`, `home.song.<VideoId>`, `content.header`, `content.play`, `content.shuffle`, `content.more`, `content.table`, `content.loading`, `content.state`, `content.state.title`, `content.state.action`, `content.footer`, `search.match.<n>`, `track.artist`, `track.album`, `banner`, `banner.action`
- **Strip:** `bar.artwork`, `bar.title`, `bar.subtitle`, `bar.add`, `bar.playerToggle`, `toast`, `player.notice`, `player.notice.title`, `player.notice.skip`, `player.notice.youtube`, `transport.shuffle`, `transport.previous`, `transport.playPause`, `transport.next`, `transport.repeat`, `transport.seek`, `transport.elapsed`, `transport.volume`
- **Room:** `player.pane`, `player.artwork`, `player.title`, `player.subtitle`, `player.album`, `player.quality`, `player.close`
- **Queue:** `queue.pane`, `queue.header`, `queue.table`, `queue.empty`
- **Dialogs:** `sheet.scrim`, `sheet.newPlaylist`, `sheet.remove` and `sheet.disconnect` with their `.cancel` and `.create` or `.confirm` buttons, `sheet.newPlaylist.name`, `popover.addToPlaylist` with `.search`, `.table` and `.newPlaylist`
- **Menus:** `menu`, `menu.submenu`, `menu.item.<title>`

## Acceptance criteria

`Scripts/vm-selftest.sh` drives the packaged app in a macOS guest and covers most of these rows with fixture data. Run it in both appearances. Timing targets are measured on real hardware, not in the guest.

### Search

| ID | Steps | Pass when |
|---|---|---|
| S-1 | Launch signed out. | `search.field` has focus, `library.card` shows Connect, the queue and the room are closed, and the transport is disabled. |
| S-2 | Search for a common artist. | `content.table` has rows with a title, an artist and a length. |
| S-3 | Signed out, clear the field, then press ↓. | The table has focus and row 1 is selected. |
| S-4 | Scroll to the last row. | More rows load. |
| S-5 | Submit another search while more rows load. | Only rows for the second search appear. |
| S-6 | Search for nonsense. | "No songs found" appears, not an error. |
| S-7 | Fail the first search, then press Try again. | "Can't reach YouTube Music" appears first, then the results. |
| S-8 | Press Space in the field. | A space appears and playback does not change. |
| S-9 | Open a playlist, click the field, press Return. | The click keeps the playlist open. Return shows the results. |
| S-10 | Type part of a song title from a loaded playlist. | The song is in the suggestions, and no request is sent. |

### Queue and playback

| ID | Steps | Pass when |
|---|---|---|
| P-1 | Double-click a row. | The strip shows the song, the time advances, and neither the queue nor the room opens. |
| P-2 | Add rows 1 and 2 to the queue, then Play next on row 3. | The queue order is right, each action shows its message, and playback does not stop. |
| P-3 | Press ⌘→, then ⌘←. | The strip, the queue and the list all follow. |
| P-4 | Seek to the middle. | The time is within 3 seconds of half the length. |
| P-5 | Minimize the window, then hide the app. | Playback continues. |
| P-6 | Set Repeat to One and let the song end. | The same song restarts. |
| P-7 | Turn Repeat off and let the last song end. | Playback stops on the last song. |
| P-8 | Play a song that cannot play. | The notice appears with Skip and Open on YouTube, and nothing skips by itself. |
| P-9 | Move a queue row by drag and with ⌥↑. | The order changes, and the current song stays the same. |
| P-10 | Remove the current queue row, then all of them. | The next song becomes current. An empty queue disables the transport. |

### Layout and appearance

| ID | Steps | Pass when |
|---|---|---|
| L-1 | Resize to 860×640 with the queue open. | The sidebar is a rail, the album column is hidden, and every transport control is inside the window. |
| L-2 | Relaunch. | The window frame and the sidebar width return, and the queue is empty. |
| L-3 | Switch between light and dark while a song plays. | Every part changes at once, including the accent, the room and an open menu or picker. |
| L-4 | Turn on Increase Contrast. | Secondary text and hairlines get stronger. |
| L-5 | Turn on Reduce Motion while a song plays. | The equalizer becomes a speaker symbol, and panels open without a spring. |
| L-6 | Open the room, then close it halfway through. | The cover turns back from where it is. |
| L-7 | Pause. | All colour drains from the window, except in covers. |

### Account

| ID | Steps | Pass when |
|---|---|---|
| A-1 | Signed out, open a song's menu. | The items that edit playlists are disabled. |
| A-2 | Press Connect, then Cancel, then connect fully. | Cancel returns to the signed-out state. Signing in shows the playlists. |
| A-3 | Create a playlist. | It is selected and reads "This playlist is empty". |
| A-4 | Add the same song twice, then remove the second one. | One row remains, here and on YouTube. |
| A-5 | Play a playlist with several pages. | Every playable song joins the queue in order. |
| A-6 | Relaunch while connected. | Search works before the playlists finish loading. |
| A-7 | Revoke access at Google, then reload a playlist. | The banner and the sidebar both offer Reconnect. |
| A-8 | Disconnect. | The sidebar is signed out, the saved `google-sign-in` file is gone, and the queue keeps playing. |

## Not included

- Lyrics, a mini player, a menu bar extra and a settings window.
- Search suggestions from the network, search history and filters other than songs.
- Renaming, deleting or reordering playlists, and dragging songs onto the sidebar.
- Restoring the queue after a relaunch.
- Pages for moods, podcasts and videos.
