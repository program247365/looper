# WORKLOG

## 2026-04-16: Online playback, loading UI, service badges

### What changed
- Added remote URL support through `src/plugin/` with service matchers for YouTube, SoundCloud, and HypeM plus a generic `yt-dlp` fallback
- Added OS cache directory support via `directories::ProjectDirs`
- Local files still play directly, but remote tracks now resolve into `TrackInfo` values that can point at cached files, HTTP streams, or process-backed streams
- Added playlist orchestration in `play_loop.rs`: single tracks loop forever; playlists play each track once and then loop the entire list
- Added bounded background prefetch for playlist tracks
- Added a full-screen loading scene for uncached remote startup with progress, bytes, speed, and ETA
- Added compact cache status support in the playback header
- Added small source badges in the TUI: `YT`, `SC`, `HM`
- Added clearer `yt-dlp` error reporting, especially around YouTube `403` failures and invalid HypeM URLs

### What we decided
- Keep YouTube on a download-first cached path for now because direct/process streaming was less reliable than cached playback with current `yt-dlp` behavior
- Keep SoundCloud and HypeM on the newer hybrid path: prefer stream-first where workable, fall back to download-first
- Put remote startup progress inside the TUI instead of relying on stderr logging
- Use text badges instead of terminal image/SVG rendering for source icons; simpler and much more reliable

### What to revisit
- Cookie/authenticated `yt-dlp` support for YouTube when anonymous access fails
- More robust in-player cache progress after the loading screen handoff
- Optional fallback from text badges to Nerd Font glyphs if portability concerns are acceptable
- More live-service smoke coverage across public playlist URLs

## 2026-04-06: Add ratatui TUI with rodio audio backend

