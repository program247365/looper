# Editor's Picks Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `looper` with no arguments opens on a Picks tab: a static list that ships in the binary, one `tab` away from History.

**Architecture:** `assets/picks.toml` is embedded with `include_str!` and parsed by a new `src/picks.rs`. The existing `browse_history_session` loop gains a current tab; each tab has its own key handler and selected row. Playing a pick uses the existing `play_file_session`, so history recording needs no new code.

**Tech Stack:** Rust 2018 edition, ratatui/crossterm, serde, toml 0.9.

**Spec:** `docs/superpowers/specs/2026-12-16-editors-picks-design.md`

## Global Constraints

- Never run `cargo update` (`vergen` is pinned to 9.0.6) or a repo-wide `cargo fmt`.
- `toml = { version = "0.9", default-features = false, features = ["parse", "serde"] }`. The only `Cargo.lock` change allowed is `"toml"` joining looper's dependency list.
- Picks are never written to the database; only playing one records history.
- The `p` overlay during playback stays history-only.
- Stage files by name. Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

- First run with an empty history: `tab` must still switch both ways (Task 2).
- An 80x24 terminal: 20 picks don't fit, so the selected last pick must scroll into view (Task 2).
- A pick that is removed or region-locked and was never played: the modal names the pick, not its URL, and doesn't offer to remove a history row that doesn't exist (Task 3).
- `tab` while a delete confirmation is open on History: cancels the delete and stays put (Task 2).
- A share link pasted into `picks.toml` with `?si=` tracking or a `youtu.be` host: the shipped-list test rejects it, because it would create a second history row for the same music (Task 1).

---

### Task 1: The list and its parser

**Files:**
- Create: `assets/picks.toml`, `src/picks.rs`
- Modify: `Cargo.toml`, `Cargo.lock`, `src/main.rs` (`mod picks;`), `src/storage.rs:84` (`RecordKind` derives `serde::Deserialize` with `#[serde(rename_all = "lowercase")]`)
- Test: inline in `src/picks.rs`

**Interfaces:**
- Produces:
  - `#[derive(Clone, Debug, Deserialize)] pub struct Pick { pub title: String, pub url: String, pub kind: RecordKind, pub note: Option<String> }`
  - `impl Pick { pub fn platform(&self) -> &'static str }`: `"Spotify"`, `"YouTube"`, `"SoundCloud"`, `"HypeM"`, else `"Online"`
  - `pub fn all() -> &'static [Pick]`: parsed once into a `OnceLock`; a parse failure panics (the test below keeps that from shipping)
  - `pub fn title_for_url(url: &str) -> Option<&'static str>`: exact URL match

- [ ] **Step 1: Write the failing tests** in `src/picks.rs`

```rust
#[test]
fn shipped_list_is_valid() {
    let picks = all();
    assert_eq!(picks.len(), 20);
    let mut seen = std::collections::HashSet::new();
    for pick in picks {
        assert!(!pick.title.trim().is_empty(), "{}", pick.url);
        assert!(seen.insert(&pick.url), "duplicate: {}", pick.url);
        let canonical = [
            "https://www.youtube.com/watch?v=",
            "https://www.youtube.com/playlist?list=",
            "https://soundcloud.com/",
            "https://hypem.com/track/",
            "https://open.spotify.com/track/",
            "https://open.spotify.com/album/",
            "https://open.spotify.com/playlist/",
        ];
        assert!(canonical.iter().any(|p| pick.url.starts_with(p)), "{}", pick.url);
        assert!(!pick.url.contains("?si=") && !pick.url.contains("&si="), "{}", pick.url);
        // Personalized Spotify mixes differ per listener.
        assert!(!pick.url.contains("/37i9dQZF1E"), "{}", pick.url);
        if pick.platform() == "Spotify" {
            let is_track = pick.url.contains("/track/");
            assert_eq!(pick.kind == RecordKind::Track, is_track, "{}", pick.url);
        }
    }
}

#[test]
fn first_pick_plays_without_spotify_premium() {
    assert_ne!(all()[0].platform(), "Spotify");
}

#[test]
fn title_lookup_matches_exact_url() {
    assert_eq!(
        title_for_url("https://open.spotify.com/album/382ObEPsp2rxGrnsizN5TX"),
        Some("TRON: Legacy Reconfigured")
    );
    assert_eq!(title_for_url("https://example.com"), None);
}
```

