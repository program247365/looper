# CLAUDE.md

This file provides guidance to Claude Code when working with code in this repository.

## What This Is

`looper` is a Rust CLI audio looper with a `ratatui` TUI.

The main user command is still:

```bash
looper play --url <path-or-url>
```

But `--url` now accepts:

- local audio file paths
- YouTube tracks and playlists
- SoundCloud tracks and playlists
- HypeM URLs
- `r/listentothis` (or its Reddit URL), via a YouTube mirror playlist
- Spotify tracks, playlists, and albums (`https://open.spotify.com/...` or
  `spotify:...`), via librespot — **Spotify Premium required**

Behavior:

- local files: play directly
- single tracks: loop forever
- playlists: play each track once, then loop the whole playlist

Spotify needs a one-time `looper spotify login` (OAuth browser flow, credentials
cached). See "Spotify playback model" below.

## Commands

```bash
make build          # debug build
make build-release  # optimized release binary
make build-macos    # x86_64 macOS release binary
make run            # play tests/fixtures/sound.mp3 on loop
make test           # non-interactive tests
make test-all       # all tests including audio-output tests
make install        # install release binary to /usr/local/bin

# Homebrew release workflow
make release        # tag current version, push, create GH release, update tap formula
make release-patch  # bump patch, then release
make release-minor  # bump minor, then release
make bump-formula   # update tap formula SHA256/version only

# Direct cargo commands
cargo build
cargo build --release
cargo test
```

## External Runtime Dependencies

YouTube / SoundCloud / HypeM playback requires:

- `yt-dlp`
- `ffmpeg`

If YouTube playback fails with `403`, updating `yt-dlp` is the first thing to try.

Spotify requires **neither** `yt-dlp` nor `ffmpeg` (librespot decodes in-process)
— only a Spotify Premium account and a one-time `looper spotify login`.

## Install via Homebrew

```bash
brew tap program247365/tap
brew install looper
```

Tap repo: https://github.com/program247365/homebrew-tap

## Key Dependencies

- `rodio` — audio playback and sink control
- `symphonia` — duration probing, especially for VBR MP3s
- `spectrum-analyzer` — FFT and log-spaced band analysis
- `ratatui` + `crossterm` — terminal UI and input handling
- `directories` — cache directory lookup
- `serde_json` — parsing `yt-dlp` metadata output
- `stream-download` — HTTP/process-backed stream readers
- `tokio` — runtime used by streamed/process-backed audio inputs
- `structopt` — CLI parsing
- `librespot-core` / `-playback` / `-metadata` / `-oauth` — Spotify session,
  in-process decode, metadata, and OAuth login. `librespot-playback` is built
  with `default-features = false` so its bundled (older) rodio backend stays out
  of the tree — looper feeds a custom `Sink` instead. **`vergen` is pinned to
  9.0.6 in `Cargo.lock`**; a `cargo update` that pulls vergen 9.1.0 breaks
  librespot-core's build script (vergen-lib trait mismatch) — re-pin with
  `cargo update -p vergen --precise 9.0.6` (also noted in `Cargo.toml`/`Makefile`).

## Architecture

### Main modules

- `src/main.rs` — CLI entry point, installs `color-eyre`, builds `MediaSession` + `PlaybackContext`, routes `play` to `play_loop::play_file`. On macOS, hands the main thread to `macos_runloop::run_with_tui_thread` so AppKit can dispatch media-key callbacks.
- `src/play_loop.rs` — high-level orchestration for local files, remote resolution, loading UI handoff, playlists, prefetching, and the main input/render loop. Owns the `KeyCommand` enum and the `PlaybackContext { cmd_rx, media }` struct shared with `main.rs`.
- `src/audio.rs` — `AudioPlayer`, rodio sink/output setup, decoder selection, file/HTTP/process-backed input opening, shared sample tap buffer
- `src/media_controls.rs` — cross-platform façade over `souvlaki::MediaControls`. `MediaSession::start()` returns a `(MediaSession, Receiver<KeyCommand>)`; the souvlaki callback translates `MediaControlEvent` into `KeyCommand` and forwards via the channel. `MediaSessionHandle` (cheap-cloneable, `Arc<Mutex<MediaControls>>`) exposes `set_metadata` and `set_playback` for the TUI thread to update Now Playing.
- `src/macos_runloop.rs` — macOS-only. Spawns the TUI body on a `looper-tui` worker thread and runs `NSApp.run()` on the main thread. The worker calls `std::process::exit` on completion to terminate the run loop. Activation policy is `Accessory` so looper does not appear in the Dock.
- `src/tui.rs` — playback TUI and loading TUI rendering
- `src/picks.rs` — Editor's Picks, the curated list bare `looper` opens on.
  Embedded from `assets/picks.toml`; see "TUI states" below.