### What changed
- Replaced `play` crate with `rodio` (0.17) for proper audio control (pause/resume, duration probing, `repeat_infinite()` looping)
- Added `ratatui` (0.26) + `crossterm` (0.27) for the terminal UI
- New `src/audio.rs`: `AudioPlayer` struct wrapping `OutputStream` + `Sink`; `_stream` field keeps the audio device alive for the process lifetime
- New `src/tui.rs`: `AppState`, `setup_terminal`/`restore_terminal`, `draw()` with 4-section layout (header, progress bar, animated visualizer, footer)
- Rewrote `src/play_loop.rs` as a 100ms-tick crossterm event loop; tracks loop count via `Instant` elapsed vs. duration (not `Sink::get_pos()` which doesn't reset on `repeat_infinite`)
- Added panic hook to restore terminal before printing panic output
- Keys: `Space` pause/resume, `q` or `Ctrl+C` quit
- Visualizer is simulated (two sine waves per bar, no FFT) — looks good, no audio sample access needed
- Updated `CLAUDE.md` to reflect new architecture and `make` commands
- Added `Makefile` reference (added in prior commit by user)

### What we decided
- Keep `structopt` rather than migrating to `clap` v4 — not in scope
- Simulated visualizer over real FFT — adding FFT would require intercepting the rodio decode pipeline; not worth the complexity for a loop tool
- Duration tracked via `Instant` on main thread, not `Sink::get_pos()`, because `repeat_infinite()` doesn't reset the sink position counter between loops
- `is_paused()` removed from `AudioPlayer` — pause state is tracked in `AppState`, no need to query rodio

### What to revisit
- `total_duration()` returns `None` for some VBR MP3s — progress bar now shows elapsed correctly; total still shows `--:--`
- Loop count stays at 1 when duration is unknown — acceptable for now
- Could add volume control (`+`/`-` keys → `sink.set_volume()`) as a follow-up

## 2026-04-06: Real FFT visualizer + progress time fix

### What changed
- Added `spectrum-analyzer` (1.7) for FFT-based audio analysis
- New `SampleTap<S>` wrapper in `audio.rs`: intercepts samples on rodio's audio thread via `Iterator::next()`, writes to a shared `VecDeque<f32>` ring buffer (8192 cap). Uses `try_lock()` so audio thread never blocks.
- `AudioPlayer` now exposes `sample_buf`, `sample_rate`, `channels`
- `update_visualizer()` in `play_loop.rs`: reads latest 2048 mono samples (down-mixing stereo), applies Hann window, runs FFT, maps bins to 32 log-spaced bands (20 Hz–20 kHz), applies asymmetric smoothing (attack 0.6, decay 0.25)
- Visualizer rewritten as multi-row multi-color bar chart: green (bass) → yellow (mids) → red (treble), 7 inner rows, fills from bottom
- Progress bar now shows elapsed time even when `total_duration()` returns `None` (most VBR MP3s): `0:12 / --:--` instead of `--:-- / --:--`
- Tick rate increased from 100ms to 50ms for more responsive visualizer

### What we decided
- Use `try_lock()` not `lock()` in `SampleTap::next()` — audio thread must never block; occasional missed samples don't matter
- `spectrum-analyzer` chosen over raw `rustfft` — bundles Hann window support and handles windowing/bin extraction cleanly
- Scale multiplier of 8.0 on raw FFT magnitude — tuned empirically; may need adjustment for very quiet/loud tracks
- 32 bands, 2048 FFT window — good resolution without latency

### What to revisit
- Scale factor (8.0) might need tuning per-track; could auto-normalize based on rolling max
- Could add volume control (`+`/`-` keys → `sink.set_volume()`)
- Color gradient could be more granular (lerp across RGB rather than 3 discrete zones)

## 2026-04-06: Scatter visualizer, fullscreen mode, Homebrew distribution

### What changed
- Rewrote visualizer as scatter/particle dot style: deterministic per-cell hash (`cell_noise`) for stable non-flickering dots; quadratic density falloff toward amplitude ceiling
- Color gradient: pink (bass) → amber → yellow → lime → cyan (treble) via `Color::Rgb(r,g,b)`
- Added fullscreen toggle (`f` key): full-window scatter with micro-status bar at bottom
- Replaced Gauge widget progress bar with custom Paragraph: `━━━●──── 0:42/3:12` style
- Added symphonia fallback for VBR MP3 duration (`probe_duration_symphonia` using Xing/VBRI headers); total time now shows correctly for most MP3s
- Added `libc` dep and TTY reattachment (`/dev/tty` dup2) so crossterm works when stdin is a pipe (xargs invocation)
- Fixed `mzk` dotfiles function: now captures `sk` output in `$()` then invokes looper directly instead of piping via xargs
- Published v0.1.0 Homebrew tap: `program247365/homebrew-tap` with `Formula/looper.rb`
- Added `brew tap program247365/tap` + `brew 'program247365/tap/looper'` to `~/.dotfiles/Brewfile`
- Updated `Makefile` with `release`, `release-patch`, `release-minor`, `bump-formula` targets
- Updated `README.md` with Homebrew install, keys table, dev commands, release workflow

### What we decided
- Deterministic cell hash over random noise — prevents flickering on each redraw tick
- Scatter over bar chart — closer to the reference screenshot the user provided
- symphonia was already a transitive dep via rodio; adding it as explicit dep costs nothing
- `/dev/tty` reattachment is a defensive measure; the real fix is in `mzk` but belt-and-suspenders is fine here

### What to revisit
- Volume control (`+`/`-` keys → `sink.set_volume()`)
- Auto-normalize FFT scale based on rolling max amplitude per track
- RGB lerp gradient instead of discrete color stops

## 2026-04-06: Visualizer — animated twinkling, per-band AGC, smoother gradient

### What changed
- `frame_count: u64` added to `AppState`; incremented unconditionally each tick (including when paused)
- `cell_noise` now takes `t: usize` (= `frame_count / 4`); dot pattern shifts every ~120ms creating gentle shimmer on all bands, including sustained bass
- `band_peak: Vec<f32>` added to `AppState`; per-band rolling max with 0.998 decay (noise floor 0.02)
- FFT bin aggregation changed from mean → max; improves sensitivity for bass bands with 1-2 sparse bins
- Scale factor `* 8.0` removed; replaced by per-band peak normalization (`raw_mag / band_peak[i]`)
- Decay smoothing: `0.25/0.75` → `0.35/0.65` (snappier falloff)
- Tick rate: 50ms → 30ms (~33 Hz)
- `scatter_color` rewritten with RGB lerp through 5 stops (pink → amber → yellow → lime → cyan); no more hard zone boundaries

### What we decided
- Twinkling is the right solution for sustained signals — the FFT *correctly* shows constant energy for a sustained bass pad; animation adds life without lying about the signal
- Per-band AGC ensures the visualizer works well across all genres; a jazz bass guitar and an 808 kick both use the full visual range for their respective band
- `frame_count / 4` divisor at 30ms tick = 120ms shimmer rate; empirically feels organic vs. noisy

### What to revisit
- Volume control (`+`/`-` keys → `sink.set_volume()`)
- Amplitude-coupled twinkle speed (louder bands twinkle faster)
- Beat-flash: brief brightness boost on kick drum detection

## 2026-04-30: macOS media keys + system Now Playing widget

### What changed
- Added `souvlaki = "0.8"` (with `use_zbus`, no `libdbus-1-dev` needed on Linux); macOS-only deps `cocoa` + `objc` to drive `NSApplication.run()`
- New `src/media_controls.rs` cross-platform façade: `MediaSession::start() -> (MediaSession, Receiver<KeyCommand>)`, `MediaSessionHandle::{set_metadata, set_playback}` (cheap-cloneable `Arc<Mutex<MediaControls>>`)
- New `src/macos_runloop.rs`: spawns a `looper-tui` worker thread, runs `NSApp.run()` on the main thread (activation policy `Accessory`, no Dock icon). Worker calls `std::process::exit` on completion.
- Refactored `play_loop.rs` to thread a `PlaybackContext { cmd_rx: &Receiver<KeyCommand>, media: Option<MediaSessionHandle> }` through `play_file → play_file_session → play_tracks → loop_playlist/play_single_track → run_loop`
- Extracted dispatch logic from `run_loop` into a `dispatch_command` helper so keyboard events and external (media-key) events flow through one match
- Added `KeyCommand::{NextTrack, PreviousTrack}`, `LoopAction::PreviousTrack`, `AudioPlayer::skip()` (calls `Sink::stop()`)
- Playlist loop now uses `while idx < total_tracks` with `idx.saturating_sub(1)` for Previous (restarts track 0 if pressed there) instead of a `for` range
- Bound `n` (Next) and `b` (Previous) keyboard shortcuts in playback mode so the playlist control surface is testable without media keys
- Updated `--help` to document new keys + macOS media-key behavior
- Phase 2: `set_metadata(&track)` on each track start, `set_playback(paused, elapsed)` on TogglePause — populates Control Center / lock screen / AirPods Now Playing widget

### What we decided
- Use one crate (`souvlaki`) for all three OSes rather than per-platform glue. The dep is not `#[cfg]`-gated; only the *setup code* is.
- macOS thread-flip via `NSApp.run()` + worker `process::exit`. Considered `CFRunLoopStop`+`CFRunLoopWakeUp` and `[NSApp stop:]`+`postEvent` — both add boilerplate; `process::exit` after the worker has cleanly run terminal-restore is observably equivalent and far simpler.
- Skip a custom NSStatusItem (menu-bar text) — the souvlaki integration already populates the system Now Playing widget which is the iTunes-equivalent on modern macOS. Custom NSStatusItem would duplicate that surface.
- Defer Windows: would need a hidden message-only HWND + per-tick `pump_event_queue` (souvlaki ships an example). Additive change; ship later if anyone asks.
- `use_zbus` over default `use_dbus` so Linux builds don't pull in `libdbus-1-dev` system package — better for distro packaging.

### What to revisit
- Manual smoke test on real Mac hardware: F8 (Play/Pause), F7/F9 (Prev/Next), Control Center widget, AirPods double-tap, lock screen, terminal resize during playback, q + Ctrl-C clean exit.
- Souvlaki [issue #77](https://github.com/Sinono3/souvlaki/issues/77) (debug-build panic on macOS, open). Run release-build smoke if debug crashes.
- Track artwork in Now Playing — yt-dlp metadata has thumbnail URLs we could pass to `MediaMetadata.cover_url`.
- Live progress updates in the widget (currently set on track-change and pause/resume only). Could push `set_playback` once per second from the TUI tick.
- Graceful NSApp shutdown if we ever care about Drop-running for `MediaControls` (currently sidestepped via `process::exit`).

## 2026-07-05: In-TUI Spotify search (`/`) — searched, navigated, and looped from the terminal

### What changed
- `/` opens a Spotify catalog search overlay from the playback screen and the history browser (`src/spotify/search.rs`, overlay rendering in `src/tui.rs`, key routing in `src/play_loop.rs`).
- Submit-to-search model: type query, Enter runs one blocking Web API call (~300ms, "searching…" frame first); results grouped SONGS/ALBUMS/PLAYLISTS.
- Vim navigation: `j`/`k` (skips section headers), `gg`/`G`, `/` re-edits the query, Enter plays the selection, Esc closes. The overlay captures all keys while open (only Ctrl-C quits).
- Selection rides the existing replay rail (`LoopAction::ReplayTarget` / `play_file_session`), so resolve, track-vs-playlist looping, history recording, and album art needed zero new code.
- Search auth: user-supplied Spotify API app via `SPOTIFY_CLIENT_ID`/`SPOTIFY_CLIENT_SECRET` (client-credentials flow, token cached in-process ~1h). Missing vars → overlay shows setup steps. Docs in README + docs/spotify.md "Search (optional)".

### What we decided and why
- Spec'd a zero-setup path (mint Web API tokens from the librespot session) — it died in live testing: Mercury keymaster 403 (retired), login5 tokens get 429 on every api.spotify.com endpoint (with or without client-token attestation), Mercury searchview 404. Spotify has effectively blocked its public Web API for librespot's shared client id — same wall spotify-player hit. Amended the spec in place.
- Client-credentials over PKCE: no browser flow, no redirect-URI registration, search needs no user context. Search is now independent of the Premium login (playback still needs it).
- Chose submit-to-search over live search-as-you-type (worker thread + stale-result handling not worth it for v1) and sectioned list over tabs (tabs can layer on later).
- librespot 0.8 gotcha: `TokenProvider::get_token` takes a comma-separated `&str`, not a slice (docs.rs rendering misleads).

### What to revisit
- Live search-as-you-type and/or category tabs if the sectioned list feels cramped.
- Search-first launch mode (`looper search` or `/` from a bare `looper` before the history browser had anything to play).
- reqwest `429`/Retry-After handling in search (currently surfaces as an error in the overlay; fine for personal API apps with generous quotas).
- Machine note: this Mac had no Rust toolchain; installed rustup (stable 1.96.1). `cargo` lives in `~/.cargo/bin` — new shells should pick it up via the rustup env hooks.

## 2026-07-05: History panel default sort buried just-played tracks — switched to Last Played

### What changed
- `HistoryPanelState::fresh()` constructor (`src/tui.rs`) — fresh history panels now default to sorting by Last Played descending instead of Time Played descending. Both construction sites (`browse_history_session`, `toggle_history_panel` in `src/play_loop.rs`) use it.
- Regression test `fresh_panel_surfaces_just_played_track_first` (`src/tui.rs`) — records an old track with 70k accumulated seconds and a brand-new play, asserts the new play sorts first under the fresh-panel default. Mutation-verified (fails under the old TimePlayed default).

### What we decided and why
- Bug report was "Spotify search play not tracked in history" — it *was* tracked (verified in `looper.sqlite3`: record lands at playback start). The default Time Played sort buried it: `total_play_seconds` only accumulates when a track ends (`persist_played_time`), so a first-listen track sorts to the very bottom of a descending list and looks missing.
- Fixed the default sort rather than making play-seconds accumulate live: a "previously played" list should show recency first, and even live accumulation would rank a new track below multi-hour veterans. Sort remains cyclable with the existing keys.

### What to revisit
- Consider persisting `total_play_seconds` incrementally (e.g. every N seconds) so the Time Played sort is honest mid-session and a crash doesn't lose the session's playtime.
- Playlists/albums are recorded per-track only; the collection itself never appears in history. If "replay that whole playlist" from history matters, that needs a collection-level record.

## 2026-07-05: Collection history rows — playlists/albums are replayable from history

### What changed
- Migration `2026-07-05-000004_add_kind`: `played_tracks.kind TEXT NOT NULL DEFAULT 'track'` (`'track' | 'collection'`), surfaced as `RecordKind` through `TrackRecord`/`HistoryRow`.
- A playlist/album launch records a collection row (`collection_record` in `storage.rs`, called from `play_tracks`): keyed by the requested URL so `enter` in the history browser re-resolves and replays the whole thing. `play_count` = launches, not loop passes.
- Played seconds accrue to both the track row and its collection row (`collection_key` threaded through `play_single_track`), so the Time Played sort ranks collections honestly.
- yt-dlp entries now parse `playlist_title`/`playlist` into `MetadataEntry.collection` and stamp it on `TrackInfo` — YouTube/SoundCloud playlists get real collection names in history, the playback header, and Now Playing. Single-JSON fallback stamps the top-level playlist title.
- Collection rows render with a `≡ ` prefix and a warm tint in the history table.
- Tests: kind round-trip, `collection_record` title/URL-fallback, `parse_entry` playlist-title parsing, glyph render test. Migration verified against a copy of the real 19-row DB (all rows backfill as `track`).

### What we decided and why (grill session)
- Record collection + per-track rows (not collection-only): keeps favorites/replay on individual tracks, no regression.
- Same table + `kind` column over a separate `played_collections` table: shared favorite/delete/sort/replica code, one small migration.
- Record at launch, consistent with per-track behavior — the "record at end" variant was rejected as the same class of bug as the sort issue fixed earlier today.
- Delete on a collection row prunes only that row (no membership stored, no cascade).

### What to revisit
- Manual smoke test pending: play a Spotify album and a YouTube playlist, check the ≡ rows appear and replay.
- 1-track playlists take the single-track path and record no collection row.
- Old-version binaries opening a migrated DB are fine (diesel selects by name, inserts get the SQL default); replica last-write-wins across versions unchanged.

## 2026-07-05: Search missed most of an artist's albums — added ARTISTS section + full-discography browse
- Investigated "The Toxic Avenger" showing 3 of 14 albums: `/v1/search` is relevance-ranked
  text search (681 album matches for that query), the request asked for 8, and the overlay
  displayed only 5 (`ALBUM_LIMIT`). Two fetched albums were silently dropped by the display cap.
- Live-probed the Web API: dev-mode apps now reject `limit` > 10 (400 "Invalid limit",
  2025 restriction) — documented in CLAUDE.md; search + discography paging pinned to 10.
- Changes: `ALBUM_LIMIT` 5→8; request `limit` 8→10; `type=artist` added to search; new
  ARTISTS section (3 max) between SONGS and ALBUMS. Enter on an artist row fetches
  `/v1/artists/{id}/albums` (paged by 10, capped at 50) and swaps the overlay to a grouped
  discography (ALBUMS / SINGLES & EPS / COMPILATIONS) via `panel.pending_artist` and the
  existing "searching…" deferred-execute rail. `/` + Enter re-runs the search to go back.
- Decided: text search can never guarantee an artist's complete catalog — the artist-albums
  endpoint is the only authoritative source, so browse-by-artist is a distinct flow, not a
  bigger search limit. Discography cap bounds TUI-thread blocking (~5 sequential calls max).
- Verified: TDD (parser/flatten tests RED→GREEN), plus live smoke tests
  (`search_smoke`, `discography_smoke` — 14 albums returned for the artist).
- Revisit: mid-list "searching…" hint says the same thing for search and discography;
  singles tail truncates silently past 50 entries; artist rows have no byline/detail
  (dev-mode search omits follower counts).

## 2026-07-07: Favorites sort mode in the history browser h/l cycle
- Added `HistorySortField::Favorites` (label "Favorites") between Last Played and
  Platform in the h/l cycle, with comparator `is_favorite` → `last_played_at` → `title`.
- Decided: a plain sort mode, not a pin-favorites overlay — one axis of state, and
  `r` reverse stays consistent across all modes. Within the starred group, most
  recently played sorts first (user's pick).
- Note: `descending` is a whole-list reverse after an ascending sort, so the
  comparator treats favorite as *greater*; the default descending panel is what
  floats stars to the top.
- Verified: two new storage tests (starred-above-unstarred via `list_history`,
  in-group recency via `compare_history_rows`); full `cargo test` green.

## 2026-07-08: Collection-only playlist history, l-to-loop-this-song, loop-scope metadata, vortex
- Playlist listening no longer writes per-track history rows — only the collection
  row (recorded at launch) accumulates plays/seconds. Deliberate acts re-materialize
  a track row: `s` star (`Storage::ensure_track_row`, play_count 0) or `l`-loop
  (normal `record_play`, seconds to the track, not the collection).
- New `l` key on playlist tracks: arms "loop this song" — song finishes, then
  re-plays solo with `loop_forever` on (`LoopAction::LoopCurrentTrack`, `solo_loop`
  flag threaded through `play_single_track`). `n`/`b` resume the playlist; second
  `l` disarms before the song ends; `l` inert while engaged (repeat_infinite can't
  be un-repeated mid-stream).
- Header metadata line now always names the loop scope (playlist / will-loop-armed
  in amber / looping-track-with-resume-hint / plain looping track); fullscreen
  footer got compact variants.
- ~1.2s vortex animation on arming: scatter field damps while a spinning ring of
  the visualizer palette + center ∞ eases in/out (`vortex_cell`, field-warp — the
  scatter is density-based, there are no particles to pull).
- Decided: solo loop is a detour, not a conversion — playlist position is kept.
  `played_seconds` had to learn `solo_loop` or engaged loops would undercount.
- Verified: cargo test green (81 tests, 5 new: ensure_track_row x2, l keymap x2,
  header scope strings). Manual smoke still owed on a real Spotify playlist.

## 2026-07-08: Released v0.13.0 + v0.13.1
- v0.13.0: Favorites sort, collection-only playlist history, l-to-loop, loop-scope
  metadata, vortex animation. v0.13.1: [l] Loop added to the footer menu, shown
  only where the key is live (playlist track, not solo-looping).
- Both releases: tag → CI arm64 binary → tap formula updated automatically.

## 2026-07-09: Fixed the quit-freeze on stalled live streams (the "deleted the playing row" force-quit)
- Diagnosed the reported freeze: deleting the currently-playing history row was
  incidental. Root cause: rodio decodes inside the CoreAudio render callback, and
  `StreamDownload::read` blocks on a Condvar that only writer progress or
  "stream done" wakes. When a live stream goes quiet (e.g. the daily Claude FM
  broadcast ending), stream-download's reconnect loop retries forever without
  signalling, the callback wedges in `read`, and `AudioPlayer` teardown then
  hangs in `_device` drop (AudioOutputUnitStop waits on the callback) — right
  between the two quit warnings, matching the frozen screenshot. Force quit then
  orphaned yt-dlp/ffmpeg (found still alive, PPID 1).
- Fix: `AudioPlayer` now keeps the download's `CancellationToken` (HTTP and
  process inputs) and cancels it in a custom `Drop` before fields drop.
  stream-download's cancelled path kills the child pipeline and signals stream
  done, waking any wedged reader. Also fixes child-process cleanup on every
  teardown. New ignored test `drop_does_not_hang_on_stalled_process_stream`
  (ffmpeg emits 6s of sine then stalls without EOF) reproduced the hang, passes
  with the fix.
- Companion fixes for the delete-current-row scenario: `record_playback_time`
  treats a missing row as a no-op (respect the delete; kills the "Record not
  found" warning smeared over the TUI), and `s`/star always `ensure_track_row`
  first so starring after a mid-play delete materializes instead of crashing.
- Verified: cargo test green (80 + 2), stalled-stream test passes in ~9s,
  real-world e2e (live lofi stream, quit during playback) exits in ~2s with zero
  leftover yt-dlp/ffmpeg. Note: fix is unreleased — needs `make release-patch`
  to reach the Homebrew-installed binary Kevin actually runs.
- TUI e2e gotcha for next time: grep the pty log for UI strings fails — ratatui
  writes cells with escape codes between characters; use the terminal title
  (emitted as one OSC string) as the playback-state signal instead.

## 2026-07-14: Artist · album byline in the playback header
- Added a third header line under the title showing artist and the track's own
  album. New `album: Option<String>` on `TrackInfo` (distinct from
  `collection`, the playlist name): Spotify stamps `track.album.name`, yt-dlp
  parses an `album` key when present, local files stay None.
- `AppState` gained `artist`/`album`; `header_lines` emits the byline only when
  one exists, so local files keep the compact 2-line header. The art-anchored
  header had spare rows (HEADER_ART_ROWS=6); only the art-less box grows,
  its height now derived from the line count instead of a hardcoded 4.
- Byline suppresses the album when it equals `collection` (direct album play)
  to avoid printing the same name on two adjacent lines.
- Verified: cargo test green (81 + 2). Unreleased — needs `make release-patch`
  to reach the Homebrew binary.

## 2026-07-28: Friendly disk-full error message; released v0.13.4
- A full disk crashed looper with a color-eyre backtrace (`SQLITE_IOERR` from
  the history DB surfacing at `storage.rs`, propagated fatal via `?`).
  Considered four options (friendly fatal message / degrade history to no-op
  with a banner / preflight free-space check / cache eviction); chose the
  smallest: intercept at the fatal boundary.
- `is_disk_full_error` in `main.rs` walks the eyre chain: downcasts
  `io::Error` to check errno `ENOSPC`, and string-matches "disk I/O error"
  (SQLite gives diesel no structured code — `DatabaseErrorKind::Unknown`) and
  "No space left on device" for eyre!-flattened errors. `print_fatal` prints a
  two-line hint for those, the normal color-eyre report otherwise; wired into
  both exit paths (macOS worker closure and main's Result).
- TDD: 3 new tests in `main.rs` (diesel DatabaseError chain, ENOSPC io chain,
  negative case); suite green (84 + 2).
- Deleted stale `.idea/` (JetBrains config from March 2022, untracked).
- Released v0.13.4 via `make release-patch`: tag pushed, CI arm64 asset
  attached, tap formula updated (homebrew-tap 8c9075e).
- Revisit next time: option 2 (degrade history writes to best-effort with a
  persistent banner, like `SyncWarning`) if disk-full exits get annoying —
  playback doesn't need the DB.

## 2026-07-29: Software volume control (`-`/`+`) with per-machine persistence
- Motivation: Kevin's HyperX QuadCast S headphone amp is hot — even OS volume
  6/100 is loud, and USB hardware volume steps are too coarse. Software gain
  on the rodio sink trims below what the OS slider can reach.
- Added `KeyCommand::VolumeUp/VolumeDown` (`-` and `=`/`+` in playback mode),
  ~2 dB multiplicative steps (`VOLUME_STEP = 10^(2/20)`), clamped 0.01–1.0.
  Footer shows `[-/+] Vol n%`.
- Persisted in `~/.config/looper/volume` (mirrors the `sync_folder` config-file
  pattern) — deliberately per-machine, not in the synced DB. Read and applied
  after each `AudioPlayer::new` in `play_single_track`, so playlists/solo-loop
  track changes keep the level.
- Works for Spotify too: librespot PCM feeds the same rodio `Player`.
- Tests: key-mapping + step-curve unit tests (88 green). E2E via pty
  (`script` + fifo, per memory recipe): seeded 0.05, presses moved the config
  file 0.05 → 0.0397 → 0.0315 → 0.0397, clean quit. Left the file at 0.5.
- Released v0.14.0 (minor — new user-facing feature) via `make release-minor`:
  tag pushed, CI arm64 asset attached, tap formula updated (homebrew-tap
  c978cef).
- Revisit next time: mouse scroll-wheel volume; showing volume in the
  fullscreen micro-status; possible mute toggle.

## 2026-07-29: Refreshed README screenshots and closed keyboard-doc drift

- Replaced `screenshots/looper.png` with a v0.14.0 playback shot (footer now
  shows `[-/+] Vol`); added `screenshots/history.png` and
  `screenshots/loading.png` to the README with captions.
- Local checkout was still at v0.13.4 — the volume feature only existed on
  `origin/main`. Pulled first, then documented against the real code.
- Docs catch-up in `docs/usage.md`: `-`/`+` volume (with persistence notes),
  `l` loop-this-track, `d` delete in the history panel, Favorites sort field.
  README highlights and quick-start now mention volume.
- Revisit next time: nothing pending from this session.

## 2026-08-04: Startup screen cleanup — one random quip, honest statuses

- The boot screen's 4-line joke box was static (all four lines every launch);
  replaced with a single random quip per launch. Pool of 14 sayings (original
  4 + 10 new, curated one-by-one) lives in new `src/quips.rs` as a const
  slice; `startup_quip()` uses `OnceLock` so per-frame redraws don't strobe
  new jokes.
- Statuses now say what's happening: "opening your history..." (was
  "db migrations... teaching SQLite to keep a beat" — real work, wrong label:
  it's the replica pull + DB open; migrations no-op after first run) and
  "looking up `url`..." (was "bribing the aux cord"). Dropped the `note`
  filler-line plumbing through `render_track_startup`.
- Startup panel shrunk 22 → 18 rows; quip renders as one dim line under the
  status box. Decided via an artifact options page (chose option B over
  minimal / real-boot-checklist).
- Revisit next time: option C's idea — move `open_and_migrate()` off the
  render thread so the spinner animates during the boot wait; per-source
  quips could key off the service.

## 2026-08-04: Removed the legacy iCloud pull that could hang boot forever

- `cargo run` froze at "opening your history...": the v0.5.4-era "one-time"
  iCloud migration in `open_and_migrate()` ran every boot, and the disk-full
  cleanup earlier today left the old iCloud DB dataless (evicted). SQLite's
  `pread` blocked in-kernel waiting on a wedged iCloud download, on the main
  thread, before input handling started (Ctrl-C dead under raw mode).
- Diagnosed with `sample` (all frames in `pread` under
  `try_pull_from_replica` → `establish_connection`), unstuck the machine by
  restarting `bird` and `brctl download`-ing the three DB files.
- Fix: deleted the legacy path entirely — local DB long supersedes it;
  replica pull now happens only with an explicit `sync_folder` config.
- Revisit next time: startup still does blocking I/O on the render thread;
  moving `open_and_migrate()` to a worker (option C's idea) would keep the
  UI responsive under any future storage stall.

## 2026-08-11: In-TUI Spotify re-login recovery flow
- A dead Spotify login (expired/revoked cached credentials) used to show
  the generic "track may be private, removed, or region-locked" modal —
  the resolver's real error was discarded (`Failed(_message)`), a dead
  end requiring a manual `looper spotify login`.
- Now: `connect_session` classifies librespot connect errors (kind
  `PermissionDenied`/`Unauthenticated`, or missing credentials) into a
  typed `SpotifyAuthError`; the resolver thread carries the distinction
  (`ResolveFailure`) instead of flattening to String; the TUI shows a
  "Spotify login needed" modal — enter runs the OAuth browser flow on a
  background thread (spinner + fallback auth URL, esc cancels), then
  re-resolves and plays the originally requested URL.
- New `src/spotify/login.rs` drives the PKCE flow directly with `oauth2`
  (librespot-oauth dropped as a direct dep): auth URL displayable, no
  stdout writes under the TUI, cancellable non-blocking listener on 8898,
  OAuth `state` verified (security review catch). oauth2 needs
  `default-features = false` or it drags in a second TLS stack (rustls/
  ring/quinn) — librespot-oauth does the same. Generic resolve failures
  now show the real error message in the modal too.
- Revisit next time: mid-playlist auth death still only fails with a
  clear message (no modal — it's at the track boundary, out of the
  resolve rail); manual smoke test of the full browser flow still to be
  done by Kevin (creds file aside → modal → enter → browser → resume).
- Released as v0.14.3: tag + arm64 CI binary + Homebrew tap formula updated.

## 2026-09-04: Non-fatal download failures + a visible, manageable audio cache
- A yt-dlp 403 mid-download crashed the whole app: `prepare_track_for_playback`
  returned `Err`, which `?`-propagated to `main` and color-eyre printed a
  report over the torn-down TUI. Resolve-time failures were already recoverable
  (`ResolveStartupOutcome::Failed` → modal); download-time failures were not.
  The signatures made it inevitable — `Result<bool>` where the bool only meant
  "user quit" left no way to say "this track failed, keep going".
- Fix: `TrackPrep::{Ready,Quit,Failed}` + a "download failed" modal offering
  retry / skip / back / delete row / quit. Retry earns its place: the 403 that
  prompted this was transient and the same URL succeeded on a re-run minutes
  later. `LoopAction::BackToHistory` and `TracksOutcome` replace the
  `Option<String>` that conflated "quit" with "done".
- New `src/cache.rs`. The hard part was identity: cache files are `<id>.<ext>`
  but history rows only store a URL, and SoundCloud ids never appear in one.
  Solved with a sidecar `index.json` in the cache dir written at every
  successful download, plus URL-derived YouTube ids so existing history got
  glyphs immediately rather than only after a re-download.
- History browser now shows `●` cached / `○` not / blank for sources that never
  cache, and `c` filters to cached rows. `NotApplicable` as a distinct state
  was the call worth making — `○` on a Spotify row would be a lie.
- `looper cache list` / `delete <id|url|all>` (`--yes` skips confirmation).
  Directory scan is the source of truth; the index only adds names, so orphan
  files still list and delete.
- Verified against the real app, not just tests: drove the TUI through a pty to
  confirm the glyph column and the live `c` filter, and round-tripped a real
  yt-dlp download through `cache list` → `delete <url>` → `delete all --yes`.
- Follow-up: `looper play --url X` hitting a dead end used to exit to the shell
  while the modal said "[esc] history" — `play_file` discarded the
  `SessionOutcome`. It now falls through to `browse_history_session`, so a
  failed URL lands you in your library instead of the prompt. `q` still exits.
  (Pre-existing for the older "track unavailable" modal too; both are fixed.)
- Repro recipe for the modal (metadata must succeed while the download fails):
  a stub `yt-dlp` earlier on `PATH` that exits 1 when it sees `-x` and otherwise
  `exec`s the real one, driven under tmux with `send-keys`/`capture-pane`.
  Worth turning into a project run-skill if we touch this rail again.
- Revisit next time: the history controls line now truncates on narrow
  terminals (pre-existing, nudged worse by `c cached`) — worth a compact
  variant. Also: looper still never prunes its own cache, so a long-lived
  install grows without bound; `cache list` at least makes that visible now.
  Merged to main as three commits; no release cut yet.
- Released as v0.15.0 (minor, not patch — `looper cache` is a new CLI surface):
  tag + arm64 CI binary + Homebrew tap formula updated
  (sha256 27aed91f…03c0). `brew upgrade looper` gets it prebuilt.
- Fixed the truncating controls line (the revisit item above): title and key
  hints now get separate lines in both the browser header and the history
  table, with `Wrap` for very narrow terminals. Neither block needed a layout
  change — both already reserved rows they weren't using. Verified in tmux at
  130 / 90 / 70 columns. Only cache pruning is still outstanding.

## 2026-12-10: Show looper in Raycast's Now Playing widget (Looper.app + icon)
- Root cause, found by reading Raycast's bundled backend and native strings:
  Raycast's built-in Now Playing card uses its bundled MediaRemoteAdapter (perl
  + DynaLoader workaround for the macOS 15.4 MediaRemote lockdown). The adapter
  *did* list looper (`raycast_media_remote_players`), but Raycast's native layer
  drops clients not running from inside an app bundle. Tested matrix:
  bare binary ✗, re-signed bare binary with a real id ✗, + LaunchServices
  registration ✗, symlink into the bundle ✗, exec from inside Looper.app ✓
  (registration not needed). The empty card's play/pause still toggled looper
  only because it sends a generic system play/pause.
- Change: macOS now ships as `Looper.app` (`scripts/bundle-app.sh`, used by
  `make bundle`/`make install`, CI and the formula's HEAD build). PATH entry is
  an `exec` wrapper (`write_exec_script` in the formula), never a symlink.
  Tarball adds LICENSE beside Looper.app so Homebrew doesn't cd into the lone
  dir. `make install` drops the old dylib-relink loop (binary only links system
  libs; editing a signed bundle's binary would break its signature).
- Icon: Kevin picked the "scatter ∞" direction (visualizer dots laid along an
  infinity curve) after two rounds of options. 16/32px slots use a simplified
  single-stroke variant, verified in Raycast's corner badge. Sources:
  `assets/macos/looper-icon{,-small}.svg`, compiled by `make icns`.
- Verified end-to-end: CI packaging steps → fake Homebrew prefix → wrapper →
  card shows "Looper / sound.mp3" with the new icon badge.

## 2026-12-10: Fallback cover now uses the looper mark; tests green
- Raycast's card: large tile = the Now Playing artwork we send; corner badge =
  Looper.app's icon (Raycast picks its size). So the "big icon" lever is the
  fallback cover: `assets/local-cover.{svg,png}` is now the scatter-∞ mark,
  full-bleed. `fallback_cover()` rewrites the cached copy when its bytes differ,
  so installs that cached the old cover pick up the new one.
- Freed disk (approved): cargo clean in looper/agentd/kdash/bh, brew cleanup,
  cargo registry caches. `cargo test`: 112 passed. Verified on the card.

## 2026-12-10: Released v0.16.1 (Looper.app, icon, Raycast Now Playing)
- Merged raycast-now-playing to main (fast-forward), README now leads with the icon.
- v0.16.0 never built: `macos-14` runners are retired ("configuration not
  supported"). Switched release CI to `macos-15`, shipped as v0.16.1, then
  deleted the empty v0.16.0 release and its tag.
- cargo-edit isn't installed and the disk is nearly full, so the version bump
  was done by hand (Cargo.toml + looper's own Cargo.lock line). Don't run
  `cargo metadata` without --no-deps when the registry cache is empty: it
  re-downloads every crate source and filled the disk.
- `make smoke-test` passed; brew's bin/looper is the exec wrapper into
  Cellar/looper/0.16.1/Looper.app, and the Homebrew-installed build shows on
  Raycast's card with the icon badge.

## 2026-12-10: Startup splash now draws the scatter-∞ icon mark
- `src/startup_logo.rs` replaced the 5-row block "LOOPER" dither wordmark with
  the icon's lemniscate as a 41×7 dot bitmap (`●` lit / `•` unlit) plus a
  small "l o o p e r" wordmark. Colors are the icon's gradient stops, mapped
  around the curve in the same order as the SVG.
- Animation stays a pure fn of (frame, fraction): determinate progress fills
  the loop dot by dot from the center crossing (just-lit dots flash white);
  unknown progress runs a comet around the loop (~2.5s/lap).
- Bitmap is hand-fixed (from a mirrored arc-length sampling) rather than
  computed per frame — cell quantization made computed layouts jaggy, braille
  looked fragmented. Each dot's position along the curve is derived once
  (OnceLock) by nearest-point match; the center dot is pinned to fill start.
- Splash panel grew 18 → 20 rows (logo chunk 7 → 9).
- Revisit: not yet eyeballed in a live terminal for color/contrast.

## 2026-12-10: eyre 0.6.8 -> 0.6.14 (future-incompat bail! warning)
- `bail!` in eyre 0.6.8 expands with a trailing `;`, which rustc flags when
  used as an expression (match arm in `src/plugin/youtube.rs`; rust#79813,
  will become a hard error). `cargo update -p eyre` -> 0.6.14 fixes it at the
  source; lockfile-only, vergen pin untouched. Warning gone, 114 tests pass.

## 2026-12-10: Released v0.17.0 (icon-mark splash, eyre bump)
- Version bumped by hand again (no cargo-edit, disk ~97% full).
- `make release` timed out in `wait-for-release-assets`: the macOS runner sat
  queued ~10 min, and the 90×10s wait (~15 min) can't cover queue + ~6 min
  build. Tag/push were fine; ran `make bump-formula` after CI finished.
  Revisit: lengthen that wait, or have it wait on `gh run watch` instead.
- `make smoke-test` passed: Homebrew installs v0.17.0 Looper.app, --help OK.

## 2026-12-10: Release wait now follows the CI run (gh run watch)
- `wait-for-release-assets` finds the tag's Release run (polls up to 2 min for
  it to appear), then `gh run watch --exit-status` with no timeout, so runner
  queue time can no longer make `make release` give up. A failed run exits
  with the `--log-failed` command to inspect; success still verifies the arm64
  tarball is attached before `bump-formula` hashes it.
- Tested: completed v0.17.0 run passes in ~2s; a nonexistent tag fails after 2 min.
- Not yet exercised on a live (queued/in-progress) run — next release will.

## 2026-12-11: Visualizer colors sampled from album art, with crossfade
- New `src/palette.rs`: CarPlay-style palette from the cover (hue bins,
  chroma² weighting, ≥40° hue spacing, HSL-blended stops, lightness lifted for
  a dark terminal). Replaces the fixed pink→cyan stops in `scatter_color` and
  the vortex ring; grayscale covers keep the default.
- Crossfade: `AppState.palette_from/to/fade_start`, 1.2s smoothstep; the last
  shown palette carries across tracks via a `SHOWN_PALETTE` static (avoided
  threading a new param through every play_* signature).
- Tuned against 8 real cached covers (preview sheet of cover vs gradient):
  HSL-saturation weighting let dark navy backgrounds win and RGB blending went
  muddy — chroma weighting and HSL blending fixed both.
- Revisit: not yet eyeballed live in a terminal; header/progress-bar accent
  tinting deliberately left out for now.

## 2026-12-11: Released v0.18.0 (album-art visualizer palette)
- Version bumped by hand (cargo-edit still not installed, so `release-minor`
  can't run). `make release` ran clean end to end: the `gh run watch` wait
  covered the CI queue this time, which answers the open question from the
  last entry. The tap formula was updated and `brew upgrade looper` installed 0.18.0.

## 2026-12-16: Spotify album and radio keys (`a` / `r`)
- Footer shows `[a] Album   [r] Radio` for Spotify tracks; each plays right away
  and replaces the current playlist. Radio is a `spotify:radio:<track id>`
  target resolved through librespot's `get_radio_for_track`.
- Footer wraps to two rows when one doesn't fit, so `Vol n%` is never pushed off
  at 80+ columns. Fullscreen status line now shows `Vol n%` too.
- Verified live: ignored test `live_radio_and_album_resolve`, plus `r` then `a`
  in the real TUI.
- Built, then dropped, `ss` = like on Spotify: it needed an internal Spotify
  write endpoint. Favorites stay local to looper.
- Decided: no "back" to the interrupted playlist. Revisit if losing the place
  in a long mix gets annoying.
- `cargo fmt` reformats unrelated files in this repo; don't run it wholesale.

## 2026-12-16: `ss` likes the song on Spotify (reinstated after v0.19.0)
- Dropped before v0.19.0 for using an internal endpoint, then kept on purpose:
  it works, and the code comment says where it came from and that it could break.
- Verified against the real account: liked a song that wasn't in the library,
  saw it appear, removed it again (item count back to the original).
- Add-only; no unlike, and the footer doesn't know about pre-existing likes.
- Revisit: if likes start failing, check `/collection/v2/write` first.

## 2026-12-16: Spotify streams at 320 kbps instead of 160
- We'd always used librespot's default (160 kbps). Now `Bitrate320`, Premium's
  lossy maximum. Measured on one track's cached files: 163 -> 344 kbps.
- Lossless isn't available through librespot (DRM; librespot#1583), so this is
  the ceiling. The 1 GiB audio cache now holds about half as many songs.

## 2026-12-16: Released v0.19.0 and v0.20.0
- v0.19.0: album/radio keys, two-row footer. v0.20.0: `ss` like, 320 kbps.
  Installed 0.20.0 through brew.
- v0.19.0's first CI run failed without building: GitHub had no macOS arm64
  runner for 15 min ("not acquired by Runner"). `gh run rerun <id> --failed`
  then `make bump-formula` recovered it; the tag didn't need to move.
- Revisit: `make release` could do that rerun itself if this keeps happening.

## 2026-12-17: Editor's Picks, a curated list that ships with looper
- Bare `looper` now opens on a Picks tab (`assets/picks.toml`, 20 entries,
  embedded in the binary); `tab` switches to History. `looper play --url` dead
  ends still land on History.
- Chose a separate tab over seeding history or pinning picks above it: seeding
  invents play dates, pinning needs special cases for sort/filter/star/delete.
- A pick that works without Spotify Premium stays first, so a fresh install can
  play something straight away.
- Failure modals only offer "remove from history" when there is a row to remove.
- Revisit: replaying a history row for a local file that no longer exists exits
  looper with an error instead of showing the "track unavailable" modal.
- Revisit: Spotify links keep `?si=` in the history key, so the same playlist
  opened from two share links gets two rows.

## 2026-12-27: README screenshots refreshed for v0.21.0
- Replaced all three screenshots (they dated from v0.14.0) and added
  `screenshots/picks.png` for the Editor's Picks tab, with updated captions.
- Captured by running the installed binary in xterm.js in headless Chrome with
  a throwaway `HOME`. That keeps capture runs out of the real history, volume
  setting and sync replica, and app chrome out of the images.
- History shot uses a filtered DB copy: only rows already in the July
  screenshot or on the Picks list.
- Revisit (bug): the loading screen never shows download progress.
  `download_track_with_progress` passes `--print`, which implies `--quiet`, so
  yt-dlp emits no progress lines (checked with yt-dlp 2026.12.12). Adding
  `--progress` brings them back, but on stdout, and looper parses stderr.
  The README loading caption no longer promises progress until that's fixed.

## 2026-12-27: Download progress shows on the loading screen again
- `download_track_with_progress` now passes `--progress` (since `--print`
  implies `--quiet`) and reads progress from yt-dlp's stdout, where `--print`
  sends it. Stderr is only collected for error messages.
- The "finalizing cache" phase now keys off yt-dlp's `finished` status. It used
  to match log lines that `--quiet` hides, so it never fired from a download.
- The ignored test `live_download_reports_progress` guards the flags; run it
  after yt-dlp updates.
- Retook `screenshots/loading.png` mid-download and updated its caption.
- Not released yet: v0.21.0 still has the bug.

## 2026-12-27: Released v0.21.1 (download progress on the loading screen)
- Ships the yt-dlp progress fix from the entry above. Patch release: a bug fix
  plus README screenshots, no new features.
- Version bumped by hand again (still no cargo-edit). `make release` ran clean
  end to end; tap formula updated (homebrew-tap b618eff).
- `make smoke-test` passed: Homebrew installs v0.21.1, --help OK. It also
  upgraded looper's outdated Homebrew dependencies on this Mac.

## 2026-12-27: `make release` runs the tests first
- `release` now depends on `test`, so a failing test stops it before the
  commit, tag or push. Neither `make release` nor release CI ran tests before.
- cargo-edit is installed on this Mac, so `make release-patch` / `release-minor`
  can bump the version themselves. Bump tested in a throwaway clone: only the
  two version lines change and the vergen pin stays at 9.0.6.
- If tests fail during `release-patch`, the bump is already in the working tree:
  fix, then run `make release`. Running `release-patch` again bumps twice.

## 2026-12-27: `release-patch` / `release-minor` test before bumping
- Both now depend on `test`, so a failing test leaves the version alone and the
  same command can simply be run again. Replaces the "bumps twice" caveat in the
  entry above.
- Tests run again inside `make release`, on the bumped tree that gets tagged.
  Kept on purpose: it costs about 8s and avoids a separate no-test target. Only
  a failure in that second run leaves the bump behind; then use `make release`.

## 2026-12-31: `looper play --url r/listentothis`
- Plays the subreddit through a third-party YouTube playlist of its weekly top
  posts. Reddit's anonymous JSON and RSS are gone and it takes no new API apps
  (per press reports; reddit.com wasn't reachable from the dev environment).
- Of the mirrors found on YouTube this was the freshest that tracks the
  subreddit: 48 tracks, last updated 2026-09-01. It may never update again.
- The ignored test `live_mirror_resolves_to_a_playlist` checks it still resolves.