- [ ] **Step 2: Run** `cargo test picks`. Expected: compile failure, `all` not found.

- [ ] **Step 3: Create `assets/picks.toml`** with one `[[pick]]` per row, in this order. YouTube URLs are `https://www.youtube.com/watch?v=<id>`; Spotify URLs are `https://open.spotify.com/<type>/<id>`. Start the file with a comment: the order here is the order on screen, use clean URLs without `?si=`, no personalized Spotify mixes, HypeM tracks only.

| title | id | kind | note |
|---|---|---|---|
| under the fabric (Mexico City) | YouTube `0sZF6YzhrRU` | track | Fred again.. & LATIN MAFIA |
| DUNE Ambience for Work and Study | YouTube `00O5bX8rpLk` | track | Empyreal Ambient, 3 hours |
| this is what deep ambient techno is supposed to feel like | YouTube `eeD0bjlVggo` | track | lowkey ambient, 1 hour |
| Music for Work: Deep Focus Mix | YouTube `xAR6N9N8e6U` | track | Chill Music Lab, 90 min |
| CITADEL Mountain Outpost | YouTube `Dvwaq1rwioQ` | track | Ambient Outpost, 2 hours |
| Star Wars: Across the Stars (Piano) | YouTube `ZdyiXIlKe_Y` | track | Patrik Pietschmann |
| F1: Hans Zimmer (Cinematic Piano Solo) | YouTube `KsazHoyNdxY` | track | Katherine Cordova |
| ALONE: Dark Forest | YouTube `bNmP4NsYgRI` | track | Ambient Outpost, 2 hours |
| Winter Mission Outpost 3 | YouTube `08sjZqaxRoU` | track | Ambient Outpost, 2 hours |
| pure logic. | YouTube `53VgNxEhGZo` | track | deep archive, 2 hours |
| The Most Relaxing INTERSTELLAR Music | YouTube `QR8kuofFY7M` | track | Ambient Cinematics, 10 hours |
| just turn it on for ten hours. | YouTube `8hnBARKWUy4` | track | hijaq., 10 hours |
| SILENT Watch | YouTube `hSwcHHPcw2o` | track | Ambient Outpost, 2 hours |
| DesignerMX | Spotify `playlist/1pGjb83id4nkynRfhNkzcZ` | collection | playlist |
| TRON: Legacy - The Complete Edition | Spotify `album/3AMXFnwHWXCvNr5NCCpLZI` | collection | Daft Punk |
| The Social Network | Spotify `album/1ijkFiMeHopKkHyvQCWxUa` | collection | Trent Reznor & Atticus Ross |
| TRON: Legacy Reconfigured | Spotify `album/382ObEPsp2rxGrnsizN5TX` | collection | Daft Punk |
| I Wrote You A Letter | Spotify `album/1EHDAMMjP2UCAEdmqf7704` | collection | M83 |
| Hurry Up, We're Dreaming | Spotify `album/6EB14IXV5oyOiItGBv7mtG` | collection | M83 |
| No Man's Sky: Music For An Infinite Universe | Spotify `album/0ZGVyb6ue49aXwtwAbOWfJ` | collection | 65daysofstatic |

- [ ] **Step 4: Implement `src/picks.rs`** to the interfaces above.

- [ ] **Step 5: Verify.** `cargo test picks` passes 3 tests. `git diff Cargo.lock` shows one added line, `"toml",`.

- [ ] **Step 6: Commit** `Cargo.toml Cargo.lock assets/picks.toml src/picks.rs src/main.rs src/storage.rs` as `feat: ship an editor's picks list`.

---

### Task 2: The Picks tab

**Files:**
- Modify: `src/tui.rs` (`draw_history_browser` ~976, plus new types beside `HistoryPanelState`), `src/play_loop.rs` (`browse_history`, `play_file`, `browse_history_session`, `KeyCommand`, `handle_history_browser_key_event`)
- Test: the existing inline test modules in both files