- `src/palette.rs` — visualizer color schemes sampled from album art (see
  "Album-art palette" below)
- `src/download.rs` — loading/progress state models and helpers for formatting bytes/speed/ETA
- `src/cache.rs` — the downloaded-audio cache: a directory scan for what is on
  disk, a sidecar `index.json` (`source_url → {id, title, service}`) written
  after every successful download, and the `CacheState` classification the
  history browser and `looper cache` both use. See "Cache model" below.
- `src/plugin/` — remote service resolution and `yt-dlp` integration
- `src/spotify/` — Spotify via librespot: shared session, OAuth login, metadata
  resolution, the librespot-`Sink`→rodio-`Source` bridge. `main.rs` routes the
  `spotify login` subcommand here. See "Spotify playback model" below.
- `src/playback_input.rs` — playback input abstraction (`File`, `HttpStream`, `ProcessStdout`, `Spotify`) plus pending-download metadata

### Remote playback model

The project now uses a hybrid remote architecture.

- `src/plugin/mod.rs`
  - plugin registry
  - cache directory lookup via `ProjectDirs`
  - dispatch to YouTube, SoundCloud, HypeM, or generic `yt-dlp`
- `src/plugin/ytdlp.rs`
  - checks `yt-dlp` availability
  - extracts metadata and playlist entries
  - downloads/caches tracks
  - emits machine-readable progress for the loading TUI
  - contains current service-specific failure explanations
- `src/plugin/youtube.rs`
  - normalizes some watch URLs with both `v=` and `list=`
  - currently uses the more reliable download-first path
- `src/plugin/soundcloud.rs`
  - prefers stream-first resolution and falls back to download-first
- `src/plugin/hypem.rs`
  - prefers stream-first resolution and falls back to download-first

- `src/plugin/listentothis.rs`
  - Reddit closed anonymous JSON/RSS and new API apps in 2026, so this resolves
    a third-party YouTube playlist (`MIRROR_PLAYLIST`) through the YouTube
    plugin. Its freshness is out of our hands; swap the constant if it dies
  - `plugin::canonical_target` (called in `play_file`) maps every spelling to
    one Reddit URL, so history keeps a single collection row

`plugin::resolve_url` intercepts Spotify URLs/URIs **before** the `yt-dlp`
availability check and dispatches to `crate::spotify::resolve`, so Spotify works
without `yt-dlp` installed.

### Spotify playback model

Spotify is not a `yt-dlp` plugin — it has no downloadable audio. `src/spotify/`
uses librespot:

- `src/spotify/mod.rs`
  - `is_spotify_url`, URL/URI parsing (`open.spotify.com/...`, `intl-xx`
    prefixes, `spotify:` URIs)
  - a shared runtime (`OnceLock`, never replaced — it hosts player tasks) plus a
    rebuildable `Session` (`Mutex<Option<Session>>`). `session()` reconnects from
    cached credentials when the previous session `is_invalid()` (sleep/wake,
    network change) — librespot's core `Session` does **not** auto-reconnect, so
    track transitions self-heal here. `login()` runs the `librespot-oauth`
    browser flow once. `Session::new` calls `Handle::current()`, so it must be
    built **inside** the runtime (`runtime.block_on`)
  - `resolve()` → `Vec<TrackInfo>` for a track, playlist, or album, fetching
    track metadata + album art concurrently (bounded batches). Album art is a
    public `i.scdn.co` JPEG keyed by file id, cached under `spotify/art/`
  - `ensure_track_available()` uses librespot's `AudioItem` availability to fail
    a single unplayable track at resolve time, so `resolve_url_with_startup`
    surfaces the "track unavailable" modal instead of playing silence
