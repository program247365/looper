use color_eyre::eyre::Result;
use crossterm::{
    event::{
        self, DisableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    },
    execute,
    terminal::{disable_raw_mode, LeaveAlternateScreen},
};
#[cfg(unix)]
use libc;
use std::{
    collections::HashSet,
    io::{stdout, Write},
    path::Path,
    sync::{
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use ratatui_image::picker::Picker;

use crate::audio::AudioPlayer;
use crate::download::{DownloadEvent, LoadingPhase};
use crate::media_controls::MediaSessionHandle;
use crate::palette::Palette;
use crate::cache;
use crate::picks;
use crate::playback_input::PlaybackInput;
use crate::plugin::{self, hypem, ytdlp, TrackInfo};
use crate::quips::startup_quip;
use crate::spotify;
use crate::storage::{
    collection_record, read_volume_config, track_record, write_volume_config, SharedStorage,
    Storage, SyncWarning,
};
use crate::tui::{
    draw, draw_download_error, draw_history_browser, draw_picks_browser, draw_replay_error, draw_search_overlay, draw_spotify_login_prompt,
    draw_spotify_login_wait, draw_startup, first_item, flatten_discography, flatten_results,
    last_item, next_item, prev_item, restore_terminal, setup_terminal, AppState, BrowserTab, HistoryPanelState,
    ProgressTrack, SearchEntry, SearchFocus, SearchPanelState, SearchStatus,
    SpotifyLike, SpotifyLoginScreenState, StartupProgressState, StartupScreenState, HEADER_ART_ROWS, N_BANDS,
};

const SEEK_STEP: Duration = Duration::from_secs(5);

pub struct PlaybackContext<'a> {
    pub cmd_rx: &'a Receiver<KeyCommand>,
    pub media: Option<MediaSessionHandle>,
}

pub fn browse_history(ctx: PlaybackContext) -> Result<()> {
    run_terminal_session(|terminal, title_state, picker| {
        browse_history_session(terminal, title_state, &ctx, picker, BrowserTab::Picks)
    })
}

pub fn play_file(url: &str, ctx: PlaybackContext) -> Result<()> {
    let url = plugin::canonical_target(url);
    run_terminal_session(|terminal, title_state, picker| {
        // A dead end (unresolvable target, failed download) backs out to the
        // history browser rather than to the shell — the modals offer
        // "[esc] back", and on this entry point there is no browser to
        // return to yet, so open one.
        match play_file_session(terminal, title_state, url, &ctx, picker)? {
            SessionOutcome::Quit => Ok(()),
            SessionOutcome::BackToHistory => {
                browse_history_session(terminal, title_state, &ctx, picker, BrowserTab::History)
            }
        }
    })
}

fn run_terminal_session<F>(session: F) -> Result<()>
where
    F: FnOnce(
        &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
        &mut TitleState,
        Option<&Picker>,
    ) -> Result<()>,
{
    #[cfg(unix)]
    reattach_stdin_to_tty()?;

    let (mut terminal, picker) = setup_terminal()?;
    let mut title_state = TitleState::new();

    // Wrap color_eyre's panic hook so the terminal is restored before the
    // panic message is printed.
    let orig_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), DisableMouseCapture, LeaveAlternateScreen);
        orig_hook(info);
    }));

    let result = session(&mut terminal, &mut title_state, picker.as_ref());

    let _ = title_state.reset();
    restore_terminal(&mut terminal)?;
    result
}