**Interfaces:**
- Consumes: `picks::all()`, `Pick` (Task 1)
- Produces:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum BrowserTab { Picks, History }` in `tui.rs`
  - `pub fn draw_picks_browser(frame: &mut ratatui::Frame, picks: &[Pick], selected: usize, sync_warning: Option<&SyncWarning>)` in `tui.rs`
  - `KeyCommand::SwitchTab`
  - `fn handle_picks_key_event(key: KeyEvent) -> KeyCommand` in `play_loop.rs`
  - `browse_history_session(.., initial_tab: BrowserTab)`

- [ ] **Step 1: Write the failing tests**

In `play_loop.rs`:

```rust
#[test]
fn picks_tab_routes_only_its_own_keys() {
    let press = |code| handle_picks_key_event(KeyEvent::new(code, KeyModifiers::NONE));
    assert_eq!(press(KeyCode::Char('j')), KeyCommand::HistoryNext);
    assert_eq!(press(KeyCode::Char('k')), KeyCommand::HistoryPrev);
    assert_eq!(press(KeyCode::Enter), KeyCommand::HistoryReplay);
    assert_eq!(press(KeyCode::Char('/')), KeyCommand::SearchOpen);
    assert_eq!(press(KeyCode::Tab), KeyCommand::SwitchTab);
    assert_eq!(press(KeyCode::Char('q')), KeyCommand::Quit);
    for key in ['h', 'l', 'r', 's', 'd', 'c'] {
        assert_eq!(press(KeyCode::Char(key)), KeyCommand::None, "{key}");
    }
    assert_eq!(
        handle_picks_key_event(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        KeyCommand::Quit
    );
}

#[test]
fn tab_leaves_history_even_when_empty_but_not_mid_delete() {
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(
        handle_history_browser_key_event(tab, &HistoryPanelState::fresh()),
        KeyCommand::SwitchTab
    );
    assert_eq!(
        handle_history_browser_key_event(tab, &panel_with_one_row(true)),
        KeyCommand::HistoryDeleteCancel
    );
}
```

In `tui.rs`:

```rust
#[test]
fn picks_browser_renders_list_and_tabs() {
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    let picks = crate::picks::all();
    terminal.draw(|f| draw_picks_browser(f, picks, 0, None)).unwrap();
    assert!(buffer_contains(&terminal, "[ Editor's Picks ]   History"));
    assert!(buffer_contains(&terminal, "tab switch"));
    assert!(buffer_contains(&terminal, "CITADEL Mountain Outpost"));
    assert!(!buffer_contains(&terminal, "≡ CITADEL"));
    assert!(buffer_contains(&terminal, "≡ TRON: Legacy Reconfigured"));
    assert!(buffer_contains(&terminal, "Ambient Outpost, 2 hours"));
}

#[test]
fn picks_browser_scrolls_to_selection_at_80x24() {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let picks = crate::picks::all();
    terminal.draw(|f| draw_picks_browser(f, picks, picks.len() - 1, None)).unwrap();
    assert!(buffer_contains(&terminal, "No Man's Sky"));
}

#[test]
fn history_browser_shows_tabs() {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|f| draw_history_browser(f, &HistoryPanelState::fresh(), None))
        .unwrap();
    assert!(buffer_contains(&terminal, "Editor's Picks   [ History ]"));
}
```

- [ ] **Step 2: Run** `cargo test picks` and `cargo test tab`. Expected: compile failures for the missing names.

- [ ] **Step 3: Rendering in `tui.rs`.** Move the sync-warning split and the bordered header box out of `draw_history_browser` into a private helper both browsers call. The header's first line is the tab bar: the active tab in `[ ]`, then `tab switch`. This replaces the "Playlist History" title and is the only place the `tab` hint appears, because the History key line already fills 80 columns. Picks' second line is `enter play  j/k move  / search  q quit`; its third is `Hand-picked and shipped with looper. Press enter to start the loop.` Picks columns: title `Min(20)`, platform `Length(10)`, note `Length(28)`, with History's header, `≡`, and highlight styles. History's bottom line no longer claims bare `looper` opens there; use `` `looper` opens on Editor's Picks. `looper play --url ...` jumps straight into playback. ``

- [ ] **Step 4: Keys and session in `play_loop.rs`.**
  - `browse_history` passes `BrowserTab::Picks`. `play_file`'s dead-end path passes `BrowserTab::History`.
  - The session holds `tab` and `picks_selected: usize` as locals, so both survive a play. `SwitchTab` flips `tab`.
  - Route keys by `tab`. `HistoryNext`, `HistoryPrev` and `HistoryReplay` act on the active tab's list; all other history commands can only come from the History handler.
  - Replaying on either tab goes through the same `play_file_session` call, and `BackToHistory` refreshes the history panel without changing `tab`.
  - Replace the three `draw_history_browser` calls in this function with one local helper that draws the active tab, so the search overlay sits over the right one.
  - The window title is `looper — editor's picks` on Picks.
  - Add `SwitchTab` to the exhaustive no-op arm in the playback `KeyCommand` match if the compiler asks.