- `src/spotify/login.rs` — the OAuth PKCE flow, driven directly with the
  `oauth2` crate (not `librespot-oauth`, which stays in the tree via
  librespot-core; oauth2/open/url are direct deps with `default-features =
  false` on oauth2 to keep the rustls stack out) so the TUI can display the
  auth URL, nothing writes to stdout, and Esc cancels the port-8898 redirect
  listener cleanly (non-blocking accept + cancel flag; the redirect's OAuth
  `state` is verified). `start_login()` runs on a background thread and
  streams `LoginPhase` over a channel; both the TUI recovery screen and
  `looper spotify login` consume it. A dead login at resolve time surfaces as
  a typed `SpotifyAuthError` (librespot connect errors with kind
  `PermissionDenied`/`Unauthenticated`, or no cached credentials), which the
  TUI turns into a "Spotify login needed" modal — `enter` re-logs-in in the
  browser and then re-resolves the originally requested URL.
- `src/spotify/search.rs` — catalog search via the public Web API
  (`/v1/search`). Spotify rejects Web API calls made with librespot-session
  tokens (429 on every endpoint; Mercury keymaster/searchview are retired), so
  search requires the user's own API app: `SPOTIFY_CLIENT_ID` /
  `SPOTIFY_CLIENT_SECRET` env vars feed a client-credentials token, cached
  in-process until shortly before expiry. Missing vars produce a multi-line
  setup-instructions error shown in the search overlay. Independent of the
  Premium login (search works without it; playback doesn't). Returns
  `SearchResults { tracks, artists, albums, playlists }` of `SearchItem`s.
  Track/album/playlist `uri`s are valid `resolve()` targets; **artist URIs are
  not playable** — Enter on an ARTISTS row fetches the full discography via
  `artist_albums()` (`/v1/artists/{id}/albums`, grouped into a `Discography`)
  and swaps it into the overlay. Playlist `items` can contain literal `null`s
  (post-2024 API changes) — the parser filters them. Dev-mode API apps reject
  `limit` > 10 (400 "Invalid limit", 2025 restriction), so search and the
  discography pager both use `limit=10`; discography paging is capped at 50
  entries to bound blocking time on the TUI thread.
- `src/spotify/sink.rs` — the bridge. librespot's `Player` pushes decoded PCM
  into a custom `Sink`; a bounded channel carries it to a rodio `Source`. The
  sink blocks under backpressure (throttling the decoder to real time); the
  source yields silence on underrun. An `EndSignal` lets the source end on
  demand: single tracks loop forever (listener re-`load`s on `EndOfTrack`),
  playlist tracks finish so `play_loop`'s `sink.empty()` advances to the next.

### Cache model

Cache files are named `<id>.<ext>` by yt-dlp, but a `HistoryRow` only stores the
replay URL. YouTube ids are recoverable from the URL; SoundCloud's
download-first fallback uses an internal number that never appears in one. So
`cache::record_in` writes a `source_url → id` entry to `<cache_dir>/index.json`
at every successful download (called from `prepare_track_for_playback` and
`prefetch_worker_loop`, which have the title and service the index also stores).

The index lives *in* the cache directory on purpose: wiping the cache takes the
index with it. It is machine-local and deliberately stays out of the synced
SQLite DB, for the same reason the volume setting does. **looper never prunes
the cache itself** — it only grows until the user or the OS clears it, or
`looper cache delete` is run.

`CacheState` has three values, and the third matters: `NotApplicable` (Spotify,
local files, collection rows) is distinct from `NotCached`, because a missing
file only means something where a file was possible. The history table renders
them `●` / `○` / blank. Directory scanning is the source of truth for what
exists; the index only adds names, so a file with no index entry still lists
(by id) and still deletes.

`looper cache list` / `looper cache delete <id|url|all>` (`--yes` skips the
`all` confirmation) live in `main.rs::cmd_cache`, printing to stdout like
`looper config show`.

### Playback inputs

`PlaybackInput` currently supports:

- `File(PathBuf)` — local files and cached remote tracks
- `HttpStream { .. }` — direct HTTP-backed stream reader
- `ProcessStdout { .. }` — process-backed stream through `stream-download`
- `Spotify { track_uri }` — handled in `AudioPlayer::new` by the librespot
  bridge (`src/spotify/`); never reaches the file/stream reader path. Pause works
  via rodio backpressure; seek is a no-op

Note that YouTube is intentionally on the cached-file path right now because direct/process streaming proved less reliable than download-first with current `yt-dlp` behavior.

### TUI states

There are now two major UI modes:

- loading scene for uncached remote startup
  - title
  - service label
  - progress bar
  - downloaded bytes / total bytes
  - speed / ETA
  - ambient animation
- playback scene
  - header with service badge (`YT`, `SC`, `HM`)
  - scatter visualizer
  - progress bar
  - footer / micro-status
  - optional compact cache badge like `CACHE 42%`
- Editor's Picks (`draw_picks_browser`) — the tab bare `looper` opens on.
  `browse_history_session` holds the current `BrowserTab`; `tab` switches to
  History. Picks are static and never written to the DB; playing one records
  history like any `play --url`. To change the list, edit `assets/picks.toml`
  (screen order = file order), update the count in the `shipped_list_is_valid`
  test, run `cargo test picks`, and release.
- history browser (`browse_history_session`) — the History tab when `looper`
  is run with no `--url`; also reachable mid-playback via the `p` overlay. `enter`
  replays the selected row. Fresh panels sort by Last Played descending
  (`HistoryPanelState::fresh()`) so the just-played row is on top. Rows are
  tracks or collections (`RecordKind` in `storage.rs`): a playlist/album launch
  records **only** a collection row (keyed by the URL the user asked for, title
  from the resolver's collection name, URL fallback) — passive playlist listening
  writes no per-track rows. A track inside a playlist earns its own row only via
  a deliberate act: starring it with `s` (`Storage::ensure_track_row`, born with
  `play_count` 0) or `l`-looping it (normal `record_play`).
  A `●`/`○` column marks whether a row's audio is cached (see "Cache model");
  `c` filters the list to cached rows only — `HistoryPanelState` keeps
  `all_rows` alongside the displayed `rows` so `selected` always indexes what
  is drawn. Collection rows render with a `≡ ` title prefix and replay through the same
  rail — `enter` re-resolves the whole playlist. Deleting a collection row does
  not touch its tracks (no membership is stored).
- a dead end reached from `looper play --url X` falls through to the history
  browser rather than exiting: `play_file` matches `SessionOutcome` and calls
  `browse_history_session` on `BackToHistory`. Both recovery modals offer
  "[esc] back" / "[any key] back", so that entry point has to open one — on
  the History tab. `q` still exits.
- "download failed" modal (`draw_download_error`) — shown when a track's audio
  download fails *after* resolve succeeded. Offers `r` retry, `n` skip track
  (playlists only), `esc` back to the tab you came from, `d` prune the row (only when it has
  one), `q` quit. Retry
  exists because these failures are often transient (an expired media URL, a
  rate-limited player client) where the same URL succeeds seconds later. The
  key map is a pure function (`download_failure_choice`) so it is unit-tested.
- "track unavailable" modal (`draw_replay_error`) — non-fatal overlay shown when
  a replay target can't be resolved; `d` prunes the dead row (offered only
  when there is one), any other key returns to the tab you came from. Its detail line is the resolver's real error
  message (falling back to the generic guess only when the message is empty).
- "Spotify login needed" modal + login waiting screen
  (`draw_spotify_login_prompt`, `draw_spotify_login_wait`) — shown instead of
  the generic modal when resolve fails with a dead Spotify login. `enter`
  starts the in-TUI OAuth flow (browser + spinner + fallback auth URL, `esc`
  cancels back to the modal), success re-resolves and plays the original URL;
  any other key returns to the history browser.
- Spotify search overlay (`/` from playback or the history browser;
  `draw_search_overlay`). Query focus: type, Enter searches (one blocking Web
  API call; a "searching…" frame is drawn first), Esc closes. Results focus:
  `j`/`k` move (headers are skipped), `gg`/`G` jump, `/` re-edits the query,
  Enter plays the selection through the normal replay rail
  (`LoopAction::ReplayTarget` in playback; `play_file_session` in the history
  browser) — except on an ARTISTS row, where Enter swaps the overlay to the
  artist's discography (ALBUMS / SINGLES & EPS / COMPILATIONS sections) via
  `panel.pending_artist` and the same "searching…" deferred-execute rail;
  `/` + Enter re-runs the text search to get back. While open the overlay
  captures all keys; only Ctrl-C quits.

### Playlist behavior

- single local or remote track: `repeat_infinite()`
- playlist: play each track once, then loop the playlist
- `l` on a playlist track arms "loop this song" (`KeyCommand::ToggleLoopCurrent`
  → `AppState.loop_armed`; second `l` disarms, `n`/`b` clear it): when the song
  ends, `run_loop` returns `LoopAction::LoopCurrentTrack` and `loop_playlist`
  re-plays the same index with `solo_loop = true` — a fresh `AudioPlayer` with
  `loop_forever` on (this is what wires librespot's end-of-track re-load, so it
  works for Spotify and files alike). While solo-looping, `n`/`b` resume the
  playlist; `l` is inert (rodio's `repeat_infinite` can't be un-repeated).
  Arming also stamps `loop_anim_start`, which drives a ~1.2s vortex in the
  scatter visualizer (`vortex_cell` in `tui.rs`: field damps, a spinning ring
  with a center `∞` eases in and out). The header metadata line always names
  the loop scope: `∞ loops playlist`, `⟲ will loop this song` (armed, amber),
  `∞ looping track · [n] resume playlist` (solo), or `∞ looping track` (plain
  single track).
- `ss` (second `s` within 400 ms, detected in `dispatch_command`) on a Spotify
  track adds it to Liked Songs and leaves the local star on; a single `s` still
  toggles only the local star, immediately. Add-only: it never unlikes, and the
  footer's "Liked" state covers the current play, not the account.
  `spotify::like_track` posts a hand-encoded protobuf on a background thread;
  `run_loop` polls the `SpotifyLike::Saving` receiver. **Internal endpoint,
  could break**: `/collection/v2/write` is Spotify's private client API (schema
  from librespot-protocol's `collection2v2.proto`; see the comment there).
- `a` / `r` on a Spotify track (footer hints shown only for Spotify) play the
  track's album or its song radio immediately, replacing the current playlist
  via `LoopAction::ReplayTarget`. Album uses `TrackInfo.album_uri`. Radio uses
  looper's own `spotify:radio:<track id>` target, which `spotify::resolve` turns
  into Spotify's generated playlist via librespot's `get_radio_for_track`
  (unofficial `inspiredby-mix` endpoint). History stores the radio target, so a
  replay asks for a fresh radio. There is no "back" to the previous playlist.
- a playlist launch writes a collection history row (`collection_record`, called
  in `play_tracks`) with `play_count` = launches (not loop passes); played
  seconds accrue **only to the collection row** (`collection_key` threaded
  through `play_single_track`; per-track rows aren't written for passive
  playlist listening — see history browser notes above). A solo-looped track is
  the exception: it records itself like a directly-requested single track, and
  its seconds go to the track row, not the collection. yt-dlp playlists get
  their collection name from `playlist_title`/`playlist` in the entry JSON;
  Spotify stamps it during resolve. A 1-track playlist takes the single-track
  path (`tracks.len() > 1` gate) and records no collection row.
- `PrefetchWorker` in `play_loop.rs` uses a bounded channel and background thread to cache current/next tracks where applicable. **Spotify tracks are skipped** by the prefetcher (they stream in-process via librespot and have no `source_url` to download), so there is a brief loading screen between Spotify playlist tracks
- remote playlists are re-resolved each full loop so expiring service URLs are less likely to be reused forever

### Threading model

- rodio owns the audio output thread
- on Linux/Windows the main thread owns the TUI event loop and app state
- on **macOS** the main thread is owned by `NSApp.run()`; the TUI event loop runs on a `looper-tui` worker thread (required for `MPRemoteCommandCenter` callbacks). `std::process::exit` from the worker terminates the runloop on completion.
- the visualizer reads from `sample_buf: Arc<Mutex<VecDeque<f32>>>`
- prefetch uses a background worker thread
- some stream-backed audio inputs create a Tokio runtime inside `AudioPlayer`
- Spotify owns a process-wide Tokio runtime in `src/spotify/` (`OnceLock`, never replaced — librespot's `Player` and the end-of-track loop listener run on it). The `Session` lives in a `Mutex<Option<Session>>` and is rebuilt by `session()` when `is_invalid()`, so a dropped connection reconnects at the next track (the currently-playing track's `Player` is bound to the old session and can't self-heal mid-stream; a single track looping forever won't recover until restart). The bridge's end-of-track listener is aborted when the `AudioPlayer`'s `SpotifyPlayback` drops, releasing the `Player`
- media-key events from `souvlaki` arrive on the OS-specific thread (macOS: main / AppKit; Linux: souvlaki's own DBus thread) and are forwarded to the TUI thread via an `mpsc::Receiver<KeyCommand>` drained inside `run_loop`

## Notable Design Decisions

- `reattach_stdin_to_tty()` (Unix only) reopens `/dev/tty` when stdin is piped so crossterm still works
- `-`/`+` step software volume ~2 dB per press (multiplicative — linear steps
  feel uneven): rodio sink gain clamped to `0.01..=1.0`, shown in the footer as
  `Vol n%`. Persisted per-machine in `~/.config/looper/volume` — deliberately
  **not** in the synced SQLite DB, since volume compensates for this machine's
  DAC/amp — and re-applied to each track's fresh `AudioPlayer` in
  `play_single_track`. Covers every source including Spotify because librespot
  PCM flows through the same rodio `Player`.
- loop counting for repeated single tracks uses wall-clock elapsed time because `repeat_infinite()` does not reset sink position
- per-band AGC keeps the scatter visualizer lively across different mixes
- YouTube currently favors reliability over immediacy: cached download-first instead of direct stream-first
- remote loading is presented in-TUI instead of as plain stderr logging
- a failed track **download** is not fatal either. `prepare_track_for_playback`
  returns `TrackPrep::{Ready,Quit,Failed}` rather than `Result<bool>`, and
  `play_tracks`/`loop_playlist` return `TracksOutcome` rather than an
  `Option<String>` that conflated "quit" with "done" — that missing vocabulary
  is why a transient yt-dlp 403 used to tear down the whole TUI from
  `play_loop.rs`'s download path while resolve failures showed a modal.
- an unresolvable replay target (private/removed/region-locked/expired live
  stream) is **not** fatal: `resolve_url_with_startup` returns
  `ResolveStartupOutcome::Failed`, `play_file_session` shows the "track
  unavailable" modal, and replay from the history browser returns to the list
  (`SessionOutcome::BackToHistory`) rather than exiting. Quitting playback with
  `q` still exits the app (`SessionOutcome::Quit`). This is intentional — a
  "jukebox historian" accumulates links that inevitably rot.
- Spotify streams at 320 kbps Ogg Vorbis (`Bitrate320` in `open_playback`;
  librespot's own default is 160). Spotify Lossless is **not possible** here: it
  sits behind DRM librespot doesn't support, and its maintainers stopped that
  work after hearing from Spotify (librespot-org/librespot#1583).
- Spotify playback uses librespot (reverse-engineered Spotify Connect),
  **Premium-only**, with a custom librespot `Sink` feeding rodio so the
  visualizer keeps working — rather than librespot's own rodio backend (which
  would bypass the sample tap and also drag a second, incompatible rodio into
  the tree). `librespot-playback` is therefore `default-features = false`.
- `vergen` is pinned to `9.0.6` (`Cargo.lock`) to keep librespot-core's build
  script compiling; see the note in `Cargo.toml`/`Makefile`. Re-pin after a
  `cargo update` with `cargo update -p vergen --precise 9.0.6` if the build
  fails with a vergen-lib trait mismatch.
- a directly-requested **single** Spotify track that is unavailable is caught at
  resolve (`ensure_track_available`) so it shows the modal; unavailable tracks
  inside a playlist/album are silently dropped during concurrent metadata fetch.
- the OS Now Playing widget (`media_controls::set_metadata`) gets title, artist
  (real artist when the source provides one — Spotify `Track.artists`, yt-dlp
  `artist`/`uploader`; falls back to the service name), album (the playlist/album
  `collection`), and cover art. Cover art is passed as a percent-encoded
  `file://` URL of `thumbnail_path` (souvlaki hands it to `NSImage` /
  MPRIS). Stream-first SoundCloud/HypeM tracks fetch their thumbnail lazily at
  playback via `ytdlp::fetch_thumbnail`; local files (no embedded art) use a
  bundled fallback cover embedded from `assets/local-cover.png` via
  `include_bytes!` and materialized into the cache, so the widget is never blank.
- **macOS releases ship as `Looper.app`**, not a bare binary
  (`scripts/bundle-app.sh`; `make bundle`, `make install`, CI and the formula
  all go through it). Raycast's Now Playing widget (via its bundled
  MediaRemoteAdapter) only shows clients running from inside an app bundle. A
  bare binary is reported under its ad-hoc signing id `looper-<hash>` and dropped,
  and so is a binary re-signed with a real id, or a symlink into the bundle.
  So `bin/looper` is an `exec` wrapper (`write_exec_script` in the formula),
  never a symlink. LaunchServices registration is *not* needed. The
  tarball carries `LICENSE` beside `Looper.app` so Homebrew doesn't `cd` into
  the lone directory. Icon: `assets/macos/looper-icon.svg` (full) and
  `looper-icon-small.svg` (16/32px slots, which is what Raycast's corner badge
  renders), compiled to the committed `Looper.icns` by `make icns`.
- **Album-art palette.** The scatter visualizer (and the `l` vortex ring)
  colors its bass→treble gradient from the cover, CarPlay-style:
  `Palette::from_image` bins a 48px thumbnail by hue, weighting by *chroma*
  squared (not HSL saturation, which rates near-black navy as vivid), keeps
  hues ≥40° apart, rotates the hue order to start after the widest gap so the
  sweep never doubles back, blends stops in HSL (RGB blends go muddy), and
  lifts lightness to 0.55–0.72 so dark art stays visible on a dark terminal.
  Covers with <2% colored pixels keep the default gradient. The cover is
  decoded once (`load_cover`) and shared with the header art. Track changes
  crossfade over `PALETTE_FADE` (1.2s, smoothstep) from the palette last on
  screen, carried across `AppState`s in the `SHOWN_PALETTE` static in
  `play_loop.rs`. The paused-state ocean scene keeps its own fixed colors.
- `souvlaki` is wired with the `use_zbus` feature so Linux builds don't need `libdbus-1-dev`; macOS uses `MPRemoteCommandCenter` + `MPNowPlayingInfoCenter` directly. Windows is intentionally unwired (would need a hidden message-only HWND + a per-tick `pump_event_queue`).

## Tests

- integration tests live in `tests/integration.rs`
- `test_play` remains ignored because it needs real audio output and a terminal
- `src/plugin/ytdlp.rs` has parser tests for `yt-dlp` progress lines

When changing remote playback:

- run `cargo build`
- run `cargo test`
- prefer a real manual smoke test with a public URL for the affected service

## Things Likely To Need Care

- `yt-dlp` output formats and YouTube behavior can change over time
- service-specific restrictions can break public URLs without any Rust-side regression
- terminal restore correctness matters whenever touching loading/playback state transitions
- the worktree may contain user changes; do not revert unrelated modifications
- `docs/maintenance.md` tracks dependency watch items (the `block v0.1.6`
  future-incompat warning via souvlaki, the vergen pin) — check it on
  toolchain or dependency bumps