fn browse_history_session(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    title_state: &mut TitleState,
    ctx: &PlaybackContext,
    picker: Option<&Picker>,
    initial_tab: BrowserTab,
) -> Result<()> {
    let mut startup = StartupScreenState {
        status: "opening your history...".to_string(),
        quip: startup_quip().to_string(),
        frame_count: 0,
        progress: None,
        sync_warning: None,
    };
    title_state.set(browser_window_title(initial_tab).to_string())?;
    terminal.draw(|frame| draw_startup(frame, &startup))?;

    let (storage, sync_warning) = Storage::open_and_migrate()?;
    let storage = storage.shared();
    startup.sync_warning = sync_warning.clone();
    let mut panel = HistoryPanelState::fresh();
    refresh_history_panel(&mut panel, &storage)?;
    let mut search: Option<SearchPanelState> = None;
    let picks = picks::all();
    let mut picks_selected = 0;
    let mut tab = initial_tab;
    let draw_tab = |frame: &mut ratatui::Frame,
                    tab: BrowserTab,
                    picks_selected: usize,
                    panel: &HistoryPanelState| match tab {
        BrowserTab::Picks => {
            draw_picks_browser(frame, picks, picks_selected, sync_warning.as_ref())
        }
        BrowserTab::History => draw_history_browser(frame, panel, sync_warning.as_ref()),
    };

    loop {
        startup.frame_count += 1;
        title_state.set(browser_window_title(tab).to_string())?;
        terminal.draw(|frame| {
            draw_tab(frame, tab, picks_selected, &panel);
            if let Some(search_panel) = &search {
                draw_search_overlay(frame, search_panel);
            }
        })?;

        if event::poll(Duration::from_millis(30))? {
            if let Event::Key(key) = event::read()? {
                // While the search overlay is open it captures every key;
                // nothing reaches history navigation (hence the `continue`).
                if search.is_some() {
                    let cmd = handle_search_key_event(key, search.as_ref().expect("checked"));
                    match cmd {
                        KeyCommand::Quit => {
                            push_replica_best_effort(&storage);
                            return Ok(());
                        }
                        KeyCommand::SearchClose => search = None,
                        KeyCommand::SearchChar(c) => {
                            search.as_mut().expect("checked").input.push(c);
                        }
                        KeyCommand::SearchBackspace => {
                            search.as_mut().expect("checked").input.pop();
                        }
                        KeyCommand::SearchSubmit => {
                            let search_panel = search.as_mut().expect("checked");
                            if !search_panel.input.trim().is_empty() {
                                search_panel.status = SearchStatus::Searching;
                                terminal.draw(|frame| {
                                    draw_tab(frame, tab, picks_selected, &panel);
                                    draw_search_overlay(frame, search_panel);
                                })?;
                                execute_search(search_panel);
                            }
                        }
                        KeyCommand::SearchNext => {
                            let search_panel = search.as_mut().expect("checked");
                            search_panel.selected =
                                next_item(&search_panel.entries, search_panel.selected);
                            search_panel.pending_g = false;
                        }
                        KeyCommand::SearchPrev => {
                            let search_panel = search.as_mut().expect("checked");
                            search_panel.selected =
                                prev_item(&search_panel.entries, search_panel.selected);
                            search_panel.pending_g = false;
                        }
                        KeyCommand::SearchG => {
                            let search_panel = search.as_mut().expect("checked");
                            if search_panel.pending_g {
                                if let Some(first) = first_item(&search_panel.entries) {
                                    search_panel.selected = first;
                                }
                                search_panel.pending_g = false;
                            } else {
                                search_panel.pending_g = true;
                            }
                        }
                        KeyCommand::SearchBottom => {
                            let search_panel = search.as_mut().expect("checked");
                            if let Some(last) = last_item(&search_panel.entries) {
                                search_panel.selected = last;
                            }
                            search_panel.pending_g = false;
                        }
                        KeyCommand::SearchOpen => {
                            let search_panel = search.as_mut().expect("checked");
                            search_panel.focus = SearchFocus::Query;
                            search_panel.pending_g = false;
                        }
                        KeyCommand::SearchPlay => {
                            let selected_item = {
                                let search_panel = search.as_ref().expect("checked");
                                match search_panel.entries.get(search_panel.selected) {
                                    Some(SearchEntry::Item(item)) => Some(item.clone()),
                                    _ => None,
                                }
                            };
                            let target = match selected_item {
                                Some(item) if crate::spotify::is_artist_uri(&item.uri) => {
                                    let search_panel = search.as_mut().expect("checked");
                                    search_panel.pending_artist = Some(item);
                                    search_panel.status = SearchStatus::Searching;
                                    terminal.draw(|frame| {
                                        draw_tab(frame, tab, picks_selected, &panel);
                                        draw_search_overlay(frame, search_panel);
                                    })?;
                                    execute_search(search_panel);
                                    None
                                }
                                Some(item) => Some(item.uri),
                                None => None,
                            };
                            if let Some(target) = target {
                                search = None;
                                match play_file_session(
                                    terminal,
                                    title_state,
                                    &target,
                                    ctx,
                                    picker,
                                )? {
                                    SessionOutcome::Quit => {
                                        push_replica_best_effort(&storage);
                                        return Ok(());
                                    }
                                    SessionOutcome::BackToHistory => {
                                        refresh_history_panel(&mut panel, &storage)?;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                let command = match tab {
                    BrowserTab::Picks => handle_picks_key_event(key),
                    BrowserTab::History => handle_history_browser_key_event(key, &panel),
                };
                match command {
                    KeyCommand::SwitchTab => {
                        tab = match tab {
                            BrowserTab::Picks => BrowserTab::History,
                            BrowserTab::History => BrowserTab::Picks,
                        };
                    }
                    KeyCommand::SearchOpen => {
                        search = Some(SearchPanelState::new());
                    }
                    KeyCommand::Quit => {
                        push_replica_best_effort(&storage);
                        return Ok(());
                    }
                    KeyCommand::HistoryNext => {
                        let (selected, len) = match tab {
                            BrowserTab::Picks => (&mut picks_selected, picks.len()),
                            BrowserTab::History => (&mut panel.selected, panel.rows.len()),
                        };
                        if *selected + 1 < len {
                            *selected += 1;
                        }
                    }
                    KeyCommand::HistoryPrev => {
                        let selected = match tab {
                            BrowserTab::Picks => &mut picks_selected,
                            BrowserTab::History => &mut panel.selected,
                        };
                        *selected = selected.saturating_sub(1);
                    }
                    KeyCommand::HistorySortNext => {
                        panel.sort_field = panel.sort_field.next();
                        refresh_history_panel(&mut panel, &storage)?;
                    }
                    KeyCommand::HistorySortPrev => {
                        panel.sort_field = panel.sort_field.previous();
                        refresh_history_panel(&mut panel, &storage)?;
                    }
                    KeyCommand::HistoryReverse => {
                        panel.descending = !panel.descending;
                        refresh_history_panel(&mut panel, &storage)?;
                    }
                    KeyCommand::HistoryToggleCached => panel.toggle_cached_only(),
                    KeyCommand::HistoryToggleFavorite => {
                        if let Some(row) = panel.rows.get(panel.selected) {
                            storage.lock().unwrap().toggle_favorite(&row.track_key)?;
                            refresh_history_panel(&mut panel, &storage)?;
                        }
                    }
                    KeyCommand::HistoryDelete => {
                        if !panel.rows.is_empty() {
                            panel.pending_delete = true;
                        }
                    }
                    KeyCommand::HistoryDeleteConfirm => {
                        if let Some(row) = panel.rows.get(panel.selected) {
                            let replay_target = row.replay_target.clone();
                            storage
                                .lock()
                                .unwrap()
                                .delete_by_replay_target(&replay_target)?;
                        }
                        panel.pending_delete = false;
                        refresh_history_panel(&mut panel, &storage)?;
                    }
                    KeyCommand::HistoryDeleteCancel => {
                        panel.pending_delete = false;
                    }
                    KeyCommand::HistoryReplay => {
                        let target = match tab {
                            BrowserTab::Picks => {
                                picks.get(picks_selected).map(|pick| pick.url.clone())
                            }
                            BrowserTab::History => panel
                                .rows
                                .get(panel.selected)
                                .map(|row| row.replay_target.clone()),
                        };
                        if let Some(target) = target {
                            match play_file_session(terminal, title_state, &target, ctx, picker)? {
                                SessionOutcome::Quit => {
                                    push_replica_best_effort(&storage);
                                    return Ok(());
                                }
                                SessionOutcome::BackToHistory => {
                                    refresh_history_panel(&mut panel, &storage)?;
                                }
                            }
                        }
                    }
                    KeyCommand::None
                    | KeyCommand::TogglePause
                    | KeyCommand::NextTrack
                    | KeyCommand::PreviousTrack
                    | KeyCommand::SeekForward
                    | KeyCommand::SeekBackward
                    | KeyCommand::ToggleFullscreen
                    | KeyCommand::ToggleFavorite
                    | KeyCommand::ToggleLoopCurrent
                    | KeyCommand::PlayAlbum
                    | KeyCommand::PlayRadio
                    | KeyCommand::VolumeUp
                    | KeyCommand::VolumeDown
                    | KeyCommand::ToggleHistory
                    | KeyCommand::SearchChar(_)
                    | KeyCommand::SearchBackspace
                    | KeyCommand::SearchSubmit
                    | KeyCommand::SearchNext
                    | KeyCommand::SearchPrev
                    | KeyCommand::SearchG
                    | KeyCommand::SearchBottom
                    | KeyCommand::SearchClose
                    | KeyCommand::SearchPlay => {}
                }
            }
        }
    }
}

/// Path to the bundled fallback album cover, used for any track with no
/// artwork — local files (no embedded art) and remote sources whose extractor
/// exposes no thumbnail (e.g. HypeM: yt-dlp can play it but its extractor
/// returns no `thumbnail` field). The PNG is embedded in the binary and
/// materialized into the cache on first use, so a Homebrew-installed binary
/// needs no external asset. Best-effort: `None` if it can't be written.
fn fallback_cover() -> Option<std::path::PathBuf> {
    const COVER: &[u8] = include_bytes!("../assets/local-cover.png");
    let path = plugin::cache_dir_path().ok()?.join("local-cover.png");
    // Compare, not just exists(): a cover cached by an older release is replaced.
    if std::fs::read(&path).ok().as_deref() != Some(COVER) {
        std::fs::write(&path, COVER).ok()?;
    }
    Some(path)
}

fn play_file_session(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    title_state: &mut TitleState,
    initial_url: &str,
    ctx: &PlaybackContext,
    picker: Option<&Picker>,
) -> Result<SessionOutcome> {
    let mut current_url = initial_url.to_string();
    let mut startup = StartupScreenState {
        status: "opening your history...".to_string(),
        quip: startup_quip().to_string(),
        frame_count: 0,
        progress: Some(StartupProgressState {
            label: "opening local history".to_string(),
            progress: None,
        }),
        sync_warning: None,
    };
    title_state.set("looper — booting".to_string())?;
    terminal.draw(|frame| draw_startup(frame, &startup))?;
    let (storage, sync_warning) = Storage::open_and_migrate()?;
    let storage = storage.shared();
    startup.sync_warning = sync_warning.clone();

    loop {
        let resolved =
            match resolve_url_with_startup(terminal, title_state, &mut startup, &current_url)? {
                ResolveStartupOutcome::Resolved(resolved) => resolved,
                ResolveStartupOutcome::Quit => {
                    push_replica_best_effort(&storage);
                    return Ok(SessionOutcome::Quit);
                }
                ResolveStartupOutcome::Failed(message) => {
                    handle_unresolvable_replay(
                        terminal,
                        title_state,
                        &storage,
                        &current_url,
                        &message,
                    )?;
                    push_replica_best_effort(&storage);
                    return Ok(SessionOutcome::BackToHistory);
                }
                ResolveStartupOutcome::SpotifyLoginRequired(message) => {
                    match handle_spotify_login(terminal, title_state, &message)? {
                        // Login succeeded: re-resolve the same URL against the
                        // fresh session and play what originally failed.
                        LoginOutcome::Retry => continue,
                        LoginOutcome::Back => {
                            push_replica_best_effort(&storage);
                            return Ok(SessionOutcome::BackToHistory);
                        }
                        LoginOutcome::Quit => {
                            push_replica_best_effort(&storage);
                            return Ok(SessionOutcome::Quit);
                        }
                    }
                }
            };

        let next = match resolved {
            None => play_tracks(
                terminal,
                title_state,
                storage.clone(),
                None,
                vec![TrackInfo {
                    title: extract_filename(&current_url),
                    duration_secs: None,
                    playback: PlaybackInput::file(&current_url),
                    source_url: None,
                    pending_download: None,
                    service: None,
                    // Local files have no embedded art; use the bundled fallback
                    // cover so the macOS Now Playing widget is never blank.
                    thumbnail_path: fallback_cover(),
                    is_live: false,
                    collection: None,
                    artist: None,
                    album: None,
                    album_uri: None,
                }],
                false,
                ctx,
                sync_warning.as_ref(),
                picker,
            )?,
            Some(tracks) => {
                let is_playlist = tracks.len() > 1;
                play_tracks(
                    terminal,
                    title_state,
                    storage.clone(),
                    Some(current_url.as_str()),
                    tracks,
                    is_playlist,
                    ctx,
                    sync_warning.as_ref(),
                    picker,
                )?
            }
        };

        match next {
            TracksOutcome::Replay(replay_target) => current_url = replay_target,
            TracksOutcome::BackToHistory => {
                push_replica_best_effort(&storage);
                return Ok(SessionOutcome::BackToHistory);
            }
            TracksOutcome::Quit => {
                push_replica_best_effort(&storage);
                return Ok(SessionOutcome::Quit);
            }
        }
    }
}

/// Why a `play_file_session` returned, so its caller knows whether to quit the
/// app or fall back to the history browser (e.g. after a dead replay target).
enum SessionOutcome {
    Quit,
    BackToHistory,
}

enum ResolveStartupOutcome {
    Resolved(Option<Vec<TrackInfo>>),
    Quit,
    /// The remote resolver reported the URL is unplayable (private, removed,
    /// region-locked, expired live stream). Recoverable: surface it in the TUI
    /// instead of crashing the whole app.
    Failed(String),
    /// Resolve failed because the Spotify login is dead; offer re-login.
    SpotifyLoginRequired(String),
}

/// Why the resolver thread failed, classified before the error is flattened
/// to a string so the auth case can offer re-login.
enum ResolveFailure {
    /// The Spotify login is missing/expired/revoked; payload is the detail.
    AuthRequired(String),
    Other(String),
}

/// Shows a non-fatal modal when a history entry can't be resolved, and lets the
/// Modal for a failed audio download. Unlike `handle_unresolvable_replay`
/// this stays open until the user picks one of the offered keys — there are
/// five distinct outcomes here, so dismissing on "any key" would be a trap.
/// `[d]` prunes the history row and then backs out like `[esc]`.
fn handle_download_failure(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    title_state: &mut TitleState,
    storage: &SharedStorage,
    track: &TrackInfo,
    message: &str,
    is_playlist: bool,
) -> Result<DownloadFailureChoice> {
    let title = truncate_title(&track.title, 60);
    let detail = if message.is_empty() {
        "The download failed. It may be a transient error — try again.".to_string()
    } else {
        truncate_title(message, 62)
    };
    let in_history = match &track.source_url {
        Some(url) => storage
            .lock()
            .unwrap()
            .title_for_replay_target(url)?
            .is_some(),
        None => false,
    };
    title_state.set("looper — download failed".to_string())?;

    loop {
        terminal.draw(|frame| {
            draw_download_error(frame, &title, &detail, is_playlist, in_history)
        })?;
        if event::poll(Duration::from_millis(30))? {
            if let Event::Key(key) = event::read()? {
                let Some(choice) = download_failure_choice(key, is_playlist, in_history) else {
                    continue;
                };
                if choice == DownloadFailureChoice::DeleteRow {
                    if let Some(replay_target) = &track.source_url {
                        storage
                            .lock()
                            .unwrap()
                            .delete_by_replay_target(replay_target)?;
                    }
                }
                return Ok(choice);
            }
        }
    }
}

/// user prune the dead row with `d`. Returns once the user dismisses it.
fn handle_unresolvable_replay(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    title_state: &mut TitleState,
    storage: &SharedStorage,
    replay_target: &str,
    message: &str,
) -> Result<()> {
    let history_title = storage
        .lock()
        .unwrap()
        .title_for_replay_target(replay_target)?;
    let in_history = history_title.is_some();
    let title = truncate_title(&unavailable_title(history_title, replay_target), 60);
    let detail = if message.is_empty() {
        "This track may be private, removed, or region-locked.".to_string()
    } else {
        truncate_title(message, 62)
    };
    title_state.set("looper — track unavailable".to_string())?;

    loop {
        terminal.draw(|frame| draw_replay_error(frame, &title, &detail, in_history))?;
        if event::poll(Duration::from_millis(30))? {
            if let Event::Key(key) = event::read()? {
                match key.code {
                    KeyCode::Char('d') | KeyCode::Char('D') if in_history => {
                        storage
                            .lock()
                            .unwrap()
                            .delete_by_replay_target(replay_target)?;
                        return Ok(());
                    }
                    _ => return Ok(()),
                }
            }
        }
    }
}

/// Names an unplayable target: a pick that was never played has no history
/// title, but its shipped one still beats a raw URL.
fn unavailable_title(history_title: Option<String>, target: &str) -> String {
    history_title
        .or_else(|| picks::title_for_url(target).map(str::to_string))
        .unwrap_or_else(|| target.to_string())
}

enum LoginOutcome {
    Retry,
    Back,
    Quit,
}

enum LoginScreenOutcome {
    LoggedIn,
    Cancelled,
    Failed(String),
    Quit,
}

/// The "Spotify login needed" modal: `enter` runs the browser OAuth flow,
/// any other key returns to the history browser, `q`/Ctrl-C quits. A failed
/// attempt loops back here with the failure as the detail line.
fn handle_spotify_login(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    title_state: &mut TitleState,
    detail: &str,
) -> Result<LoginOutcome> {
    let mut detail = truncate_title(detail, 62);
    title_state.set("looper — Spotify login needed".to_string())?;
    loop {
        terminal.draw(|frame| draw_spotify_login_prompt(frame, &detail))?;
        if event::poll(Duration::from_millis(30))? {
            if let Event::Key(key) = event::read()? {
                match (key.code, key.modifiers) {
                    (KeyCode::Enter, _) => {
                        match run_spotify_login_screen(terminal, title_state)? {
                            LoginScreenOutcome::LoggedIn => return Ok(LoginOutcome::Retry),
                            LoginScreenOutcome::Cancelled => {
                                title_state.set("looper — Spotify login needed".to_string())?;
                            }
                            LoginScreenOutcome::Failed(message) => {
                                detail = truncate_title(&message, 62);
                                title_state.set("looper — Spotify login needed".to_string())?;
                            }
                            LoginScreenOutcome::Quit => return Ok(LoginOutcome::Quit),
                        }
                    }
                    (KeyCode::Char('q'), _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                        return Ok(LoginOutcome::Quit)
                    }
                    _ => return Ok(LoginOutcome::Back),
                }
            }
        }
    }
}

/// Drive one OAuth login attempt: a background thread does the work, this
/// loop animates the waiting screen and polls its phase channel (the same
/// pattern as the resolver thread in `resolve_url_with_startup`). Esc cancels
/// — the flag makes the listener thread exit and free port 8898.
fn run_spotify_login_screen(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    title_state: &mut TitleState,
) -> Result<LoginScreenOutcome> {
    let handle = spotify::start_login();
    let mut screen = SpotifyLoginScreenState {
        phase_label: "starting Spotify login...".to_string(),
        auth_url: None,
        frame_count: 0,
    };
    title_state.set("looper — Spotify login".to_string())?;
    loop {
        screen.frame_count += 1;
        terminal.draw(|frame| draw_spotify_login_wait(frame, &screen))?;

        match handle.phases.try_recv() {
            Ok(spotify::LoginPhase::WaitingForBrowser { auth_url }) => {
                screen.phase_label = "finish logging in to Spotify in your browser...".to_string();
                screen.auth_url = Some(auth_url);
            }
            Ok(spotify::LoginPhase::Connecting) => {
                screen.phase_label = "connecting to Spotify...".to_string();
                screen.auth_url = None;
            }
            Ok(spotify::LoginPhase::Done(Ok(_username))) => {
                return Ok(LoginScreenOutcome::LoggedIn)
            }
            Ok(spotify::LoginPhase::Done(Err(message))) => {
                return Ok(LoginScreenOutcome::Failed(message))
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                return Ok(LoginScreenOutcome::Failed(
                    "Spotify login stopped unexpectedly".to_string(),
                ))
            }
        }

        if event::poll(Duration::from_millis(30))? {
            if let Event::Key(key) = event::read()? {
                match (key.code, key.modifiers) {
                    (KeyCode::Esc, _) => {
                        handle.cancel();
                        return Ok(LoginScreenOutcome::Cancelled);
                    }
                    (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                        handle.cancel();
                        return Ok(LoginScreenOutcome::Quit);
                    }
                    _ => {}
                }
            }
        }
    }
}

fn resolve_url_with_startup(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    title_state: &mut TitleState,
    startup: &mut StartupScreenState,
    current_url: &str,
) -> Result<ResolveStartupOutcome> {
    let (sender, receiver) = mpsc::channel();
    let url = current_url.to_string();
    thread::spawn(move || {
        let result =
            plugin::resolve_url(&url).map_err(|err| match crate::spotify::auth_error(&err) {
                Some(detail) => ResolveFailure::AuthRequired(detail),
                None => ResolveFailure::Other(err.to_string()),
            });
        let _ = sender.send(result);
    });

    loop {
        startup.frame_count += 1;
        startup.status = format!("looking up `{}`...", truncate_title(current_url, 72));
        startup.progress = Some(StartupProgressState {
            label: "resolving source".to_string(),
            progress: None,
        });
        title_state.set("looper — loading song".to_string())?;
        terminal.draw(|frame| draw_startup(frame, startup))?;

        match receiver.try_recv() {
            Ok(Ok(resolved)) => {
                startup.progress = None;
                return Ok(ResolveStartupOutcome::Resolved(resolved));
            }
            Ok(Err(ResolveFailure::AuthRequired(detail))) => {
                return Ok(ResolveStartupOutcome::SpotifyLoginRequired(detail))
            }
            Ok(Err(ResolveFailure::Other(message))) => {
                return Ok(ResolveStartupOutcome::Failed(message))
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                return Err(color_eyre::eyre::eyre!(
                    "remote resolver stopped before returning a result"
                ));
            }
        }

        if event::poll(Duration::from_millis(30))? {
            if let Event::Key(key) = event::read()? {
                match (key.code, key.modifiers) {
                    (KeyCode::Char('q'), _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                        return Ok(ResolveStartupOutcome::Quit);
                    }
                    _ => {}
                }
            }
        }
    }
}

enum LoopAction {
    Quit,
    NextTrack,
    PreviousTrack,
    /// The armed track finished: re-play it as a solo loop instead of
    /// advancing the playlist.
    LoopCurrentTrack,
    ReplayTarget(String),
    /// A recoverable failure (today: a failed audio download) that the user
    /// chose to back out of. Abandons playback without quitting the app.
    BackToHistory,
}

/// Why `play_tracks` returned. Replaces an earlier `Option<String>` that
/// conflated "user quit" with "abandoned this track" — a distinction the
/// download-failure modal needs in order to fall back to the history browser.
enum TracksOutcome {
    Quit,
    BackToHistory,
    Replay(String),
}

/// Outcome of preparing a track's audio for playback. `Failed` exists so a
/// download error is a value the caller can act on rather than an `Err` that
/// unwinds the whole app.
enum TrackPrep {
    Ready,
    Quit,
    Failed(String),
}

/// What the download-failure modal does with a keypress. Split out from the
/// event loop so the key map is testable without a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DownloadFailureChoice {
    Retry,
    SkipTrack,
    BackToHistory,
    DeleteRow,
    Quit,
}

/// `None` means the key is unhandled and the modal stays open. `is_playlist`
/// gates `[n]`, which has no meaning for a single track; `in_history` gates
/// `[d]`, which has nothing to remove for an unplayed pick.
fn download_failure_choice(
    key: KeyEvent,
    is_playlist: bool,
    in_history: bool,
) -> Option<DownloadFailureChoice> {
    match (key.code, key.modifiers) {
        (KeyCode::Char('c'), KeyModifiers::CONTROL) => Some(DownloadFailureChoice::Quit),
        (KeyCode::Char('r') | KeyCode::Char('R'), _) => Some(DownloadFailureChoice::Retry),
        (KeyCode::Char('n') | KeyCode::Char('N'), _) if is_playlist => {
            Some(DownloadFailureChoice::SkipTrack)
        }
        (KeyCode::Char('d') | KeyCode::Char('D'), _) if in_history => {
            Some(DownloadFailureChoice::DeleteRow)
        }
        (KeyCode::Char('q') | KeyCode::Char('Q'), _) => Some(DownloadFailureChoice::Quit),
        (KeyCode::Esc, _) => Some(DownloadFailureChoice::BackToHistory),
        _ => None,
    }
}

struct TitleState {
    last_title: Option<String>,
}

impl TitleState {
    fn new() -> Self {
        Self { last_title: None }
    }

    fn set(&mut self, title: String) -> Result<()> {
        if self.last_title.as_deref() == Some(title.as_str()) {
            return Ok(());
        }

        write_terminal_title(&title)?;
        self.last_title = Some(title);
        Ok(())
    }

    fn reset(&mut self) -> Result<()> {
        self.set("looper".to_string())
    }
}

fn run_loop(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    state: &mut AppState,
    player: &AudioPlayer,
    track: &TrackInfo,
    storage: SharedStorage,
    title_state: &mut TitleState,
    ctx: &PlaybackContext,
) -> Result<LoopAction> {
    // Frame rate control: only render when needed
    // Target 30 FPS while playing.
    const RENDER_FPS: u64 = 30;
    // The paused screensaver's slowest sinusoid cycles every ~13s, so a few
    // frames per second is indistinguishable to the eye and keeps idle CPU low.
    const RENDER_FPS_PAUSED: u64 = 4;
    let render_interval_playing = Duration::from_millis(1000 / RENDER_FPS);
    let render_interval_paused = Duration::from_millis(1000 / RENDER_FPS_PAUSED);
    let mut last_render = Instant::now();
    let mut needs_render: bool;

    loop {
        // Update visualizer data (but don't render yet)
        if !state.paused {
            update_visualizer(state, player);
        }
        // Always render when playing or paused (wave screensaver needs frame_count to advance)
        needs_render = true;

        let render_interval = if state.paused {
            render_interval_paused
        } else {
            render_interval_playing
        };

        // Check if enough time passed for next frame
        let time_since_render = last_render.elapsed();
        if time_since_render < render_interval {
            // Too soon to render, check for events with shorter timeout
            needs_render = false;
        }

        if event::poll(Duration::from_millis(30))? {
            match event::read()? {
                Event::Key(key) => {
                    let cmd = handle_key_event(key, state);
                    if let Some(action) = dispatch_command(
                        cmd,
                        state,
                        player,
                        track,
                        &storage,
                        &mut needs_render,
                        ctx.media.as_ref(),
                    )? {
                        return Ok(action);
                    }
                }
                Event::Mouse(mouse) => {
                    handle_mouse_event(
                        mouse,
                        state,
                        player,
                        &mut needs_render,
                        ctx.media.as_ref(),
                    )?;
                }
                _ => {}
            }
        }

        while let Ok(cmd) = ctx.cmd_rx.try_recv() {
            if let Some(action) = dispatch_command(
                cmd,
                state,
                player,
                track,
                &storage,
                &mut needs_render,
                ctx.media.as_ref(),
            )? {
                return Ok(action);
            }
        }

        if let SpotifyLike::Saving(result) = &state.spotify_like {
            match result.try_recv() {
                Ok(true) => state.spotify_like = SpotifyLike::Saved,
                Ok(false) | Err(mpsc::TryRecvError::Disconnected) => {
                    state.spotify_like = SpotifyLike::Failed
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }

        // A submitted search: draw the "searching…" frame, then block on the
        // Web API call (~300ms; audio is unaffected — rodio owns its thread).
        if state
            .search_panel
            .as_ref()
            .is_some_and(|p| matches!(p.status, SearchStatus::Searching))
        {
            state.frame_count += 1;
            terminal.draw(|f| draw(f, state))?;
            if let Some(panel) = state.search_panel.as_mut() {
                execute_search(panel);
            }
            needs_render = true;
        }

        if !state.paused {
            if state.is_playlist && !state.solo_loop {
                if player.sink.empty() {
                    return Ok(if state.loop_armed {
                        LoopAction::LoopCurrentTrack
                    } else {
                        LoopAction::NextTrack
                    });
                }
            } else if player.try_refill_loop()? {
                state.loop_count += 1;
                state.loop_start = Instant::now();
                needs_render = true;
            } else if let Some(dur) = state.duration {
                // Fallback for non-file repeating sources (e.g. SoundCloud
                // stream-first) which still go through `repeat_infinite()`:
                // the sink never empties so we estimate loop boundaries from
                // wall-clock elapsed vs. known duration.
                if state.elapsed() >= dur {
                    state.loop_count += 1;
                    state.loop_start = Instant::now();
                }
            }
        }

        // Only render when needed (state changed or enough time passed)
        if needs_render && last_render.elapsed() >= render_interval {
            state.frame_count += 1;
            title_state.set(format_playback_title(
                state.frame_count,
                &state.filename,
                state.paused,
            ))?;
            terminal.draw(|f| draw(f, state))?;
            last_render = Instant::now();
        }
    }
}

/// One volume keypress moves ~2 dB. Loudness perception is logarithmic, so
/// multiplicative steps feel even across the range where fixed linear steps
/// would jump near zero and stall near full volume.
const VOLUME_STEP: f32 = 1.258_925; // 10^(2/20)
/// Floor of -40 dB instead of 0.0: the quietest setting stays audible, so a
/// forgotten low volume looks like "very quiet" rather than "broken".
const MIN_VOLUME: f32 = 0.01;
const MAX_VOLUME: f32 = 1.0;

/// How quickly a second `s` must follow the first to mean "like on Spotify".
const DOUBLE_PRESS: Duration = Duration::from_millis(400);

fn is_double_press(last: Option<Instant>, now: Instant) -> bool {
    last.is_some_and(|last| now.duration_since(last) <= DOUBLE_PRESS)
}

/// Save the track to Liked Songs off-thread so a slow network (or a session
/// reconnect) can't freeze the TUI. `run_loop` polls for the result.
fn like_on_spotify(state: &mut AppState, track_uri: String) {
    if matches!(state.spotify_like, SpotifyLike::Saving(_)) {
        return;
    }
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(crate::spotify::like_track(&track_uri).is_ok());
    });
    state.spotify_like = SpotifyLike::Saving(rx);
}

fn volume_up(volume: f32) -> f32 {
    (volume * VOLUME_STEP).clamp(MIN_VOLUME, MAX_VOLUME)
}

fn volume_down(volume: f32) -> f32 {
    (volume / VOLUME_STEP).clamp(MIN_VOLUME, MAX_VOLUME)
}

fn dispatch_command(
    cmd: KeyCommand,
    state: &mut AppState,
    player: &AudioPlayer,
    track: &TrackInfo,
    storage: &SharedStorage,
    needs_render: &mut bool,
    media: Option<&MediaSessionHandle>,
) -> Result<Option<LoopAction>> {
    match cmd {
        KeyCommand::Quit => Ok(Some(LoopAction::Quit)),
        KeyCommand::TogglePause => {
            if state.paused {
                state.loop_start = Instant::now() - state.pause_elapsed;
                player.resume();
            } else {
                state.pause_elapsed = state.loop_start.elapsed();
                player.pause();
            }
            state.paused = !state.paused;
            if let Some(media) = media {
                media.set_playback(state.paused, state.elapsed());
            }
            *needs_render = true;
            Ok(None)
        }
        KeyCommand::NextTrack => {
            if state.is_playlist {
                player.skip();
                Ok(Some(LoopAction::NextTrack))
            } else {
                Ok(None)
            }
        }
        KeyCommand::PreviousTrack => {
            if state.is_playlist {
                player.skip();
                Ok(Some(LoopAction::PreviousTrack))
            } else {
                Ok(None)
            }
        }
        KeyCommand::SeekForward => {
            seek_track(state, player, SeekDirection::Forward, media)?;
            *needs_render = true;
            Ok(None)
        }
        KeyCommand::SeekBackward => {
            seek_track(state, player, SeekDirection::Backward, media)?;
            *needs_render = true;
            Ok(None)
        }
        KeyCommand::ToggleFullscreen => {
            state.fullscreen = !state.fullscreen;
            *needs_render = true;
            Ok(None)
        }
        KeyCommand::ToggleFavorite => {
            let spotify_uri = track
                .source_url
                .clone()
                .filter(|uri| uri.starts_with("spotify:track:"));
            let now = Instant::now();
            let double = is_double_press(state.last_favorite_press, now);
            state.last_favorite_press = if double { None } else { Some(now) };
            if let (true, Some(uri)) = (double, spotify_uri) {
                like_on_spotify(state, uri);
                *needs_render = true;
                // The first press already flipped the local star. Leave it on;
                // only fall through if that press turned an existing one off.
                if state.is_favorite {
                    return Ok(None);
                }
            }
            if let Ok(record) = track_record(track) {
                let favorite = {
                    let storage = storage.lock().unwrap();
                    // The current track may have no history row: playlist
                    // tracks never get one, and the user can delete the row
                    // mid-play. Starring is a deliberate act — materialize the
                    // row so there's one to flip instead of erroring out.
                    storage.ensure_track_row(&record)?;
                    storage.toggle_favorite(&record.track_key)?
                };
                state.is_favorite = favorite;
                if let Some(panel) = state.history_panel.as_mut() {
                    refresh_history_panel(panel, storage)?;
                }
            }
            *needs_render = true;
            Ok(None)
        }
        KeyCommand::ToggleLoopCurrent => {
            if state.is_playlist && !state.solo_loop {
                state.loop_armed = !state.loop_armed;
                state.loop_anim_start = if state.loop_armed {
                    Some(state.frame_count)
                } else {
                    None
                };
                *needs_render = true;
            }
            Ok(None)
        }
        // Spotify-only; both are inert for tracks that have no such target.
        KeyCommand::PlayAlbum => Ok(track.album_uri.clone().map(LoopAction::ReplayTarget)),
        KeyCommand::PlayRadio => Ok(track
            .source_url
            .as_deref()
            .and_then(crate::spotify::radio_target)
            .map(LoopAction::ReplayTarget)),
        KeyCommand::VolumeUp | KeyCommand::VolumeDown => {
            state.volume = if matches!(cmd, KeyCommand::VolumeUp) {
                volume_up(state.volume)
            } else {
                volume_down(state.volume)
            };
            player.sink.set_volume(state.volume);
            // Best-effort persistence; a failed write only means the next
            // launch starts from the previous volume.
            let _ = write_volume_config(state.volume);
            *needs_render = true;
            Ok(None)
        }
        KeyCommand::ToggleHistory => {
            toggle_history_panel(state, storage)?;
            *needs_render = true;
            Ok(None)
        }
        KeyCommand::HistoryNext => {
            if let Some(panel) = state.history_panel.as_mut() {
                if panel.selected + 1 < panel.rows.len() {
                    panel.selected += 1;
                    *needs_render = true;
                }
            }
            Ok(None)
        }
        KeyCommand::HistoryPrev => {
            if let Some(panel) = state.history_panel.as_mut() {
                panel.selected = panel.selected.saturating_sub(1);
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::HistorySortNext => {
            if let Some(panel) = state.history_panel.as_mut() {
                panel.sort_field = panel.sort_field.next();
                refresh_history_panel(panel, storage)?;
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::HistorySortPrev => {
            if let Some(panel) = state.history_panel.as_mut() {
                panel.sort_field = panel.sort_field.previous();
                refresh_history_panel(panel, storage)?;
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::HistoryReverse => {
            if let Some(panel) = state.history_panel.as_mut() {
                panel.descending = !panel.descending;
                refresh_history_panel(panel, storage)?;
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::HistoryToggleCached => {
            if let Some(panel) = state.history_panel.as_mut() {
                panel.toggle_cached_only();
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::HistoryReplay => {
            if let Some(panel) = &state.history_panel {
                if let Some(row) = panel.rows.get(panel.selected) {
                    return Ok(Some(LoopAction::ReplayTarget(row.replay_target.clone())));
                }
            }
            Ok(None)
        }
        KeyCommand::HistoryToggleFavorite => {
            if let Some(panel) = state.history_panel.as_mut() {
                if let Some(row) = panel.rows.get(panel.selected) {
                    let selected_key = row.track_key.clone();
                    storage.lock().unwrap().toggle_favorite(&selected_key)?;
                    refresh_history_panel(panel, storage)?;
                    if let Ok(record) = track_record(track) {
                        if record.track_key == selected_key {
                            state.is_favorite =
                                storage.lock().unwrap().favorite_for(&record.track_key)?;
                        }
                    }
                }
            }
            *needs_render = true;
            Ok(None)
        }
        KeyCommand::HistoryDelete => {
            if let Some(panel) = state.history_panel.as_mut() {
                if !panel.rows.is_empty() {
                    panel.pending_delete = true;
                    *needs_render = true;
                }
            }
            Ok(None)
        }
        KeyCommand::HistoryDeleteConfirm => {
            if let Some(panel) = state.history_panel.as_mut() {
                if let Some(row) = panel.rows.get(panel.selected) {
                    let replay_target = row.replay_target.clone();
                    storage
                        .lock()
                        .unwrap()
                        .delete_by_replay_target(&replay_target)?;
                }
                panel.pending_delete = false;
                refresh_history_panel(panel, storage)?;
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::HistoryDeleteCancel => {
            if let Some(panel) = state.history_panel.as_mut() {
                panel.pending_delete = false;
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::SearchOpen => {
            match state.search_panel.as_mut() {
                // `/` while in results focus: back to editing the query.
                Some(panel) => {
                    panel.focus = SearchFocus::Query;
                    panel.pending_g = false;
                }
                None => state.search_panel = Some(SearchPanelState::new()),
            }
            *needs_render = true;
            Ok(None)
        }
        KeyCommand::SearchClose => {
            state.search_panel = None;
            *needs_render = true;
            Ok(None)
        }
        KeyCommand::SearchChar(c) => {
            if let Some(panel) = state.search_panel.as_mut() {
                panel.input.push(c);
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::SearchBackspace => {
            if let Some(panel) = state.search_panel.as_mut() {
                panel.input.pop();
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::SearchSubmit => {
            if let Some(panel) = state.search_panel.as_mut() {
                if !panel.input.trim().is_empty() {
                    // Render the "searching…" frame first; run_loop executes
                    // the blocking search on its next iteration.
                    panel.status = SearchStatus::Searching;
                    *needs_render = true;
                }
            }
            Ok(None)
        }
        KeyCommand::SearchNext => {
            if let Some(panel) = state.search_panel.as_mut() {
                panel.selected = next_item(&panel.entries, panel.selected);
                panel.pending_g = false;
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::SearchPrev => {
            if let Some(panel) = state.search_panel.as_mut() {
                panel.selected = prev_item(&panel.entries, panel.selected);
                panel.pending_g = false;
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::SearchG => {
            if let Some(panel) = state.search_panel.as_mut() {
                if panel.pending_g {
                    if let Some(first) = first_item(&panel.entries) {
                        panel.selected = first;
                    }
                    panel.pending_g = false;
                    *needs_render = true;
                } else {
                    panel.pending_g = true;
                }
            }
            Ok(None)
        }
        KeyCommand::SearchBottom => {
            if let Some(panel) = state.search_panel.as_mut() {
                if let Some(last) = last_item(&panel.entries) {
                    panel.selected = last;
                }
                panel.pending_g = false;
                *needs_render = true;
            }
            Ok(None)
        }
        KeyCommand::SearchPlay => {
            if let Some(panel) = state.search_panel.as_mut() {
                if let Some(SearchEntry::Item(item)) = panel.entries.get(panel.selected) {
                    if crate::spotify::is_artist_uri(&item.uri) {
                        // Not playable — swap the results for the artist's
                        // discography via the "searching…" rail in run_loop.
                        panel.pending_artist = Some(item.clone());
                        panel.status = SearchStatus::Searching;
                        *needs_render = true;
                        return Ok(None);
                    }
                    return Ok(Some(LoopAction::ReplayTarget(item.uri.clone())));
                }
            }
            Ok(None)
        }
        // Tabs exist only on the landing browser.
        KeyCommand::None | KeyCommand::SwitchTab => Ok(None),
    }
}

#[derive(Clone, Copy)]
enum SeekDirection {
    Backward,
    Forward,
}

fn seek_track(
    state: &mut AppState,
    player: &AudioPlayer,
    direction: SeekDirection,
    media: Option<&MediaSessionHandle>,
) -> Result<()> {
    let target = seek_target(state.elapsed(), direction, state.duration);
    if !player.seek_to(target)? {
        return Ok(());
    }

    set_elapsed(state, target);
    if let Some(media) = media {
        media.set_playback(state.paused, state.elapsed());
    }
    Ok(())
}

fn seek_target(
    current: Duration,
    direction: SeekDirection,
    duration: Option<Duration>,
) -> Duration {
    let target = match direction {
        SeekDirection::Backward => current.saturating_sub(SEEK_STEP),
        SeekDirection::Forward => current + SEEK_STEP,
    };

    match duration {
        Some(duration) => target.min(duration),
        None => target,
    }
}

fn set_elapsed(state: &mut AppState, elapsed: Duration) {
    if state.paused {
        state.pause_elapsed = elapsed;
    } else {
        state.loop_start = Instant::now() - elapsed;
    }
}

/// Scrub the progress bar with the mouse. Pressing or dragging only moves a
/// preview knob (no audio work); the single, expensive `seek_to` is deferred
/// until release. `skip_duration` decodes from the start of the file, so doing
/// it per drag event floods and stalls the decoder — releasing once does not.
fn handle_mouse_event(
    mouse: MouseEvent,
    state: &mut AppState,
    player: &AudioPlayer,
    needs_render: &mut bool,
    media: Option<&MediaSessionHandle>,
) -> Result<()> {
    let Some(duration) = state.duration else {
        return Ok(());
    };

    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            let Some(track) = state.progress_track else {
                return Ok(());
            };
            if mouse.row >= track.top
                && mouse.row <= track.bottom
                && mouse.column >= track.track_x
                && mouse.column < track.track_x + track.track_width
            {
                state.scrub_preview = Some(seek_target_for_column(mouse.column, track, duration));
                *needs_render = true;
            }
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            // Only follow drags that began on the bar. Clamp the column so
            // dragging past either end pins the preview to start/end.
            if state.scrub_preview.is_some() {
                if let Some(track) = state.progress_track {
                    let max_col = track.track_x + track.track_width.saturating_sub(1);
                    let col = mouse.column.clamp(track.track_x, max_col);
                    state.scrub_preview = Some(seek_target_for_column(col, track, duration));
                    *needs_render = true;
                }
            }
        }
        MouseEventKind::Up(MouseButton::Left) => {
            if let Some(target) = state.scrub_preview.take() {
                if player.seek_to(target)? {
                    set_elapsed(state, target);
                    if let Some(media) = media {
                        media.set_playback(state.paused, state.elapsed());
                    }
                }
                *needs_render = true;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Map a click column to a playback position. The leftmost track column is the
/// start of the track and the rightmost is the end.
fn seek_target_for_column(column: u16, track: ProgressTrack, duration: Duration) -> Duration {
    let offset = column.saturating_sub(track.track_x);
    let span = track.track_width.saturating_sub(1).max(1);
    let ratio = (offset.min(span) as f64 / span as f64).clamp(0.0, 1.0);
    duration.mul_f64(ratio)
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum KeyCommand {
    None,
    Quit,
    TogglePause,
    NextTrack,
    PreviousTrack,
    SeekForward,
    SeekBackward,
    ToggleFullscreen,
    ToggleFavorite,
    ToggleLoopCurrent,
    PlayAlbum,
    PlayRadio,
    VolumeUp,
    VolumeDown,
    ToggleHistory,
    SwitchTab,
    HistoryNext,
    HistoryPrev,
    HistorySortNext,
    HistorySortPrev,
    HistoryReverse,
    HistoryToggleCached,
    HistoryReplay,
    HistoryToggleFavorite,
    HistoryDelete,
    HistoryDeleteConfirm,
    HistoryDeleteCancel,
    SearchOpen,
    SearchChar(char),
    SearchBackspace,
    SearchSubmit,
    SearchNext,
    SearchPrev,
    SearchG,
    SearchBottom,
    SearchClose,
    SearchPlay,
}

fn handle_key_event(key: KeyEvent, state: &AppState) -> KeyCommand {
    if let Some(panel) = &state.search_panel {
        return handle_search_key_event(key, panel);
    }
    if let Some(panel) = &state.history_panel {
        if panel.pending_delete {
            return match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => KeyCommand::HistoryDeleteConfirm,
                _ => KeyCommand::HistoryDeleteCancel,
            };
        }
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) | (KeyCode::Char('p'), _) => KeyCommand::ToggleHistory,
            (KeyCode::Char('j'), _) => KeyCommand::HistoryNext,
            (KeyCode::Char('k'), _) => KeyCommand::HistoryPrev,
            (KeyCode::Char('l'), _) => KeyCommand::HistorySortNext,
            (KeyCode::Char('h'), _) => KeyCommand::HistorySortPrev,
            (KeyCode::Char('r'), _) => KeyCommand::HistoryReverse,
            (KeyCode::Char('s'), _) => KeyCommand::HistoryToggleFavorite,
            (KeyCode::Char('d'), _) if !panel.rows.is_empty() => KeyCommand::HistoryDelete,
            (KeyCode::Char('/'), _) => KeyCommand::SearchOpen,
            (KeyCode::Enter, _) => KeyCommand::HistoryReplay,
            (KeyCode::Char('q'), _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                KeyCommand::Quit
            }
            // After the Ctrl-C arm on purpose — both are `Char('c')`.
            (KeyCode::Char('c'), _) => KeyCommand::HistoryToggleCached,
            _ => KeyCommand::None,
        }
    } else {
        match (key.code, key.modifiers) {
            (KeyCode::Char('q'), _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                KeyCommand::Quit
            }
            (KeyCode::Char(' '), _) => KeyCommand::TogglePause,
            (KeyCode::Char('n'), _) => KeyCommand::NextTrack,
            (KeyCode::Char('b'), _) => KeyCommand::PreviousTrack,
            (KeyCode::Right, _) => KeyCommand::SeekForward,
            (KeyCode::Left, _) => KeyCommand::SeekBackward,
            (KeyCode::Char('f'), _) => KeyCommand::ToggleFullscreen,
            (KeyCode::Char('s'), _) => KeyCommand::ToggleFavorite,
            (KeyCode::Char('l'), _) => KeyCommand::ToggleLoopCurrent,
            (KeyCode::Char('a'), _) => KeyCommand::PlayAlbum,
            (KeyCode::Char('r'), _) => KeyCommand::PlayRadio,
            (KeyCode::Char('-'), _) => KeyCommand::VolumeDown,
            (KeyCode::Char('='), _) | (KeyCode::Char('+'), _) => KeyCommand::VolumeUp,
            (KeyCode::Char('/'), _) => KeyCommand::SearchOpen,
            (KeyCode::Char('p'), modifiers) if modifiers.contains(KeyModifiers::SUPER) => {
                KeyCommand::ToggleHistory
            }
            (KeyCode::Char('p'), _) => KeyCommand::ToggleHistory,
            _ => KeyCommand::None,
        }
    }
}

fn browser_window_title(tab: BrowserTab) -> &'static str {
    match tab {
        BrowserTab::Picks => "looper — editor's picks",
        BrowserTab::History => "looper — playlist history",
    }
}

/// Picks are a fixed list, so History's sort, star, delete and cache keys do
/// nothing here.
fn handle_picks_key_event(key: KeyEvent) -> KeyCommand {
    match (key.code, key.modifiers) {
        (KeyCode::Char('j'), _) => KeyCommand::HistoryNext,
        (KeyCode::Char('k'), _) => KeyCommand::HistoryPrev,
        (KeyCode::Char('/'), _) => KeyCommand::SearchOpen,
        (KeyCode::Enter, _) => KeyCommand::HistoryReplay,
        (KeyCode::Tab, _) => KeyCommand::SwitchTab,
        (KeyCode::Char('q'), _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => KeyCommand::Quit,
        _ => KeyCommand::None,
    }
}

fn handle_history_browser_key_event(key: KeyEvent, panel: &HistoryPanelState) -> KeyCommand {
    if panel.pending_delete {
        return match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => KeyCommand::HistoryDeleteConfirm,
            _ => KeyCommand::HistoryDeleteCancel,
        };
    }
    match (key.code, key.modifiers) {
        (KeyCode::Char('j'), _) => KeyCommand::HistoryNext,
        (KeyCode::Char('k'), _) => KeyCommand::HistoryPrev,
        (KeyCode::Char('l'), _) => KeyCommand::HistorySortNext,
        (KeyCode::Char('h'), _) => KeyCommand::HistorySortPrev,
        (KeyCode::Char('r'), _) => KeyCommand::HistoryReverse,
        (KeyCode::Char('s'), _) if !panel.rows.is_empty() => KeyCommand::HistoryToggleFavorite,
        (KeyCode::Char('d'), _) if !panel.rows.is_empty() => KeyCommand::HistoryDelete,
        (KeyCode::Char('/'), _) => KeyCommand::SearchOpen,
        (KeyCode::Tab, _) => KeyCommand::SwitchTab,
        (KeyCode::Enter, _) if !panel.rows.is_empty() => KeyCommand::HistoryReplay,
        (KeyCode::Char('q'), _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => KeyCommand::Quit,
        // After the Ctrl-C arm on purpose — both are `Char('c')`.
        (KeyCode::Char('c'), _) => KeyCommand::HistoryToggleCached,
        _ => KeyCommand::None,
    }
}

/// Key routing while the search overlay is open. The overlay captures all
/// keys (so `q` can be typed and `j` never leaks to history navigation);
/// only Ctrl-C still quits.
pub(crate) fn handle_search_key_event(key: KeyEvent, panel: &SearchPanelState) -> KeyCommand {
    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        return KeyCommand::Quit;
    }
    match panel.focus {
        SearchFocus::Query => match key.code {
            KeyCode::Enter => KeyCommand::SearchSubmit,
            KeyCode::Esc => KeyCommand::SearchClose,
            KeyCode::Backspace => KeyCommand::SearchBackspace,
            KeyCode::Char(c) => KeyCommand::SearchChar(c),
            _ => KeyCommand::None,
        },
        SearchFocus::Results => match key.code {
            KeyCode::Char('j') | KeyCode::Down => KeyCommand::SearchNext,
            KeyCode::Char('k') | KeyCode::Up => KeyCommand::SearchPrev,
            KeyCode::Char('g') => KeyCommand::SearchG,
            KeyCode::Char('G') => KeyCommand::SearchBottom,
            KeyCode::Char('/') => KeyCommand::SearchOpen,
            KeyCode::Enter => KeyCommand::SearchPlay,
            KeyCode::Esc => KeyCommand::SearchClose,
            _ => KeyCommand::None,
        },
    }
}

/// Run the blocking search — or, when an artist row was entered, the blocking
/// discography fetch — and load the entries into the panel. Called after the
/// "searching…" frame has been drawn.
pub(crate) fn execute_search(panel: &mut SearchPanelState) {
    let (entries, empty_message) = match panel.pending_artist.take() {
        Some(artist) => (
            crate::spotify::artist_albums(&artist.uri).map(flatten_discography),
            format!("no releases for \"{}\"", artist.title),
        ),
        None => (
            crate::spotify::search(&panel.input).map(flatten_results),
            format!("no results for \"{}\"", panel.input),
        ),
    };
    match entries {
        Ok(entries) => {
            panel.entries = entries;
            match first_item(&panel.entries) {
                Some(first) => {
                    panel.selected = first;
                    panel.focus = SearchFocus::Results;
                    panel.status = SearchStatus::Idle;
                }
                None => {
                    panel.status = SearchStatus::Error(empty_message);
                    panel.focus = SearchFocus::Query;
                }
            }
        }
        Err(error) => {
            panel.status = SearchStatus::Error(error.to_string());
            panel.focus = SearchFocus::Query;
        }
    }
    panel.pending_g = false;
}

fn toggle_history_panel(state: &mut AppState, storage: &SharedStorage) -> Result<()> {
    if state.history_panel.is_some() {
        state.history_panel = None;
        return Ok(());
    }

    let mut panel = HistoryPanelState::fresh();
    refresh_history_panel(&mut panel, storage)?;
    state.history_panel = Some(panel);
    Ok(())
}

fn refresh_history_panel(panel: &mut HistoryPanelState, storage: &SharedStorage) -> Result<()> {
    let rows = storage
        .lock()
        .unwrap()
        .list_history(panel.sort_field, panel.descending)?;
    // Re-reads the cache too, so a track that just finished downloading picks
    // up its ● without a restart.
    panel.set_rows(rows);
    Ok(())
}

fn persist_played_time(
    storage: &SharedStorage,
    track_key: &str,
    played_seconds: i64,
) -> Result<()> {
    storage
        .lock()
        .unwrap()
        .record_playback_time(track_key, played_seconds)?;
    Ok(())
}

fn played_seconds(state: &AppState) -> i64 {
    if state.is_playlist && !state.solo_loop {
        return state.elapsed().as_secs() as i64;
    }

    match state.duration {
        Some(duration) if duration.as_secs() > 0 => {
            let completed_loops = state.loop_count.saturating_sub(1);
            (completed_loops * duration.as_secs() + state.elapsed().as_secs()) as i64
        }
        _ => state.elapsed().as_secs() as i64,
    }
}

/// Reads the latest samples from the audio tap, runs FFT via spectrum-analyzer,
/// maps to N_BANDS logarithmically-spaced frequency bands, and applies
/// asymmetric smoothing (fast attack, slow decay) for visual stability.
fn update_visualizer(state: &mut AppState, player: &AudioPlayer) {
    use spectrum_analyzer::windows::hann_window;
    use spectrum_analyzer::{samples_fft_to_spectrum, FrequencyLimit};

    const FFT_LEN: usize = 2048;

    // Grab the most recent samples. We need FFT_LEN mono samples, which means
    // FFT_LEN * channels raw (interleaved) samples from the ring buffer.
    let needed = FFT_LEN * player.channels as usize;
    let raw: Vec<f32> = {
        let buf = player.sample_buf.lock().unwrap();
        if buf.len() < needed {
            return; // not enough data yet (first few frames)
        }
        let start = buf.len() - needed;
        buf.iter().skip(start).cloned().collect()
    };

    // Down-mix interleaved stereo → mono by averaging channel pairs
    let mono: Vec<f32> = if player.channels == 2 {
        raw.chunks_exact(2).map(|c| (c[0] + c[1]) * 0.5).collect()
    } else {
        raw
    };

    let windowed = hann_window(&mono[..FFT_LEN]);
    let spectrum = match samples_fft_to_spectrum(
        &windowed,
        player.sample_rate,
        FrequencyLimit::Range(20.0, 20_000.0),
        None,
    ) {
        Ok(s) => s,
        Err(_) => return,
    };

    // Map spectrum bins into N_BANDS logarithmically-spaced bands (20 Hz – 20 kHz)
    for i in 0..N_BANDS {
        let f_lo = 20.0_f32 * (1000.0_f32).powf(i as f32 / N_BANDS as f32);
        let f_hi = 20.0_f32 * (1000.0_f32).powf((i + 1) as f32 / N_BANDS as f32);

        let vals: Vec<f32> = spectrum
            .data()
            .iter()
            .filter(|(f, _)| f.val() >= f_lo && f.val() < f_hi)
            .map(|(_, v)| v.val())
            .collect();

        // Use max of bins — more sensitive than mean for sparse low-freq bands
        let raw_mag = if vals.is_empty() {
            0.0
        } else {
            vals.iter().cloned().fold(0.0_f32, f32::max)
        };

        // Per-band AGC: track each band's historical peak with a slow decay.
        // Normalizing against it ensures every band uses its full visual range.
        state.band_peak[i] = (state.band_peak[i] * 0.998).max(raw_mag).max(0.02);
        let normalized = raw_mag / state.band_peak[i];

        // Asymmetric smoothing: fast attack, faster decay than before for snappier response
        state.bands[i] = if normalized > state.prev_bands[i] {
            0.6 * normalized + 0.4 * state.prev_bands[i]
        } else {
            0.35 * normalized + 0.65 * state.prev_bands[i]
        };
        state.prev_bands[i] = state.bands[i];
    }
}

#[cfg(unix)]
fn reattach_stdin_to_tty() -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        let path = std::ffi::CString::new("/dev/tty").unwrap();
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY) };
        if fd < 0 {
            color_eyre::eyre::bail!(
                "looper requires a terminal; stdin is not a TTY and /dev/tty could not be opened"
            );
        }
        unsafe {
            libc::dup2(fd, libc::STDIN_FILENO);
            libc::close(fd);
        }
    }
    Ok(())
}

fn extract_filename(url: &str) -> String {
    Path::new(url)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(url)
        .to_string()
}

fn play_tracks(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    title_state: &mut TitleState,
    storage: SharedStorage,
    source_url: Option<&str>,
    tracks: Vec<TrackInfo>,
    is_playlist: bool,
    ctx: &PlaybackContext,
    sync_warning: Option<&SyncWarning>,
    picker: Option<&Picker>,
) -> Result<TracksOutcome> {
    if is_playlist {
        // The collection itself is history too: record the playlist/album row
        // at launch, keyed by the URL the user asked for so `enter` replays it.
        if let Some(url) = source_url {
            let record = collection_record(url, &tracks);
            storage.lock().unwrap().record_play(&record)?;
        }
        loop_playlist(
            terminal,
            source_url,
            tracks,
            storage,
            title_state,
            ctx,
            sync_warning,
            picker,
        )
    } else {
        match play_single_track(
            terminal,
            tracks[0].clone(),
            1,
            1,
            false,
            false,
            None,
            storage,
            title_state,
            ctx,
            sync_warning,
            picker,
        )? {
            LoopAction::Quit => Ok(TracksOutcome::Quit),
            LoopAction::NextTrack | LoopAction::PreviousTrack | LoopAction::LoopCurrentTrack => {
                Ok(TracksOutcome::Quit)
            }
            LoopAction::ReplayTarget(target) => Ok(TracksOutcome::Replay(target)),
            LoopAction::BackToHistory => Ok(TracksOutcome::BackToHistory),
        }
    }
}

fn loop_playlist(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    source_url: Option<&str>,
    initial_tracks: Vec<TrackInfo>,
    storage: SharedStorage,
    title_state: &mut TitleState,
    ctx: &PlaybackContext,
    sync_warning: Option<&SyncWarning>,
    picker: Option<&Picker>,
) -> Result<TracksOutcome> {
    let mut tracks = initial_tracks;
    loop {
        let shared_tracks = Arc::new(Mutex::new(tracks));
        let prefetch_worker = PrefetchWorker::spawn(Arc::clone(&shared_tracks));
        let mut prefetched = HashSet::new();
        let total_tracks = shared_tracks.lock().unwrap().len();

        let mut idx: usize = 0;
        let mut solo_loop = false;
        while idx < total_tracks {
            prefetch_worker.enqueue(idx, &mut prefetched);
            prefetch_worker.enqueue(idx + 1, &mut prefetched);

            let track = {
                let tracks = shared_tracks.lock().unwrap();
                tracks[idx].clone()
            };

            match play_single_track(
                terminal,
                track,
                idx + 1,
                total_tracks,
                true,
                solo_loop,
                if solo_loop { None } else { source_url },
                storage.clone(),
                title_state,
                ctx,
                sync_warning,
                picker,
            )? {
                LoopAction::Quit => return Ok(TracksOutcome::Quit),
                LoopAction::BackToHistory => return Ok(TracksOutcome::BackToHistory),
                LoopAction::NextTrack => {
                    idx += 1;
                    solo_loop = false;
                }
                LoopAction::PreviousTrack => {
                    idx = idx.saturating_sub(1);
                    solo_loop = false;
                }
                // `l` detour: same index, next pass plays it as a solo loop.
                LoopAction::LoopCurrentTrack => solo_loop = true,
                LoopAction::ReplayTarget(target) => return Ok(TracksOutcome::Replay(target)),
            }
        }

        if let Some(url) = source_url {
            tracks =
                plugin::resolve_url(url)?.unwrap_or_else(|| shared_tracks.lock().unwrap().clone());
        } else {
            tracks = shared_tracks.lock().unwrap().clone();
        }
    }
}

fn load_cover(path: Option<&Path>) -> Option<image::DynamicImage> {
    image::ImageReader::open(path?).ok()?.decode().ok()
}

/// Turn a decoded cover (see `load_cover`) into a ratatui-image stateful protocol,
/// plus the terminal-column width it will occupy at [`HEADER_ART_ROWS`] tall.
/// Returns None if any step fails — the renderer treats that as "no image."
///
/// The width is derived from the source aspect ratio and the terminal's
/// cell pixel size: at a fixed cell height, `cols = rows · (cell_h/cell_w) ·
/// (img_w/img_h)`. Sizing the art column to this lets the header metadata sit
/// flush against the cover regardless of square vs. 16:9 art.
fn decode_thumbnail(
    picker: Option<&Picker>,
    dyn_img: Option<image::DynamicImage>,
) -> Option<(ratatui_image::protocol::StatefulProtocol, u16)> {
    let picker = picker?;
    let dyn_img = dyn_img?;
    let aspect = if dyn_img.height() > 0 {
        dyn_img.width() as f32 / dyn_img.height() as f32
    } else {
        1.0
    };
    let (cell_w, cell_h) = picker.font_size();
    let cols = (HEADER_ART_ROWS as f32 * (cell_h as f32 / cell_w as f32) * aspect)
        .round()
        .clamp(1.0, 40.0) as u16;
    Some((picker.new_resize_protocol(dyn_img), cols))
}

/// The visualizer palette on screen when the last track ended, so the next
/// track's colors fade in from it instead of snapping from the default.
static SHOWN_PALETTE: Mutex<Option<Palette>> = Mutex::new(None);

fn play_single_track(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    mut track: TrackInfo,
    track_index: usize,
    total_tracks: usize,
    is_playlist: bool,
    // A playlist track re-played as a solo loop after `l`: loops forever like
    // a single track, but `n`/`b` still return to the playlist.
    solo_loop: bool,
    // History key of the playlist/album this track plays inside, so its
    // listening time accrues to the collection row. None when solo-looping —
    // deliberately singled-out listening belongs to the track alone.
    collection_key: Option<&str>,
    storage: SharedStorage,
    title_state: &mut TitleState,
    ctx: &PlaybackContext,
    sync_warning: Option<&SyncWarning>,
    picker: Option<&Picker>,
) -> Result<LoopAction> {
    loop {
        match prepare_track_for_playback(
            terminal,
            &mut track,
            track_index,
            total_tracks,
            is_playlist,
            title_state,
            sync_warning,
        )? {
            TrackPrep::Ready => break,
            TrackPrep::Quit => return Ok(LoopAction::Quit),
            // A failed download is recoverable: let the user retry, skip, or
            // back out instead of unwinding the whole app.
            TrackPrep::Failed(message) => {
                match handle_download_failure(
                    terminal,
                    title_state,
                    &storage,
                    &track,
                    &message,
                    is_playlist,
                )? {
                    DownloadFailureChoice::Retry => continue,
                    DownloadFailureChoice::SkipTrack => return Ok(LoopAction::NextTrack),
                    DownloadFailureChoice::DeleteRow | DownloadFailureChoice::BackToHistory => {
                        return Ok(LoopAction::BackToHistory)
                    }
                    DownloadFailureChoice::Quit => return Ok(LoopAction::Quit),
                }
            }
        }
    }

    render_track_startup(
        terminal,
        title_state,
        &track,
        track_index,
        total_tracks,
        is_playlist,
        LoadingPhase::Finalizing,
        None,
        0,
        sync_warning,
    )?;
    let loops_forever = (!is_playlist || solo_loop) && !track.is_live;
    let player = AudioPlayer::new(track.playback.clone(), loops_forever)?;
    // Each track gets a fresh player, so re-apply the user's volume here or it
    // would snap back to full on every track change.
    let volume = read_volume_config().unwrap_or(MAX_VOLUME);
    player.sink.set_volume(volume);
    wait_for_player_ready(
        terminal,
        title_state,
        &track,
        track_index,
        total_tracks,
        is_playlist,
        &player,
        sync_warning,
    )?;
    let record = track_record(&track)?;
    // Passive playlist listening records only the collection row (written at
    // launch); a track earns its own row when played as itself — a plain
    // single track or an `l`-looped detour.
    let records_track_row = !is_playlist || solo_loop;
    if records_track_row {
        let storage = storage.lock().unwrap();
        storage.record_play(&record)?;
    }
    let is_favorite = storage.lock().unwrap().favorite_for(&record.track_key)?;

    // Only tracks that end up with no artwork at all (a service page with no
    // image, a failed thumbnail fetch) fall back to the bundled cover, so the
    // header art box renders consistently rather than collapsing to the
    // compact layout. Real service art always wins.
    if track.thumbnail_path.is_none() {
        track.thumbnail_path = fallback_cover();
    }

    let cover = load_cover(track.thumbnail_path.as_deref());
    let palette = cover
        .as_ref()
        .and_then(Palette::from_image)
        .unwrap_or_default();
    let shown_palette = SHOWN_PALETTE.lock().unwrap().unwrap_or(palette);
    let (thumbnail, thumbnail_cols) = match decode_thumbnail(picker, cover) {
        Some((protocol, cols)) => (Some(protocol), cols),
        None => (None, 0),
    };

    let mut state = AppState {
        filename: track.title.clone(),
        service: track.service.clone(),
        is_favorite,
        duration: player
            .duration
            .or_else(|| track.duration_secs.map(Duration::from_secs_f64)),
        paused: false,
        loop_count: 1,
        track_index,
        total_tracks,
        is_playlist,
        collection: track.collection.clone(),
        artist: track.artist.clone(),
        album: track.album.clone(),
        loop_start: Instant::now(),
        pause_elapsed: Duration::default(),
        bands: vec![0.0; N_BANDS],
        prev_bands: vec![0.0; N_BANDS],
        band_peak: vec![0.02; N_BANDS],
        fullscreen: false,
        frame_count: 0,
        cache_status: None,
        history_panel: None,
        search_panel: None,
        sync_warning: sync_warning.cloned(),
        thumbnail,
        thumbnail_cols,
        is_live: track.is_live,
        progress_track: None,
        scrub_preview: None,
        loop_armed: false,
        last_favorite_press: None,
        spotify_like: SpotifyLike::Idle,
        solo_loop,
        loop_anim_start: None,
        volume,
        palette_from: shown_palette,
        palette_to: palette,
        palette_fade_start: Instant::now(),
    };

    if let Some(media) = &ctx.media {
        media.set_metadata(&track);
        media.set_playback(false, Duration::default());
    }

    let result = run_loop(
        terminal,
        &mut state,
        &player,
        &track,
        storage.clone(),
        title_state,
        ctx,
    )?;
    *SHOWN_PALETTE.lock().unwrap() = Some(state.palette());
    let seconds = played_seconds(&state);
    if records_track_row {
        if let Err(err) = persist_played_time(&storage, &record.track_key, seconds) {
            eprintln!("looper: warning — could not record final play time on quit: {err}");
        }
    }
    if let Some(collection_key) = collection_key {
        if let Err(err) = persist_played_time(&storage, collection_key, seconds) {
            eprintln!("looper: warning — could not record collection play time: {err}");
        }
    }
    Ok(result)
}

/// Pushes the local DB to the configured replica (e.g. iCloud Drive). Best
/// effort: any failure is logged and swallowed so quit can't fail.
fn push_replica_best_effort(storage: &SharedStorage) {
    let storage = storage.lock().unwrap();
    if let Err(err) = storage.push_replica() {
        eprintln!("looper: warning — could not replicate history on quit: {err}");
    }
}

struct PrefetchWorker {
    tracks: Arc<Mutex<Vec<TrackInfo>>>,
    sender: SyncSender<PrefetchTask>,
}

#[derive(Clone)]
struct PrefetchTask {
    idx: usize,
    title: String,
    source_url: String,
}

impl PrefetchWorker {
    fn spawn(tracks: Arc<Mutex<Vec<TrackInfo>>>) -> Self {
        let (sender, receiver) = mpsc::sync_channel(2);
        thread::spawn({
            let tracks = Arc::clone(&tracks);
            move || prefetch_worker_loop(tracks, receiver)
        });
        Self { tracks, sender }
    }

    fn enqueue(&self, idx: usize, prefetched: &mut HashSet<usize>) {
        if prefetched.contains(&idx) {
            return;
        }

        let task = {
            let tracks = self.tracks.lock().unwrap();
            if idx >= tracks.len() {
                return;
            }
            let track = tracks[idx].clone();
            // Spotify streams in-process via librespot, and local files are
            // already on disk — neither is prefetchable. Only remote
            // download-backed tracks go through the prefetcher.
            if matches!(track.playback, PlaybackInput::Spotify { .. })
                || (track.pending_download.is_none()
                    && matches!(track.playback, PlaybackInput::File(_)))
            {
                return;
            }
            let Some(source_url) = track
                .pending_download
                .as_ref()
                .map(|pending| pending.source_url.clone())
                .or(track.source_url.clone())
            else {
                return;
            };
            PrefetchTask {
                idx,
                title: track.title,
                source_url,
            }
        };

        match self.sender.try_send(task) {
            Ok(()) => {
                prefetched.insert(idx);
            }
            Err(TrySendError::Full(task)) => {
                eprintln!("Prefetch queue is full; skipping '{}' for now.", task.title);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

fn prefetch_worker_loop(tracks: Arc<Mutex<Vec<TrackInfo>>>, receiver: Receiver<PrefetchTask>) {
    let Ok(cache_dir) = plugin::cache_dir_path() else {
        eprintln!("Prefetch disabled: failed to resolve looper cache directory.");
        return;
    };

    while let Ok(task) = receiver.recv() {
        eprintln!("Prefetching: {}...", task.title);
        match ytdlp::download_track(&task.source_url, &cache_dir) {
            Ok(local_path) => {
                if let Ok(mut tracks) = tracks.lock() {
                    if let Some(track) = tracks.get_mut(task.idx) {
                        cache::record_in(
                            &cache_dir,
                            &task.source_url,
                            &local_path,
                            &task.title,
                            track.service.as_deref().unwrap_or("Online"),
                        );
                        track.playback = PlaybackInput::file(local_path);
                        track.pending_download = None;
                        eprintln!("Cached: {}", track.title);
                    }
                }
            }
            Err(err) => {
                eprintln!("Prefetch failed for '{}': {}", task.title, err);
            }
        }
    }
}

fn prepare_track_for_playback(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    track: &mut TrackInfo,
    track_index: usize,
    total_tracks: usize,
    is_playlist: bool,
    title_state: &mut TitleState,
    sync_warning: Option<&SyncWarning>,
) -> Result<TrackPrep> {
    if let PlaybackInput::File(path) = &track.playback {
        if path.exists() {
            // Audio is already cached. Backfill the thumbnail if it's missing
            // and we have a remote source URL — covers the case where the mp3
            // was downloaded before --write-thumbnail was added to the audio
            // download command.
            if track.thumbnail_path.is_none() {
                if let (Some(stem), Some(source_url)) = (
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .map(str::to_string),
                    track.source_url.clone(),
                ) {
                    if let Ok(cache_dir) = plugin::cache_dir_path() {
                        let _ = ytdlp::download_thumbnail_only(&source_url, &cache_dir);
                        track.thumbnail_path = ytdlp::thumbnail_for(&cache_dir, &stem);
                    }
                }
            }
            track.pending_download = None;
            return Ok(TrackPrep::Ready);
        }
    }

    // Stream-first tracks (SoundCloud/HypeM) are never downloaded, so the
    // cached-file backfill above never runs and they'd have no artwork. Fetch
    // the thumbnail lazily for the current track only (not every track in a
    // playlist upfront). Spotify and YouTube-live already carry their art.
    if track.thumbnail_path.is_none()
        && matches!(
            track.playback,
            PlaybackInput::HttpStream { .. } | PlaybackInput::ProcessStdout { .. }
        )
    {
        if let Some(source_url) = track.source_url.clone() {
            if let Ok(cache_dir) = plugin::cache_dir_path() {
                // yt-dlp covers SoundCloud; HypeM's extractor has no thumbnail,
                // so fall back to scraping its page's og:image.
                track.thumbnail_path = ytdlp::fetch_thumbnail(&source_url, &cache_dir)
                    .or_else(|| hypem::fetch_thumbnail(&source_url, &cache_dir));
            }
        }
    }

    let Some(pending) = track.pending_download.clone() else {
        return Ok(TrackPrep::Ready);
    };
    let cache_dir = plugin::cache_dir_path()?;
    let (sender, receiver) = mpsc::channel();
    let source_url = pending.source_url.clone();
    let cache_dir_for_dl = cache_dir.clone();
    thread::spawn(move || {
        if let Err(err) = ytdlp::download_track_with_progress(
            &source_url,
            &cache_dir_for_dl,
            Some(sender.clone()),
        ) {
            let _ = sender.send(DownloadEvent::Error(err.to_string()));
        }
    });

    let mut frame_count = 0_u64;
    let mut phase = LoadingPhase::Resolving;
    let mut progress = None;

    loop {
        frame_count += 1;
        render_track_startup(
            terminal,
            title_state,
            track,
            track_index,
            total_tracks,
            is_playlist,
            phase.clone(),
            progress.clone(),
            frame_count,
            sync_warning,
        )?;

        while let Ok(event) = receiver.try_recv() {
            match event {
                DownloadEvent::Progress(next_progress) => {
                    progress = Some(next_progress);
                    phase = LoadingPhase::Downloading;
                }
                DownloadEvent::Finalizing => {
                    phase = LoadingPhase::Finalizing;
                }
                DownloadEvent::Ready(path) => {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        track.thumbnail_path = ytdlp::thumbnail_for(&cache_dir, stem);
                    }
                    cache::record_in(
                        &cache_dir,
                        &pending.source_url,
                        &path,
                        &track.title,
                        track.service.as_deref().unwrap_or("Online"),
                    );
                    track.playback = PlaybackInput::file(path);
                    track.pending_download = None;
                    return Ok(TrackPrep::Ready);
                }
                DownloadEvent::Error(message) => {
                    render_track_startup(
                        terminal,
                        title_state,
                        track,
                        track_index,
                        total_tracks,
                        is_playlist,
                        LoadingPhase::Error(message.clone()),
                        progress.clone(),
                        frame_count,
                        sync_warning,
                    )?;
                    thread::sleep(Duration::from_millis(900));
                    return Ok(TrackPrep::Failed(message));
                }
            }
        }

        if event::poll(Duration::from_millis(30))? {
            if let Event::Key(key) = event::read()? {
                match (key.code, key.modifiers) {
                    (KeyCode::Char('q'), _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                        return Ok(TrackPrep::Quit);
                    }
                    _ => {}
                }
            }
        }
    }
}

fn wait_for_player_ready(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    title_state: &mut TitleState,
    track: &TrackInfo,
    track_index: usize,
    total_tracks: usize,
    is_playlist: bool,
    player: &AudioPlayer,
    sync_warning: Option<&SyncWarning>,
) -> Result<()> {
    let start = Instant::now();
    let mut frame_count = 0_u64;

    loop {
        let buffered_samples = player.sample_buf.lock().unwrap().len();
        if buffered_samples > 0 || start.elapsed() >= Duration::from_millis(750) {
            return Ok(());
        }

        frame_count += 1;
        render_track_startup(
            terminal,
            title_state,
            track,
            track_index,
            total_tracks,
            is_playlist,
            LoadingPhase::Ready,
            None,
            frame_count,
            sync_warning,
        )?;
        thread::sleep(Duration::from_millis(30));
    }
}

fn render_track_startup(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    title_state: &mut TitleState,
    track: &TrackInfo,
    track_index: usize,
    total_tracks: usize,
    is_playlist: bool,
    phase: LoadingPhase,
    progress: Option<crate::download::DownloadProgress>,
    frame_count: u64,
    sync_warning: Option<&SyncWarning>,
) -> Result<()> {
    title_state.set(format_loading_title(frame_count, &track.title))?;
    let status = startup_status(track, track_index, total_tracks, is_playlist, &phase);
    let startup = StartupScreenState {
        status,
        quip: startup_quip().to_string(),
        frame_count,
        progress: Some(StartupProgressState {
            label: loading_phase_label(&phase).to_string(),
            progress,
        }),
        sync_warning: sync_warning.cloned(),
    };
    terminal.draw(|frame| draw_startup(frame, &startup))?;
    Ok(())
}

fn startup_status(
    track: &TrackInfo,
    track_index: usize,
    total_tracks: usize,
    is_playlist: bool,
    phase: &LoadingPhase,
) -> String {
    let position = if is_playlist {
        format!("track {track_index}/{total_tracks}")
    } else {
        "single track".to_string()
    };
    let service = track.service.as_deref().unwrap_or("Local");
    let title = truncate_title(&track.title, 48);

    match phase {
        LoadingPhase::Resolving => format!("{position} • {service} • sizing up `{title}`"),
        LoadingPhase::Downloading => format!("{position} • {service} • downloading `{title}`"),
        LoadingPhase::Finalizing => format!("{position} • {service} • polishing `{title}`"),
        LoadingPhase::Ready => format!("{position} • {service} • cueing `{title}`"),
        LoadingPhase::Error(message) => {
            format!("{position} • {service} • {}", truncate_title(message, 48))
        }
    }
}

fn loading_phase_label(phase: &LoadingPhase) -> &'static str {
    match phase {
        LoadingPhase::Resolving => "resolving source",
        LoadingPhase::Downloading => "downloading audio",
        LoadingPhase::Finalizing => "finalizing cache",
        LoadingPhase::Ready => "cueing playback",
        LoadingPhase::Error(_) => "download failed",
    }
}

fn format_playback_title(frame_count: u64, title: &str, paused: bool) -> String {
    let title = truncate_title(title, 48);
    if paused {
        format!("⏸ looper — {title}")
    } else {
        format!("{} looper — {title}", spinner_frame(frame_count))
    }
}

fn format_loading_title(frame_count: u64, title: &str) -> String {
    let title = truncate_title(title, 40);
    format!("{} looper — loading — {title}", spinner_frame(frame_count))
}

fn truncate_title(title: &str, max_chars: usize) -> String {
    let mut chars = title.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{truncated}…")
    } else {
        truncated
    }
}

fn spinner_frame(frame_count: u64) -> char {
    const FRAMES: [char; 4] = ['◐', '◓', '◑', '◒'];
    FRAMES[((frame_count / 6) as usize) % FRAMES.len()]
}

fn write_terminal_title(title: &str) -> Result<()> {
    let mut out = stdout();
    write!(out, "\x1b]0;{}\x07", title)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{HistoryRow, HistorySortField, RecordKind};

    fn base_state() -> AppState {
        AppState {
            filename: "song".into(),
            service: Some("YouTube".into()),
            is_favorite: false,
            duration: None,
            paused: false,
            loop_count: 1,
            track_index: 1,
            total_tracks: 1,
            is_playlist: false,
            collection: None,
            artist: None,
            album: None,
            loop_start: Instant::now(),
            pause_elapsed: Duration::default(),
            bands: vec![0.0; N_BANDS],
            prev_bands: vec![0.0; N_BANDS],
            band_peak: vec![0.02; N_BANDS],
            fullscreen: false,
            frame_count: 0,
            cache_status: None,
            history_panel: None,
            search_panel: None,
            sync_warning: None,
            thumbnail: None,
            thumbnail_cols: 0,
            is_live: false,
            progress_track: None,
            scrub_preview: None,
            loop_armed: false,
            last_favorite_press: None,
            spotify_like: SpotifyLike::Idle,
            solo_loop: false,
            loop_anim_start: None,
            volume: 1.0,
            palette_from: Palette::default(),
            palette_to: Palette::default(),
            palette_fade_start: Instant::now(),
        }
    }

    fn state_with_search() -> AppState {
        let mut state = base_state();
        state.search_panel = Some(SearchPanelState::new());
        state
    }

    #[test]
    fn l_toggles_loop_in_playback_mode() {
        let state = base_state();
        assert_eq!(
            handle_key_event(
                KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
                &state
            ),
            KeyCommand::ToggleLoopCurrent,
        );
    }

    #[test]
    fn second_s_only_counts_when_quick() {
        let first = Instant::now();
        assert!(!is_double_press(None, first));
        assert!(is_double_press(Some(first), first + Duration::from_millis(200)));
        assert!(!is_double_press(Some(first), first + Duration::from_millis(900)));
    }

    #[test]
    fn a_and_r_map_to_album_and_radio() {
        let mut state = base_state();
        let press = |c, state: &AppState| {
            handle_key_event(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), state)
        };
        assert_eq!(press('a', &state), KeyCommand::PlayAlbum);
        assert_eq!(press('r', &state), KeyCommand::PlayRadio);

        // `r` still reverses the sort while the history panel is open.
        state.history_panel = Some(HistoryPanelState::fresh());
        assert_eq!(press('r', &state), KeyCommand::HistoryReverse);
    }

    #[test]
    fn l_still_sorts_when_history_panel_is_open() {
        let mut state = base_state();
        state.history_panel = Some(HistoryPanelState::fresh());
        assert_eq!(
            handle_key_event(
                KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
                &state
            ),
            KeyCommand::HistorySortNext,
        );
    }

    #[test]
    fn volume_keys_map_in_playback_mode() {
        let state = base_state();
        assert_eq!(
            handle_key_event(
                KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE),
                &state
            ),
            KeyCommand::VolumeDown,
        );
        for key in ['=', '+'] {
            assert_eq!(
                handle_key_event(
                    KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE),
                    &state
                ),
                KeyCommand::VolumeUp,
            );
        }
    }

    #[test]
    fn volume_steps_are_multiplicative_and_clamped() {
        // A step up from max stays at max; a step down is ~2 dB quieter.
        assert_eq!(volume_up(1.0), MAX_VOLUME);
        let down = volume_down(1.0);
        assert!(down > 0.79 && down < 0.80, "expected ~-2 dB, got {down}");
        // Up undoes down (multiplicative symmetry).
        assert!((volume_up(down) - 1.0).abs() < 1e-3);
        // The floor holds instead of decaying to silence.
        assert_eq!(volume_down(MIN_VOLUME), MIN_VOLUME);
        assert!(volume_down(MIN_VOLUME * 1.1) >= MIN_VOLUME);
    }

    #[test]
    fn slash_opens_search_from_playback() {
        let state = base_state();
        let cmd = handle_key_event(
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
            &state,
        );
        assert_eq!(cmd, KeyCommand::SearchOpen);
    }

    #[test]
    fn search_query_focus_captures_text() {
        let state = state_with_search();
        // 'q' must be text input, not Quit
        assert_eq!(
            handle_key_event(
                KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
                &state
            ),
            KeyCommand::SearchChar('q'),
        );
        assert_eq!(
            handle_key_event(
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
                &state
            ),
            KeyCommand::SearchBackspace,
        );
        assert_eq!(
            handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &state),
            KeyCommand::SearchSubmit,
        );
        assert_eq!(
            handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &state),
            KeyCommand::SearchClose,
        );
    }

    #[test]
    fn search_results_focus_uses_vim_keys() {
        let mut state = state_with_search();
        state.search_panel.as_mut().unwrap().focus = SearchFocus::Results;
        for (code, expected) in [
            (KeyCode::Char('j'), KeyCommand::SearchNext),
            (KeyCode::Char('k'), KeyCommand::SearchPrev),
            (KeyCode::Char('g'), KeyCommand::SearchG),
            (KeyCode::Char('G'), KeyCommand::SearchBottom),
            (KeyCode::Char('/'), KeyCommand::SearchOpen),
            (KeyCode::Enter, KeyCommand::SearchPlay),
            (KeyCode::Esc, KeyCommand::SearchClose),
        ] {
            assert_eq!(
                handle_key_event(KeyEvent::new(code, KeyModifiers::NONE), &state),
                expected,
                "key {code:?}"
            );
        }
    }

    #[test]
    fn ctrl_c_still_quits_inside_search() {
        let state = state_with_search();
        assert_eq!(
            handle_key_event(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                &state
            ),
            KeyCommand::Quit,
        );
    }

    #[test]
    fn slash_opens_search_from_history_browser() {
        let panel = HistoryPanelState {
            rows: Vec::new(),
            selected: 0,
            sort_field: HistorySortField::TimePlayed,
            descending: true,
            pending_delete: false,
            ..HistoryPanelState::fresh()
        };
        assert_eq!(
            handle_history_browser_key_event(
                KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
                &panel
            ),
            KeyCommand::SearchOpen,
        );
    }

    #[test]
    fn plain_p_opens_history() {
        let state = base_state();
        assert_eq!(
            handle_key_event(
                KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
                &state
            ),
            KeyCommand::ToggleHistory
        );
    }

    #[test]
    fn arrow_keys_seek_during_playback() {
        let state = base_state();
        assert_eq!(
            handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &state),
            KeyCommand::SeekForward
        );
        assert_eq!(
            handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &state),
            KeyCommand::SeekBackward
        );
    }

    #[test]
    fn seek_target_clamps_to_track_bounds() {
        assert_eq!(
            seek_target(
                Duration::from_secs(2),
                SeekDirection::Backward,
                Some(Duration::from_secs(30))
            ),
            Duration::from_secs(0)
        );
        assert_eq!(
            seek_target(
                Duration::from_secs(28),
                SeekDirection::Forward,
                Some(Duration::from_secs(30))
            ),
            Duration::from_secs(30)
        );
        assert_eq!(
            seek_target(Duration::from_secs(28), SeekDirection::Forward, None),
            Duration::from_secs(33)
        );
    }

    #[test]
    fn mouse_column_maps_across_track() {
        // Track occupies columns [2, 12), so span = width - 1 = 10 columns.
        let track = ProgressTrack {
            track_x: 2,
            track_width: 11,
            top: 5,
            bottom: 7,
        };
        let duration = Duration::from_secs(100);

        // Leftmost column is the start.
        assert_eq!(
            seek_target_for_column(2, track, duration),
            Duration::from_secs(0)
        );
        // Midpoint.
        assert_eq!(
            seek_target_for_column(7, track, duration),
            Duration::from_secs(50)
        );
        // Rightmost column is the end, and anything past it clamps to the end.
        assert_eq!(
            seek_target_for_column(12, track, duration),
            Duration::from_secs(100)
        );
        assert_eq!(
            seek_target_for_column(99, track, duration),
            Duration::from_secs(100)
        );
    }

    #[test]
    fn history_uses_vim_keys() {
        let mut state = base_state();
        state.history_panel = Some(HistoryPanelState {
            rows: vec![HistoryRow {
                track_key: "a".into(),
                replay_target: "a".into(),
                title: "A".into(),
                platform: "Local".into(),
                kind: RecordKind::Track,
                is_favorite: false,
                play_count: 1,
                total_play_seconds: 10,
                first_played_at: 0,
                last_played_at: 0,
                last_played_computer: String::new(),
            }],
            selected: 0,
            sort_field: HistorySortField::TimePlayed,
            descending: true,
            pending_delete: false,
            ..HistoryPanelState::fresh()
        });

        assert_eq!(
            handle_key_event(
                KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
                &state
            ),
            KeyCommand::HistoryNext
        );
        assert_eq!(
            handle_key_event(
                KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
                &state
            ),
            KeyCommand::HistoryPrev
        );
        assert_eq!(
            handle_key_event(
                KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
                &state
            ),
            KeyCommand::HistorySortPrev
        );
        assert_eq!(
            handle_key_event(
                KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE),
                &state
            ),
            KeyCommand::HistorySortNext
        );
        assert_eq!(
            handle_key_event(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &state),
            KeyCommand::None
        );
        assert_eq!(
            handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), &state),
            KeyCommand::None
        );
    }

    #[test]
    fn history_browser_uses_replay_and_quit_keys() {
        let panel = HistoryPanelState {
            rows: vec![HistoryRow {
                track_key: "a".into(),
                replay_target: "a".into(),
                title: "A".into(),
                platform: "Local".into(),
                kind: RecordKind::Track,
                is_favorite: false,
                play_count: 1,
                total_play_seconds: 10,
                first_played_at: 0,
                last_played_at: 0,
                last_played_computer: String::new(),
            }],
            selected: 0,
            sort_field: HistorySortField::TimePlayed,
            descending: true,
            pending_delete: false,
            ..HistoryPanelState::fresh()
        };

        assert_eq!(
            handle_history_browser_key_event(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &panel
            ),
            KeyCommand::HistoryReplay
        );
        assert_eq!(
            handle_history_browser_key_event(
                KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
                &panel
            ),
            KeyCommand::Quit
        );
    }

    #[test]
    fn history_browser_ignores_replay_when_empty() {
        let panel = HistoryPanelState {
            rows: Vec::new(),
            selected: 0,
            sort_field: HistorySortField::TimePlayed,
            descending: true,
            pending_delete: false,
            ..HistoryPanelState::fresh()
        };

        assert_eq!(
            handle_history_browser_key_event(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &panel
            ),
            KeyCommand::None
        );
    }

    fn panel_with_one_row(pending_delete: bool) -> HistoryPanelState {
        HistoryPanelState {
            rows: vec![HistoryRow {
                track_key: "a".into(),
                replay_target: "a".into(),
                title: "A".into(),
                platform: "Local".into(),
                kind: RecordKind::Track,
                is_favorite: false,
                play_count: 1,
                total_play_seconds: 10,
                first_played_at: 0,
                last_played_at: 0,
                last_played_computer: String::new(),
            }],
            selected: 0,
            sort_field: HistorySortField::TimePlayed,
            descending: true,
            pending_delete,
            ..HistoryPanelState::fresh()
        }
    }

    #[test]
    fn history_browser_arms_delete_with_d() {
        let panel = panel_with_one_row(false);
        assert_eq!(
            handle_history_browser_key_event(
                KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
                &panel
            ),
            KeyCommand::HistoryDelete
        );
    }

    #[test]
    fn history_browser_ignores_delete_when_empty() {
        let panel = HistoryPanelState {
            rows: Vec::new(),
            selected: 0,
            sort_field: HistorySortField::TimePlayed,
            descending: true,
            pending_delete: false,
            ..HistoryPanelState::fresh()
        };
        assert_eq!(
            handle_history_browser_key_event(
                KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
                &panel
            ),
            KeyCommand::None
        );
    }

    #[test]
    fn c_filters_by_cache_without_swallowing_ctrl_c() {
        let panel = panel_with_one_row(false);
        assert_eq!(
            handle_history_browser_key_event(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
                &panel
            ),
            KeyCommand::HistoryToggleCached
        );
        // Both are `Char('c')`, so arm order decides this one.
        assert_eq!(
            handle_history_browser_key_event(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                &panel
            ),
            KeyCommand::Quit
        );
    }

    #[test]
    fn unavailable_title_prefers_history_then_pick_then_url() {
        let pick = "https://open.spotify.com/album/382ObEPsp2rxGrnsizN5TX";
        assert_eq!(unavailable_title(Some("Mine".into()), pick), "Mine");
        assert_eq!(unavailable_title(None, pick), "TRON: Legacy Reconfigured");
        assert_eq!(
            unavailable_title(None, "https://x.test/a"),
            "https://x.test/a"
        );
    }

    #[test]
    fn download_failure_ignores_d_without_a_history_row() {
        let d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE);
        assert_eq!(
            download_failure_choice(d, false, true),
            Some(DownloadFailureChoice::DeleteRow)
        );
        assert_eq!(download_failure_choice(d, false, false), None);
    }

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

    #[test]
    fn pending_delete_routes_y_to_confirm_and_other_to_cancel() {
        let panel = panel_with_one_row(true);
        assert_eq!(
            handle_history_browser_key_event(
                KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
                &panel
            ),
            KeyCommand::HistoryDeleteConfirm
        );
        // Any non-`y` key cancels — including keys that normally do something.
        assert_eq!(
            handle_history_browser_key_event(
                KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
                &panel
            ),
            KeyCommand::HistoryDeleteCancel
        );
        assert_eq!(
            handle_history_browser_key_event(
                KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
                &panel
            ),
            KeyCommand::HistoryDeleteCancel
        );
    }
}

#[cfg(test)]
mod download_failure_tests {
    use super::*;

    #[test]
    fn playlist_modal_maps_every_offered_key() {
        let choice = |c: char| {
            download_failure_choice(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), true, true)
        };
        assert_eq!(choice('r'), Some(DownloadFailureChoice::Retry));
        assert_eq!(choice('n'), Some(DownloadFailureChoice::SkipTrack));
        assert_eq!(choice('d'), Some(DownloadFailureChoice::DeleteRow));
        assert_eq!(choice('q'), Some(DownloadFailureChoice::Quit));
        assert_eq!(
            download_failure_choice(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), true, true),
            Some(DownloadFailureChoice::BackToHistory)
        );
    }

    #[test]
    fn uppercase_and_ctrl_c_are_honored() {
        assert_eq!(
            download_failure_choice(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE), true, true),
            Some(DownloadFailureChoice::Retry)
        );
        assert_eq!(
            download_failure_choice(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                true,
                true
            ),
            Some(DownloadFailureChoice::Quit)
        );
    }

    #[test]
    fn single_track_modal_offers_no_skip() {
        // Nothing to skip to outside a playlist, so `n` must not silently
        // behave like one of the other choices.
        assert_eq!(
            download_failure_choice(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE), false, true),
            None
        );
    }

    #[test]
    fn unrecognized_keys_keep_the_modal_open() {
        assert_eq!(
            download_failure_choice(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE), true, true),
            None
        );
    }
}