- [ ] **Step 5: Verify.** `cargo test` passes. Then by hand with `cargo run`: opens on Picks; `tab` both ways keeps each tab's selected row; `/` then `esc` returns to the same tab; enter on CITADEL plays, `q` quits, and the next launch shows it in History. `cargo run -- play --url <an unavailable YouTube URL>` then any key opens on History.

- [ ] **Step 6: Commit** `src/tui.rs src/play_loop.rs` as `feat: open on an Editor's Picks tab`.

---

### Task 3: Failure modals that fit a pick

**Files:**
- Modify: `src/tui.rs:755` (`draw_replay_error`), `src/tui.rs:808` (`draw_download_error`), `src/play_loop.rs` (`handle_unresolvable_replay`, `handle_download_failure`, `download_failure_choice`)
- Test: the existing inline test modules

**Interfaces:**
- Consumes: `picks::title_for_url` (Task 1)
- Produces: a trailing `in_history: bool` parameter on `draw_replay_error`, `draw_download_error` and `download_failure_choice`; `fn unavailable_title(history_title: Option<String>, target: &str) -> String`

- [ ] **Step 1: Write the failing tests**

```rust
// play_loop.rs
#[test]
fn unavailable_title_prefers_history_then_pick_then_url() {
    let pick = "https://open.spotify.com/album/382ObEPsp2rxGrnsizN5TX";
    assert_eq!(unavailable_title(Some("Mine".into()), pick), "Mine");
    assert_eq!(unavailable_title(None, pick), "TRON: Legacy Reconfigured");
    assert_eq!(unavailable_title(None, "https://x.test/a"), "https://x.test/a");
}

#[test]
fn download_failure_ignores_d_without_a_history_row() {
    let d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE);
    assert_eq!(download_failure_choice(d, false, true), Some(DownloadFailureChoice::DeleteRow));
    assert_eq!(download_failure_choice(d, false, false), None);
}

// tui.rs
#[test]
fn failure_modals_offer_removal_only_for_history_rows() {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    for in_history in [true, false] {
        terminal.draw(|f| draw_replay_error(f, "T", "gone", in_history)).unwrap();
        assert_eq!(buffer_contains(&terminal, "remove from history"), in_history);
        terminal.draw(|f| draw_download_error(f, "T", "403", false, in_history)).unwrap();
        assert_eq!(buffer_contains(&terminal, "remove from history"), in_history);
        assert!(buffer_contains(&terminal, "[esc] back"));
    }
}
```

- [ ] **Step 2: Run** `cargo test failure` and `cargo test unavailable_title`. Expected: compile failures.

- [ ] **Step 3: Implement.** `in_history` is `title_for_replay_target(target)?.is_some()`, using the track's `source_url` in the download case (`false` when it has none). In the unavailable modal without a row, `d` is just another key that goes back. Update existing callers and tests for the new parameter.

- [ ] **Step 4: Verify.** `cargo test` passes.

- [ ] **Step 5: Commit** `src/tui.rs src/play_loop.rs` as `fix: failure modals offer removal only for tracks in history`.

---

### Task 4: Docs

**Files:**
- Modify: `README.md` (lines 39, 61-65), `docs/usage.md` (Default startup, Controls, Played-songs panel), `src/main.rs` (doc comment, `EXAMPLES`, `TUI CONTROLS`), `CLAUDE.md` (TUI states, main modules), `WORKLOG.md` (append only)

- [ ] **Step 1: Update** each place that says bare `looper` opens history. Document `tab`, and that Spotify picks need Premium. In CLAUDE.md, add `src/picks.rs` and how to change the list: edit `assets/picks.toml`, run `cargo test picks` (the test pins the count), release. The README screenshot stays, captioned as the History tab.

- [ ] **Step 2: Verify.** `cargo test` passes, `cargo run -- --help` shows `tab`, and `rg -n "opens here|opens directly into playlist history|browse your playback history" README.md docs/usage.md src` finds nothing.

- [ ] **Step 3: Commit** the five files as `docs: describe the Editor's Picks tab`.
