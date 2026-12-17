use chrono::{Local, TimeZone};
use color_eyre::eyre::Result;
use crossterm::{
    event::{DisableMouseCapture, EnableMouseCapture},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap},
    Terminal,
};
use ratatui_image::{picker::Picker, protocol::StatefulProtocol, StatefulImage};
use std::{
    io::{stdout, Stdout},
    time::{Duration, Instant},
};

use crate::download::{CacheStatus, DownloadProgress};
use std::collections::HashSet;

use crate::cache::{CacheIndex, CacheState};
use crate::palette::Palette;
use crate::picks::Pick;
use crate::storage::{HistoryRow, HistorySortField, RecordKind, SyncWarning};

pub const N_BANDS: usize = 32;
const PROGRESS_KNOB: char = '•';

pub struct AppState {
    /// When `s` was last pressed, to recognize `ss` (like on Spotify).
    pub last_favorite_press: Option<Instant>,
    pub spotify_like: SpotifyLike,
    pub filename: String,
    pub service: Option<String>,
    pub is_favorite: bool,
    pub duration: Option<Duration>,
    pub paused: bool,
    pub loop_count: u64,
    pub track_index: usize,
    pub total_tracks: usize,
    pub is_playlist: bool,
    /// Playlist or album name this track belongs to, shown in the header.
    pub collection: Option<String>,
    /// Performing artist(s), shown under the title when known.
    pub artist: Option<String>,
    /// The track's own album (not the playlist), shown next to the artist.
    pub album: Option<String>,
    pub loop_start: Instant,
    pub pause_elapsed: Duration,
    pub bands: Vec<f32>,
    pub prev_bands: Vec<f32>,
    pub band_peak: Vec<f32>,
    pub fullscreen: bool,
    pub frame_count: u64,
    pub cache_status: Option<CacheStatus>,
    pub history_panel: Option<HistoryPanelState>,
    pub search_panel: Option<SearchPanelState>,
    pub sync_warning: Option<SyncWarning>,
    pub thumbnail: Option<StatefulProtocol>,
    /// Display width (in terminal columns) the album art occupies at
    /// [`HEADER_ART_ROWS`] tall. Computed from the source aspect ratio so the
    /// header metadata can sit flush against the art's right edge regardless of
    /// whether the cover is square (Spotify) or 16:9 (YouTube/SoundCloud).
    pub thumbnail_cols: u16,
    pub is_live: bool,
    /// Geometry of the playback progress bar from the most recent render, used
    /// to map mouse clicks/drags onto a seek position. `None` when no bar is on
    /// screen (e.g. fullscreen visualizer).
    pub progress_track: Option<ProgressTrack>,
    /// Position the user is dragging the knob toward, shown as a preview while
    /// scrubbing. The actual `seek_to` is deferred until the mouse is released,
    /// so a drag does one decode instead of dozens. `None` when not scrubbing.
    pub scrub_preview: Option<Duration>,
    /// `l` was pressed on a playlist track: when this song ends it loops solo
    /// instead of advancing. Cleared by a second `l` or by skipping tracks.
    pub loop_armed: bool,
    /// This session is a playlist track re-played as a solo loop (the engaged
    /// state of `loop_armed`). `n`/`b` still return to the playlist.
    pub solo_loop: bool,
    /// `frame_count` at the moment `l` armed the loop; drives the ~1s vortex
    /// animation in the visualizer. `None` once the animation has played out.
    pub loop_anim_start: Option<u64>,
    /// Linear amplitude applied to the rodio sink (`-`/`+`), shown in the
    /// footer. Software gain below the OS mixer, so it trims finer than the
    /// coarse hardware steps USB audio devices expose.
    pub volume: f32,
    /// Visualizer colors crossfade from `palette_from` to `palette_to` over
    /// [`PALETTE_FADE`] after `palette_fade_start`, so a track change eases
    /// into the new cover's colors instead of jumping.
    pub palette_from: Palette,
    pub palette_to: Palette,
    pub palette_fade_start: Instant,
}

/// Progress of an `ss` like for the current track. `Idle` means "not liked from
/// here", not "not in Liked Songs": we never ask Spotify.
pub enum SpotifyLike {
    Idle,
    Saving(std::sync::mpsc::Receiver<bool>),
    Saved,
    Failed,
}

impl SpotifyLike {
    fn label(&self) -> &'static str {
        match self {
            SpotifyLike::Idle => "Like on Spotify",
            SpotifyLike::Saving(_) => "Liking…",
            SpotifyLike::Saved => "Liked on Spotify",
            SpotifyLike::Failed => "Like failed",
        }
    }
}

pub const PALETTE_FADE: Duration = Duration::from_millis(1200);

/// Clickable region of the rendered progress bar. The track spans columns
/// `[track_x, track_x + track_width)` across rows `[top, bottom]` (inclusive).
#[derive(Clone, Copy)]
pub struct ProgressTrack {
    pub track_x: u16,
    pub track_width: u16,
    pub top: u16,
    pub bottom: u16,
}

/// Which list the landing browser shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserTab {
    Picks,
    History,
}

#[derive(Clone, Default)]
pub struct HistoryPanelState {
    /// The rows actually on screen. When `cached_only` is set this is a subset
    /// of `all_rows`; every consumer indexes `selected` into *this*, so the
    /// filter can never desync the highlight from what is drawn.
    pub rows: Vec<HistoryRow>,
    /// Everything loaded from storage, so toggling the filter off restores the
    /// full list without another query.
    pub all_rows: Vec<HistoryRow>,
    pub selected: usize,
    pub sort_field: HistorySortField,
    pub descending: bool,
    /// When true, the selected row is awaiting a delete confirmation ([y]/[n]).
    pub pending_delete: bool,
    /// When true, only rows whose audio is on disk are shown.
    pub cached_only: bool,
    /// One directory scan per refresh, so classifying N rows is N hash lookups
    /// rather than N stat calls.
    pub cached_ids: HashSet<String>,
    pub cache_index: CacheIndex,
}

impl HistoryPanelState {
    /// A freshly opened panel sorts by recency so the track that just played
    /// is at the top — `total_play_seconds` only accumulates when a track
    /// ends, so a "Time Played" default would bury new plays at the bottom.
    pub fn fresh() -> Self {
        HistoryPanelState {
            sort_field: HistorySortField::LastPlayed,
            descending: true,
            ..Default::default()
        }
    }

    /// Replaces the loaded rows and re-reads the cache. Call this wherever
    /// history is (re)queried; it keeps `rows`, the filter, and `selected`
    /// consistent in one place.
    pub fn set_rows(&mut self, rows: Vec<HistoryRow>) {
        self.all_rows = rows;
        self.cached_ids = crate::cache::cached_ids();
        self.cache_index = crate::cache::read_index();
        self.apply_filter();
    }

    /// Cycles the cached-only filter, keeping the highlighted row selected
    /// where it survives the change.
    pub fn toggle_cached_only(&mut self) {
        let anchor = self.rows.get(self.selected).map(|row| row.track_key.clone());
        self.cached_only = !self.cached_only;
        self.apply_filter();
        if let Some(anchor) = anchor {
            if let Some(idx) = self.rows.iter().position(|row| row.track_key == anchor) {
                self.selected = idx;
            }
        }
    }

    pub fn cache_state(&self, row: &HistoryRow) -> CacheState {
        crate::cache::state_for(
            &row.replay_target,
            row.kind,
            &row.platform,
            &self.cache_index,
            &self.cached_ids,
        )
    }

    fn apply_filter(&mut self) {
        self.rows = if self.cached_only {
            self.all_rows
                .iter()
                .filter(|row| self.cache_state(row) == CacheState::Cached)
                .cloned()
                .collect()
        } else {
            self.all_rows.clone()
        };
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
    }
}

/// In-TUI Spotify search overlay. Opened with `/` from the playback screen or
/// the history browser; closed with Esc.
pub struct SearchPanelState {
    pub input: String,
    pub focus: SearchFocus,
    /// Flattened section headers + selectable items, in render order.
    pub entries: Vec<SearchEntry>,
    /// Index into `entries`; always points at an `Item`, never a `Header`.
    pub selected: usize,
    pub status: SearchStatus,
    /// True after a first `g` in results focus, waiting for the second.
    pub pending_g: bool,
    /// Artist row the user hit Enter on; `execute_search` fetches its
    /// discography instead of re-running the text query.
    pub pending_artist: Option<crate::spotify::SearchItem>,
}

impl SearchPanelState {
    pub fn new() -> Self {
        SearchPanelState {
            input: String::new(),
            focus: SearchFocus::Query,
            entries: Vec::new(),
            selected: 0,
            status: SearchStatus::Idle,
            pending_g: false,
            pending_artist: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum SearchFocus {
    Query,
    Results,
}

pub enum SearchStatus {
    Idle,
    Searching,
    Error(String),
}

pub enum SearchEntry {
    Header(&'static str),
    Item(crate::spotify::SearchItem),
}

pub fn flatten_results(results: crate::spotify::SearchResults) -> Vec<SearchEntry> {
    flatten_sections([
        ("SONGS", results.tracks),
        ("ARTISTS", results.artists),
        ("ALBUMS", results.albums),
        ("PLAYLISTS", results.playlists),
    ])
}

/// Artist discography as overlay entries; Enter on an ARTISTS row swaps the
/// search results for these.
pub fn flatten_discography(discography: crate::spotify::Discography) -> Vec<SearchEntry> {
    flatten_sections([
        ("ALBUMS", discography.albums),
        ("SINGLES & EPS", discography.singles),
        ("COMPILATIONS", discography.compilations),
    ])
}

fn flatten_sections<const N: usize>(
    sections: [(&'static str, Vec<crate::spotify::SearchItem>); N],
) -> Vec<SearchEntry> {
    let mut entries = Vec::new();
    for (header, items) in sections {
        if items.is_empty() {
            continue;
        }
        entries.push(SearchEntry::Header(header));
        entries.extend(items.into_iter().map(SearchEntry::Item));
    }
    entries
}

fn is_item(entry: &SearchEntry) -> bool {
    matches!(entry, SearchEntry::Item(_))
}

pub fn first_item(entries: &[SearchEntry]) -> Option<usize> {
    entries.iter().position(is_item)
}

pub fn last_item(entries: &[SearchEntry]) -> Option<usize> {
    entries.iter().rposition(is_item)
}

/// Next selectable index after `from`, skipping headers; pinned at the last item.
pub fn next_item(entries: &[SearchEntry], from: usize) -> usize {
    entries
        .iter()
        .enumerate()
        .skip(from + 1)
        .find(|(_, e)| is_item(e))
        .map(|(i, _)| i)
        .unwrap_or(from)
}

/// Previous selectable index before `from`, skipping headers; pinned at the first item.
pub fn prev_item(entries: &[SearchEntry], from: usize) -> usize {
    entries[..from].iter().rposition(is_item).unwrap_or(from)
}

#[derive(Clone)]
pub struct StartupScreenState {
    pub status: String,
    pub quip: String,
    pub frame_count: u64,
    pub progress: Option<StartupProgressState>,
    pub sync_warning: Option<SyncWarning>,
}

#[derive(Clone)]
pub struct StartupProgressState {
    pub label: String,
    pub progress: Option<DownloadProgress>,
}

impl AppState {
    /// Playback-aware elapsed time: freezes when paused.
    pub fn elapsed(&self) -> Duration {
        if self.paused {
            self.pause_elapsed
        } else {
            self.loop_start.elapsed()
        }
    }

    /// The visualizer palette for this frame, partway through any crossfade.
    pub fn palette(&self) -> Palette {
        let t = self.palette_fade_start.elapsed().as_secs_f32() / PALETTE_FADE.as_secs_f32();
        if t >= 1.0 {
            return self.palette_to;
        }
        // Smoothstep: eases in and out rather than a linear ramp.
        let eased = t * t * (3.0 - 2.0 * t);
        self.palette_from.mix(&self.palette_to, eased)
    }
}

pub fn setup_terminal() -> Result<(Terminal<CrosstermBackend<Stdout>>, Option<Picker>)> {
    enable_raw_mode()?;
    let mut out = stdout();
    execute!(out, EnterAlternateScreen, EnableMouseCapture)?;
    let terminal = Terminal::new(CrosstermBackend::new(out))?;

    // Picker selection. Defaults to halfblocks because protocol auto-detection
    // is unreliable on macOS Terminal.app (it claims to support a graphics
    // protocol but renders the escape sequences as missing-glyph tofu).
    // Halfblocks works in every terminal and looks decent for ~20-col thumbs.
    //
    // Override: set LOOPER_IMAGE_PROTOCOL=auto to opt back into auto-detect
    // (recommended only for known-good terminals: iTerm2, Kitty, Ghostty).
    // LOOPER_IMAGE_PROTOCOL=none disables thumbnails entirely.
    let picker = match std::env::var("LOOPER_IMAGE_PROTOCOL").ok().as_deref() {
        Some("none") => None,
        Some("auto") => Picker::from_query_stdio()
            .ok()
            .or(Some(Picker::halfblocks())),
        _ => Some(Picker::halfblocks()),
    };
    Ok((terminal, picker))
}

pub fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    )?;
    Ok(())
}

/// Height (in rows) consumed by the sync-warning banner when present.
/// Bordered box: 1 top border + 5 content lines + 1 bottom border.
const SYNC_WARNING_HEIGHT: u16 = 7;

/// Rows the album art occupies inside the header box (which adds 2 border rows).
/// The art is height-constrained to this; its width follows the aspect ratio.
pub const HEADER_ART_ROWS: u16 = 6;

pub fn draw(frame: &mut ratatui::Frame, state: &mut AppState) {
    frame.render_widget(Clear, frame.area());
    // Cleared each frame; `draw_progress` re-records it only when the bar is
    // actually drawn, so fullscreen mode leaves no stale clickable region.
    state.progress_track = None;
    // Retire the loop-arm vortex once it has played out.
    if let Some(start) = state.loop_anim_start {
        if state.frame_count.saturating_sub(start) > VORTEX_FRAMES {
            state.loop_anim_start = None;
        }
    }
    let body_area = match state.sync_warning.as_ref() {
        Some(warning) => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(SYNC_WARNING_HEIGHT), Constraint::Min(0)])
                .split(frame.area());
            draw_sync_warning(frame, chunks[0], warning);
            chunks[1]
        }
        None => frame.area(),
    };

    if state.fullscreen {
        draw_fullscreen_in(frame, body_area, state);
    } else {
        draw_normal_in(frame, body_area, state);
    }

    if let Some(panel) = &state.history_panel {
        draw_history_panel(frame, state, panel);
    }

    // Search draws last: it must sit on top if both panels are somehow open.
    if let Some(panel) = &state.search_panel {
        draw_search_overlay(frame, panel);
    }
}

fn draw_sync_warning(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    warning: &SyncWarning,
) {
    let label_style = Style::default()
        .fg(Color::Rgb(255, 200, 90))
        .add_modifier(Modifier::BOLD);
    let value_style = Style::default().fg(Color::Rgb(230, 230, 240));
    let dim_style = Style::default().fg(Color::Rgb(170, 170, 190));

    let lines = vec![
        Line::from(vec![
            Span::styled("⚠ ", label_style),
            Span::styled(
                "History sync disabled — running on local DB",
                Style::default()
                    .fg(Color::Rgb(255, 200, 90))
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled("  Path:    ", label_style),
            Span::styled(warning.attempted_path.display().to_string(), value_style),
        ]),
        Line::from(vec![
            Span::styled("  Reason:  ", label_style),
            Span::styled(warning.reason.clone(), value_style),
        ]),
        Line::from(vec![
            Span::styled("  Fix:     ", label_style),
            Span::styled(
                "System Settings → Privacy & Security → Full Disk Access",
                value_style,
            ),
        ]),
        Line::from(vec![Span::styled(
            "           Add and enable your terminal app, then restart looper.",
            dim_style,
        )]),
    ];

    let block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Rgb(255, 170, 60)));

    frame.render_widget(Paragraph::new(lines).block(block), area);
}

pub fn draw_startup(frame: &mut ratatui::Frame, state: &StartupScreenState) {
    frame.render_widget(Clear, frame.area());
    let area = match state.sync_warning.as_ref() {
        Some(warning) => {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(SYNC_WARNING_HEIGHT), Constraint::Min(0)])
                .split(frame.area());
            draw_sync_warning(frame, split[0], warning);
            split[1]
        }
        None => frame.area(),
    };

    let panel_width = if area.width > 4 {
        area.width - 4
    } else {
        area.width
    }
    .min(118);
    let panel = centered_area(area, panel_width, 20);
    let panel_block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Rgb(60, 60, 80)));
    let panel_inner = panel_block.inner(panel);
    frame.render_widget(panel_block, panel);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(9),
            Constraint::Length(if state.progress.is_some() { 6 } else { 4 }),
            Constraint::Min(0),
        ])
        .split(panel_inner);

    let logo_fraction = state
        .progress
        .as_ref()
        .and_then(|p| p.progress.as_ref())
        .and_then(DownloadProgress::fraction);
    frame.render_widget(
        Paragraph::new(crate::startup_logo::loop_mark(
            state.frame_count,
            logo_fraction,
        ))
        .alignment(Alignment::Center),
        chunks[0],
    );

    draw_startup_status(frame, chunks[1], state);

    frame.render_widget(
        Paragraph::new(vec![
            Line::from(""),
            Line::from(vec![
                Span::raw("    "),
                Span::styled(
                    state.quip.as_str(),
                    Style::default().fg(Color::Rgb(130, 128, 150)),
                ),
            ]),
        ])
        .alignment(Alignment::Left),
        chunks[2],
    );
}

fn draw_startup_status(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    state: &StartupScreenState,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Rgb(60, 60, 80)));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let spinner = spinner_frame(state.frame_count);
    let status = Line::from(vec![
        Span::styled(
            format!("{spinner} "),
            Style::default().fg(Color::Rgb(120, 220, 80)),
        ),
        Span::styled(&state.status, Style::default().fg(Color::White)),
    ]);

    let rows = if state.progress.is_some() {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(0),
            ])
            .split(inner)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(0)])
            .split(inner)
    };

    frame.render_widget(Paragraph::new(vec![status]), rows[0]);

    if let Some(progress) = &state.progress {
        frame.render_widget(
            Paragraph::new(vec![startup_progress_bar_line(
                rows[1].width,
                progress,
                state.frame_count,
            )]),
            rows[1],
        );
        frame.render_widget(
            Paragraph::new(vec![startup_progress_detail_line(progress)])
                .alignment(Alignment::Center),
            rows[2],
        );
    }
}

fn startup_progress_bar_line(
    width: u16,
    progress: &StartupProgressState,
    frame_count: u64,
) -> Line<'static> {
    let width = width as usize;
    if width == 0 {
        return Line::from("");
    }

    let fraction = progress
        .progress
        .as_ref()
        .and_then(DownloadProgress::fraction);
    let track = match fraction {
        Some(fraction) => determinate_track(width, fraction),
        None => indeterminate_track(width, frame_count),
    };

    Line::from(vec![Span::styled(
        track,
        Style::default().fg(Color::Rgb(255, 160, 50)),
    )])
    .alignment(Alignment::Center)
}

fn determinate_track(width: usize, fraction: f64) -> String {
    let filled = (fraction.clamp(0.0, 1.0) * width as f64).round() as usize;
    (0..width)
        .map(|i| {
            if i + 1 == filled.max(1) {
                PROGRESS_KNOB
            } else if i < filled {
                '━'
            } else {
                '─'
            }
        })
        .collect()
}

fn indeterminate_track(width: usize, frame_count: u64) -> String {
    let window = (width / 5).clamp(4, 18).min(width);
    let travel = width + window;
    let head = ((frame_count / 2) as usize) % travel;

    (0..width)
        .map(|i| {
            let visible = head >= i && head - i < window;
            if visible {
                '━'
            } else {
                '─'
            }
        })
        .collect()
}

fn startup_progress_detail_line(progress: &StartupProgressState) -> Line<'static> {
    let mut spans = vec![Span::styled(
        progress.label.clone(),
        Style::default().fg(Color::Rgb(180, 180, 200)),
    )];

    if let Some(progress) = &progress.progress {
        if let Some(fraction) = progress.fraction() {
            spans.push(Span::styled(
                format!("  {}%", (fraction * 100.0).round() as u64),
                Style::default()
                    .fg(Color::Rgb(255, 180, 80))
                    .add_modifier(Modifier::BOLD),
            ));
        }

        if let Some(downloaded) = progress.downloaded_bytes {
            let total = progress
                .total_bytes
                .map(format_loading_bytes)
                .unwrap_or_else(|| "--".to_string());
            spans.push(Span::styled(
                format!("  {} / {total}", format_loading_bytes(downloaded)),
                Style::default().fg(Color::Rgb(150, 150, 170)),
            ));
        }

        if let Some(speed) = progress.speed_bytes_per_sec {
            spans.push(Span::styled(
                format!("  {}/s", format_loading_bytes(speed)),
                Style::default().fg(Color::Rgb(150, 150, 170)),
            ));
        }

        if let Some(eta) = progress.eta_seconds {
            spans.push(Span::styled(
                format!("  eta {}", format_loading_eta(eta)),
                Style::default().fg(Color::Rgb(150, 150, 170)),
            ));
        }
    }

    Line::from(spans)
}

fn format_loading_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }

    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn format_loading_eta(eta: u64) -> String {
    let minutes = eta / 60;
    let seconds = eta % 60;
    if minutes >= 60 {
        let hours = minutes / 60;
        let minutes = minutes % 60;
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn centered_area(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect {
        x,
        y,
        width,
        height,
    }
}

/// `[d]` is offered only when the target has a history row to remove.
pub fn draw_replay_error(
    frame: &mut ratatui::Frame,
    title: &str,
    detail: &str,
    in_history: bool,
) {
    frame.render_widget(Clear, frame.area());
    let area = centered_area(frame.area(), 66, 9);
    let key_style = Style::default()
        .fg(Color::Rgb(255, 180, 80))
        .add_modifier(Modifier::BOLD);
    let label_style = Style::default().fg(Color::Rgb(150, 150, 170));
    let mut keys = Vec::new();
    if in_history {
        keys.push(Span::styled("[d]", key_style));
        keys.push(Span::styled(" remove from history    ", label_style));
    }
    keys.push(Span::styled("[any key]", key_style));
    keys.push(Span::styled(" back", label_style));
    let lines = vec![
        Line::from(vec![Span::styled(
            "⚠  Couldn't play this track",
            Style::default()
                .fg(Color::Rgb(255, 120, 100))
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(""),
        Line::from(vec![Span::styled(
            title.to_string(),
            Style::default()
                .fg(Color::Rgb(230, 230, 240))
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(vec![Span::styled(
            detail.to_string(),
            Style::default().fg(Color::Rgb(170, 170, 190)),
        )]),
        Line::from(""),
        Line::from(keys),
    ];
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" track unavailable ")
        .style(Style::default().fg(Color::Rgb(170, 90, 90)));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// Modal shown when a track's audio download failed mid-startup. Unlike
/// `draw_replay_error` this offers a retry, because download failures are
/// often transient (an expired media URL, a rate-limited player client)
/// where the same URL succeeds seconds later. `[n] skip` is omitted outside
/// a playlist, where there is no next track to skip to, and `[d]` when the
/// track has no history row to remove.
pub fn draw_download_error(
    frame: &mut ratatui::Frame,
    title: &str,
    detail: &str,
    is_playlist: bool,
    in_history: bool,
) {
    frame.render_widget(Clear, frame.area());
    let area = centered_area(frame.area(), 66, 10);
    let key_style = Style::default()
        .fg(Color::Rgb(255, 180, 80))
        .add_modifier(Modifier::BOLD);
    let label_style = Style::default().fg(Color::Rgb(150, 150, 170));

    let mut keys = vec![
        Span::styled("[r]", key_style),
        Span::styled(" retry   ", label_style),
    ];
    if is_playlist {
        keys.push(Span::styled("[n]", key_style));
        keys.push(Span::styled(" skip track   ", label_style));
    }
    keys.push(Span::styled("[esc]", key_style));
    keys.push(Span::styled(" back", label_style));
    let mut more_keys = Vec::new();
    if in_history {
        more_keys.push(Span::styled("[d]", key_style));
        more_keys.push(Span::styled(" remove from history   ", label_style));
    }
    more_keys.push(Span::styled("[q]", key_style));
    more_keys.push(Span::styled(" quit", label_style));

    let lines = vec![
        Line::from(vec![Span::styled(
            "⚠  Download failed",
            Style::default()
                .fg(Color::Rgb(255, 120, 100))
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(""),
        Line::from(vec![Span::styled(
            title.to_string(),
            Style::default()
                .fg(Color::Rgb(230, 230, 240))
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(vec![Span::styled(
            detail.to_string(),
            Style::default().fg(Color::Rgb(170, 170, 190)),
        )]),
        Line::from(""),
        Line::from(keys),
        Line::from(more_keys),
    ];
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" download failed ")
        .style(Style::default().fg(Color::Rgb(170, 90, 90)));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// Modal shown when resolve failed because the Spotify login is dead.
pub fn draw_spotify_login_prompt(frame: &mut ratatui::Frame, detail: &str) {
    frame.render_widget(Clear, frame.area());
    let area = centered_area(frame.area(), 66, 9);
    let lines = vec![
        Line::from(vec![Span::styled(
            "♪  Spotify login needed",
            Style::default()
                .fg(Color::Rgb(120, 220, 130))
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(""),
        Line::from(vec![Span::styled(
            "Log in with a Spotify Premium account to play this.",
            Style::default()
                .fg(Color::Rgb(230, 230, 240))
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(vec![Span::styled(
            detail.to_string(),
            Style::default().fg(Color::Rgb(170, 170, 190)),
        )]),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "[enter]",
                Style::default()
                    .fg(Color::Rgb(255, 180, 80))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " log in    ",
                Style::default().fg(Color::Rgb(150, 150, 170)),
            ),
            Span::styled(
                "[any key]",
                Style::default()
                    .fg(Color::Rgb(255, 180, 80))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" back    ", Style::default().fg(Color::Rgb(150, 150, 170))),
            Span::styled(
                "[q]",
                Style::default()
                    .fg(Color::Rgb(255, 180, 80))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" quit", Style::default().fg(Color::Rgb(150, 150, 170))),
        ]),
    ];
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" spotify login ")
        .style(Style::default().fg(Color::Rgb(90, 150, 100)));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// The in-progress login screen: spinner + phase, with the auth URL as a
/// fallback if the browser didn't open.
pub struct SpotifyLoginScreenState {
    pub phase_label: String,
    pub auth_url: Option<String>,
    pub frame_count: u64,
}

pub fn draw_spotify_login_wait(frame: &mut ratatui::Frame, state: &SpotifyLoginScreenState) {
    const SPINNER: [char; 4] = ['◐', '◓', '◑', '◒'];
    let spinner = SPINNER[(state.frame_count / 4) as usize % SPINNER.len()];
    frame.render_widget(Clear, frame.area());
    let area = centered_area(frame.area(), 76, 12);
    let mut lines = vec![
        Line::from(vec![Span::styled(
            format!("{spinner}  {}", state.phase_label),
            Style::default()
                .fg(Color::Rgb(120, 220, 130))
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(""),
    ];
    if let Some(auth_url) = &state.auth_url {
        lines.push(Line::from(vec![Span::styled(
            "A browser window should have opened. If not, open:",
            Style::default().fg(Color::Rgb(170, 170, 190)),
        )]));
        lines.push(Line::from(vec![Span::styled(
            auth_url.to_string(),
            Style::default().fg(Color::Rgb(150, 170, 220)),
        )]));
        lines.push(Line::from(""));
    }
    lines.push(Line::from(vec![
        Span::styled(
            "[esc]",
            Style::default()
                .fg(Color::Rgb(255, 180, 80))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" cancel", Style::default().fg(Color::Rgb(150, 150, 170))),
    ]));
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" spotify login ")
        .style(Style::default().fg(Color::Rgb(90, 150, 100)));
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: true }).block(block),
        area,
    );
}

/// Chrome shared by both landing tabs: sync warning, tab bar with key hints,
/// and a one-line footer. Returns the area left for the tab's list.
fn draw_browser_frame(
    frame: &mut ratatui::Frame,
    tab: BrowserTab,
    sync_warning: Option<&SyncWarning>,
    keys: &str,
    blurb: &str,
    footer: &str,
) -> Rect {
    frame.render_widget(Clear, frame.area());
    let area = match sync_warning {
        Some(warning) => {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(SYNC_WARNING_HEIGHT), Constraint::Min(0)])
                .split(frame.area());
            draw_sync_warning(frame, split[0], warning);
            split[1]
        }
        None => frame.area(),
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(5),
            Constraint::Min(0),
            Constraint::Length(2),
        ])
        .split(area);

    let active = Style::default()
        .fg(Color::Rgb(255, 180, 80))
        .add_modifier(Modifier::BOLD);
    let dim = Style::default().fg(Color::Rgb(150, 150, 170));
    let (picks, history) = match tab {
        BrowserTab::Picks => (
            Span::styled("[ Editor's Picks ]", active),
            Span::styled("History", dim),
        ),
        BrowserTab::History => (
            Span::styled("Editor's Picks", dim),
            Span::styled("[ History ]", active),
        ),
    };
    let header = vec![
        Line::from(vec![
            picks,
            Span::raw("   "),
            history,
            Span::styled("      tab switch", dim),
        ]),
        Line::from(vec![Span::styled(keys.to_string(), dim)]),
        Line::from(vec![Span::styled(
            blurb.to_string(),
            Style::default().fg(Color::Rgb(180, 180, 200)),
        )]),
    ];
    frame.render_widget(
        Paragraph::new(header).wrap(Wrap { trim: true }).block(
            Block::default()
                .borders(Borders::ALL)
                .style(Style::default().fg(Color::Rgb(90, 90, 120))),
        ),
        chunks[0],
    );
    frame.render_widget(
        Paragraph::new(vec![Line::from(vec![Span::styled(
            footer.to_string(),
            Style::default().fg(Color::Rgb(120, 120, 145)),
        )])]),
        chunks[2],
    );
    chunks[1]
}

pub fn draw_history_browser(
    frame: &mut ratatui::Frame,
    panel: &HistoryPanelState,
    sync_warning: Option<&SyncWarning>,
) {
    let area = draw_browser_frame(
        frame,
        BrowserTab::History,
        sync_warning,
        "enter replay  j/k move  h/l sort  r reverse  c cached  s star  q quit",
        "No track is playing. Pick something from history to start the loop.",
        "`looper` opens on Editor's Picks. `looper play --url ...` jumps straight into playback.",
    );
    draw_history_table(
        frame,
        area,
        panel,
        "Played Songs",
        "Tiny jukebox historian online. It remembers everything, especially your repeats.",
    );
}

pub fn draw_picks_browser(
    frame: &mut ratatui::Frame,
    picks: &[Pick],
    selected: usize,
    sync_warning: Option<&SyncWarning>,
) {
    let area = draw_browser_frame(
        frame,
        BrowserTab::Picks,
        sync_warning,
        "enter play  j/k move  / search  q quit",
        "Hand-picked and shipped with looper. Spotify picks need Premium.",
        "`looper play --url ...` jumps straight into playback.",
    );
    let dim_style = Style::default().fg(Color::Rgb(170, 175, 200));
    let rows: Vec<Row> = picks
        .iter()
        .map(|pick| {
            Row::new(vec![
                title_cell(&pick.title, pick.kind),
                Cell::from(pick.platform()).style(dim_style),
                Cell::from(pick.note.as_deref().unwrap_or_default()).style(dim_style),
            ])
        })
        .collect();
    let widths = [
        Constraint::Min(20),    // title
        Constraint::Length(10), // platform
        Constraint::Length(28), // note
    ];
    let header = Row::new(vec!["Title", "Platform", "Note"]);
    let table = browser_table(rows, widths, header).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Rgb(90, 90, 120))),
    );
    let mut state = TableState::default();
    state.select(Some(selected));
    frame.render_stateful_widget(table, area, &mut state);
}

/// Collections (playlists, albums) get a `≡` so they read apart from tracks.
fn title_cell(title: &str, kind: RecordKind) -> Cell<'static> {
    match kind {
        RecordKind::Collection => {
            Cell::from(format!("≡ {title}")).style(Style::default().fg(Color::Rgb(255, 205, 140)))
        }
        RecordKind::Track => Cell::from(title.to_string()),
    }
}

/// Column header, text, and highlight styling shared by both landing tabs.
fn browser_table<'a, const N: usize>(
    rows: Vec<Row<'a>>,
    widths: [Constraint; N],
    header: Row<'a>,
) -> Table<'a> {
    Table::new(rows, widths)
        .header(
            header
                .style(
                    Style::default()
                        .fg(Color::Rgb(255, 180, 80))
                        .add_modifier(Modifier::BOLD),
                )
                .bottom_margin(1),
        )
        .column_spacing(2)
        .style(Style::default().fg(Color::Rgb(210, 210, 220)))
        .row_highlight_style(
            Style::default()
                .bg(Color::Rgb(45, 45, 65))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
}

fn draw_normal_in(frame: &mut ratatui::Frame, area: ratatui::layout::Rect, state: &mut AppState) {
    // When a thumbnail is loaded, the header box grows to anchor the album art
    // on the left with the Now Playing metadata beside it. Without art the
    // header hugs its two or three metadata lines. Either way the visualizer
    // below spans the full width.
    let has_thumb = state.thumbnail.is_some();
    let lines = header_lines(state);
    let text_height = lines.len() as u16;
    let header_height = if has_thumb {
        HEADER_ART_ROWS + 2
    } else {
        text_height + 2
    };
    let footer_height = footer_lines(state, area.width.saturating_sub(2)).len() as u16 + 2;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height), // header (+ art when present)
            Constraint::Min(0),                // visualizer — full width
            Constraint::Length(3),             // progress bar
            Constraint::Length(footer_height), // footer
        ])
        .split(area);

    let image_area = if has_thumb {
        let block = Block::default()
            .borders(Borders::ALL)
            .style(Style::default().fg(Color::Rgb(60, 60, 80)));
        let inner = block.inner(chunks[0]);
        frame.render_widget(block, chunks[0]);

        // Art gutter sized to the art's actual rendered width (from its aspect
        // ratio), so the metadata sits flush against the cover's right edge with
        // consistent spacing whether the cover is square or 16:9. The metadata's
        // own leading indent supplies the gap.
        let art_cols = state.thumbnail_cols.max(1);
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(art_cols), Constraint::Min(0)])
            .split(inner);
        // Vertically center the metadata lines within the taller header.
        let text_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(0),
                Constraint::Length(text_height),
                Constraint::Min(0),
            ])
            .split(columns[1]);
        frame.render_widget(Paragraph::new(lines), text_rows[1]);
        Some(columns[0])
    } else {
        draw_header(frame, chunks[0], lines);
        None
    };

    draw_scatter(frame, chunks[1], state, true);
    draw_progress(frame, chunks[2], state);
    draw_footer(frame, chunks[3], state);

    // Render the stateful image last so its mutable borrow of state.thumbnail
    // doesn't conflict with the immutable borrows above.
    if let (Some(area), Some(thumb)) = (image_area, state.thumbnail.as_mut()) {
        let widget = StatefulImage::default();
        frame.render_stateful_widget(widget, area, thumb);
    }
}

fn draw_fullscreen_in(frame: &mut ratatui::Frame, area: ratatui::layout::Rect, state: &AppState) {
    // Visualizer fills everything except a 1-row status strip at the bottom
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(0),    // scatter
            Constraint::Length(1), // micro status line
        ])
        .split(area);

    draw_scatter(frame, chunks[0], state, false);
    draw_micro_status(frame, chunks[1], state);
}

// ── Header ────────────────────────────────────────────────────────────────────

fn draw_header(frame: &mut ratatui::Frame, area: ratatui::layout::Rect, lines: Vec<Line<'static>>) {
    let block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Rgb(60, 60, 80)));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// Builds the Now Playing header: service badge, favorite star, title, and
/// play status on top; artist · album beneath the title when known; then
/// collection/loop info, cache badge, and the fullscreen hint. Shared by the
/// plain header and the art-anchored header so both stay in sync.
fn header_lines(state: &AppState) -> Vec<Line<'static>> {
    let (status_text, status_color) = if state.paused {
        ("⏸  PAUSED", Color::Yellow)
    } else if state.is_live {
        ("●  STREAMING", Color::Rgb(255, 80, 80))
    } else {
        ("●  PLAYING", Color::Green)
    };

    // The metadata line always names the loop scope: what comes back around
    // when the current thing ends — the playlist, this song, or nothing (live).
    let secondary_text = if state.solo_loop {
        format!(
            "∞ looping track · Loop #{} · [n] resume playlist",
            state.loop_count
        )
    } else if state.is_playlist {
        let base = match &state.collection {
            Some(name) => format!(
                "{name} · Track {}/{}",
                state.track_index, state.total_tracks
            ),
            None => format!("Track {}/{}", state.track_index, state.total_tracks),
        };
        if state.loop_armed {
            format!("{base} · ⟲ will loop this song")
        } else {
            format!("{base} · ∞ loops playlist")
        }
    } else if state.is_live {
        "LIVE".to_string()
    } else {
        format!("∞ looping track · Loop #{}", state.loop_count)
    };
    let secondary_style = if state.loop_armed {
        Style::default().fg(Color::Rgb(255, 180, 80))
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let cache_badge = state.cache_status.as_ref().and_then(|status| {
        if status.complete {
            None
        } else if let Some(fraction) = status.progress.fraction() {
            Some(format!("CACHE {:>3}%", (fraction * 100.0).round() as u64))
        } else if status.progress.downloaded_bytes.is_some() {
            Some("BUFFERING".to_string())
        } else {
            None
        }
    });

    let service_badge = service_badge(&state.service);

    // Artist · album line under the title. The album is dropped when it's the
    // same name as the collection (playing an album directly), since the
    // metadata line below already shows it.
    let album = state
        .album
        .as_deref()
        .filter(|album| state.collection.as_deref() != Some(album));
    let byline = match (state.artist.as_deref(), album) {
        (Some(artist), Some(album)) => Some(format!("{artist} · {album}")),
        (Some(artist), None) => Some(artist.to_string()),
        (None, Some(album)) => Some(album.to_string()),
        (None, None) => None,
    };

    let mut text = vec![Line::from(vec![
        Span::styled("  ♪  ", Style::default().fg(Color::Rgb(255, 180, 80))),
        service_badge,
        Span::raw(" "),
        favorite_badge(state.is_favorite),
        Span::raw(if state.is_favorite { " " } else { "" }),
        Span::styled(
            state.filename.clone(),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(status_text, Style::default().fg(status_color)),
    ])];

    if let Some(byline) = byline {
        text.push(Line::from(vec![
            Span::raw("       "),
            Span::styled(byline, Style::default().fg(Color::Rgb(180, 180, 200))),
        ]));
    }

    text.push(Line::from(vec![
        Span::raw("       "),
        Span::styled(secondary_text, secondary_style),
        if let Some(badge) = cache_badge {
            Span::styled(
                format!("  {badge}"),
                Style::default()
                    .fg(Color::Rgb(255, 180, 80))
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::raw("")
        },
        Span::styled(
            "  [f] fullscreen",
            Style::default().fg(Color::Rgb(80, 80, 100)),
        ),
    ]));

    text
}

// ── Scatter visualizer ────────────────────────────────────────────────────────

fn draw_scatter(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    state: &AppState,
    bordered: bool,
) {
    let inner = if bordered {
        let block = Block::default()
            .borders(Borders::ALL)
            .style(Style::default().fg(Color::Rgb(40, 40, 60)));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };

    let h = inner.height as usize;
    let w = inner.width as usize;
    let n = state.bands.len();

    if h == 0 || w == 0 || n == 0 {
        return;
    }

    if state.paused {
        let rows: Vec<Line> = (0..h)
            .map(|row| {
                let spans: Vec<Span> = (0..w)
                    .map(
                        |col| match paused_wave_cell(row, col, w, h, state.frame_count) {
                            Some(color) => Span::styled("·", Style::default().fg(color)),
                            None => Span::raw(" "),
                        },
                    )
                    .collect();
                Line::from(spans)
            })
            .collect();

        frame.render_widget(Paragraph::new(rows), inner);
        return;
    }

    // Loop-arm vortex: progress through the animation, if one is running.
    let vortex = state.loop_anim_start.and_then(|start| {
        let elapsed = state.frame_count.saturating_sub(start);
        (elapsed <= VORTEX_FRAMES).then(|| elapsed as f32 / VORTEX_FRAMES as f32)
    });
    // While the vortex is up, the music field dims so the ring reads clearly.
    let field_damp = vortex
        .map(|t| 1.0 - vortex_strength(t) * 0.85)
        .unwrap_or(1.0);
    let palette = state.palette();

    let rows: Vec<Line> = (0..h)
        .map(|row| {
            let spans: Vec<Span> = (0..w)
                .map(|col| {
                    if let Some(t) = vortex {
                        if let Some(span) = vortex_cell(row, col, w, h, t, &palette) {
                            return span;
                        }
                    }

                    let band_idx = (col * n) / w;
                    let amp = state.bands[band_idx];

                    // row_ratio: 0.0 at top of area, 1.0 at bottom
                    let row_ratio = if h > 1 {
                        (h - 1 - row) as f32 / (h - 1) as f32
                    } else {
                        1.0
                    };

                    // Dots appear only below the amplitude ceiling.
                    // Density is highest at the bottom and falls off quadratically toward the top.
                    let show = if amp > 0.001 && row_ratio <= amp {
                        let t = row_ratio / amp; // 0 at ceiling, 1 at floor
                        let density = (1.0 - t) * (1.0 - t) * 0.75 * field_damp;
                        cell_noise(row, col, (state.frame_count / 4) as usize) < density
                    } else {
                        false
                    };

                    if show {
                        Span::styled("·", Style::default().fg(scatter_color(&palette, band_idx, n)))
                    } else {
                        Span::raw(" ")
                    }
                })
                .collect();
            Line::from(spans)
        })
        .collect();

    frame.render_widget(Paragraph::new(rows), inner);
}

/// Frames the `l`-arm vortex runs for (~1.2s at the 30 FPS render cap).
pub const VORTEX_FRAMES: u64 = 36;

/// Ease the vortex in and back out: 0 → 1 → 0 over the animation.
fn vortex_strength(t: f32) -> f32 {
    (std::f32::consts::PI * t).sin()
}

/// Cell overlay for the loop-arm animation: the scatter field collapses into
/// a spinning ring of the visualizer's own colors with an ∞ at the center,
/// then releases back to the music.
fn vortex_cell(
    row: usize,
    col: usize,
    w: usize,
    h: usize,
    t: f32,
    palette: &Palette,
) -> Option<Span<'static>> {
    let s = vortex_strength(t);
    let cx = w as f32 / 2.0;
    let cy = h as f32 / 2.0;
    // Terminal cells are roughly twice as tall as wide; halving dx keeps the
    // ring visually circular.
    let dx = (col as f32 - cx) * 0.5;
    let dy = row as f32 - cy;

    if s > 0.4 && row == h / 2 && (col as f32 - cx).abs() < 1.0 {
        return Some(Span::styled(
            "∞",
            Style::default()
                .fg(Color::Rgb(255, 180, 80))
                .add_modifier(Modifier::BOLD),
        ));
    }

    let radius = (h as f32 * 0.38).min(w as f32 * 0.19).max(1.5) * (0.4 + 0.6 * s);
    let d = (dx * dx + dy * dy).sqrt();
    if (d - radius).abs() < 0.2 + 0.7 * s {
        // Color spins around the ring as the animation advances.
        let angle = dy.atan2(dx) / std::f32::consts::TAU;
        let spin = (angle + t * 2.0).rem_euclid(1.0);
        let idx = (spin * 15.0) as usize;
        return Some(Span::styled(
            "·",
            Style::default().fg(scatter_color(palette, idx, 16)),
        ));
    }
    None
}

/// Per-cell pseudo-random value in [0, 1). Advances slowly with `t` (frame_count / 4)
/// to produce gentle shimmer without flickering.
fn cell_noise(row: usize, col: usize, t: usize) -> f32 {
    let mut h: usize = row
        .wrapping_mul(2246822519)
        .wrapping_add(col.wrapping_mul(3266489917))
        .wrapping_add(t.wrapping_mul(1664525));
    h ^= h >> 13;
    h = h.wrapping_mul(1274126177);
    h ^= h >> 16;
    (h & 0xFFFF) as f32 / 65535.0
}

/// Band color along the palette's bass → treble gradient.
fn scatter_color(palette: &Palette, band_idx: usize, total: usize) -> Color {
    palette.color_at(band_idx as f32 / (total - 1).max(1) as f32)
}

fn paused_wave_cell(
    row: usize,
    col: usize,
    width: usize,
    height: usize,
    frame_count: u64,
) -> Option<Color> {
    if width < 8 || height < 4 {
        return None;
    }

    let x = if width > 1 {
        col as f32 / (width - 1) as f32
    } else {
        0.0
    };
    let y = if height > 1 {
        row as f32 / (height - 1) as f32
    } else {
        0.0
    };
    let t = frame_count as f32 * 0.04;

    let crest_center = 0.18 + 0.50 * (0.5 + 0.5 * (t * 0.35).sin());
    let crest_width = 0.18 + 0.04 * (t * 0.22).cos();
    let crest_shape = gaussian(x, crest_center, crest_width);
    let curl_shape = gaussian(x, crest_center + 0.07, crest_width * 0.55);
    let trailing_center = (crest_center - 0.28).clamp(0.12, 0.78);
    let trailing_shape = gaussian(x, trailing_center, crest_width * 1.45);
    let horizon = 0.80 + 0.015 * (t * 0.20).sin();

    let main_surface = (horizon
        - 0.34 * crest_shape
        - 0.06 * (t + x * 6.5).sin()
        - 0.02 * (t * 0.7 + x * 18.0).cos())
    .clamp(0.12, 0.95);
    let trailing_surface =
        (0.86 - 0.17 * trailing_shape - 0.03 * (t * 0.75 + x * 5.2 + 1.3).sin()).clamp(0.18, 0.97);
    let surface = main_surface.min(trailing_surface);

    let curl_center_y = (main_surface - 0.13 - 0.06 * curl_shape).clamp(0.08, 0.90);
    let curl_ring = ((x - (crest_center + 0.055)).powi(2) / (crest_width * 0.42).powi(2)
        + (y - curl_center_y).powi(2) / 0.014)
        .sqrt();

    let noise = cell_noise(row, col, (frame_count / 3) as usize);
    let deep_water = Color::Rgb(22, 32, 68);
    let mid_water = Color::Rgb(66, 92, 138);
    let foam = Color::Rgb(239, 236, 224);

    let wave_depth = (surface - y).max(0.0);
    if wave_depth > 0.0 {
        let density = (0.20 + wave_depth * 2.3 + crest_shape * 0.18).clamp(0.0, 0.96);
        if noise < density {
            if (surface - y) < 0.055 + crest_shape * 0.04 {
                return Some(mid_water);
            }
            return Some(deep_water);
        }
    }

    let foam_band = (y - surface).abs();
    if foam_band < 0.03 + crest_shape * 0.03 {
        let density = (0.56 - foam_band * 10.0 + crest_shape * 0.30).clamp(0.0, 0.96);
        if noise < density {
            return Some(foam);
        }
    }

    if curl_ring > 0.74 && curl_ring < 1.04 && x > crest_center - 0.04 && x < crest_center + 0.20 {
        let density = (0.68 - (curl_ring - 0.89).abs() * 2.8 + curl_shape * 0.24).clamp(0.0, 0.92);
        if noise < density {
            return Some(foam);
        }
    }

    let spray_height = (surface - 0.19 - 0.10 * curl_shape).clamp(0.0, 1.0);
    if y < spray_height && x > crest_center - 0.01 && x < crest_center + 0.18 {
        let spray_bias = gaussian(x, crest_center + 0.08, 0.08);
        let density = (spray_bias * (spray_height - y) * 6.0 - 0.08).clamp(0.0, 0.42);
        if noise < density {
            return Some(foam);
        }
    }

    None
}

fn gaussian(x: f32, center: f32, width: f32) -> f32 {
    let w = width.max(0.0001);
    let z = (x - center) / w;
    (-0.5 * z * z).exp()
}

// ── Progress bar ──────────────────────────────────────────────────────────────

fn draw_progress(frame: &mut ratatui::Frame, area: ratatui::layout::Rect, state: &mut AppState) {
    // While scrubbing, show where the knob is being dragged rather than the
    // still-playing position, so the bar tracks the cursor with no audio work.
    let elapsed = state.scrub_preview.unwrap_or_else(|| state.elapsed());

    let time_label = match state.duration {
        Some(dur) if dur.as_secs() > 0 => {
            let e = elapsed.as_secs();
            let t = dur.as_secs();
            format!(" {}:{:02} / {}:{:02} ", e / 60, e % 60, t / 60, t % 60)
        }
        _ => {
            let e = elapsed.as_secs();
            format!(" {}:{:02} / --:-- ", e / 60, e % 60)
        }
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Rgb(60, 60, 80)));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 4 {
        return;
    }

    // Reserve right side for the time label
    let label_len = time_label.len() as u16;
    let track_width = inner.width.saturating_sub(label_len) as usize;

    // Record the clickable track region for mouse seeking. Use the full
    // bordered height (`area`) as the vertical hit zone so the 1-row track is
    // easy to grab, but map horizontally against the inner track columns only.
    if track_width > 0 {
        state.progress_track = Some(ProgressTrack {
            track_x: inner.x,
            track_width: track_width as u16,
            top: area.y,
            bottom: area.y + area.height.saturating_sub(1),
        });
    }

    let ratio = match state.duration {
        Some(dur) if dur.as_secs_f64() > 0.0 => {
            (elapsed.as_secs_f64() / dur.as_secs_f64()).min(1.0) as f32
        }
        _ => 0.0,
    };

    let filled = (ratio * track_width as f32).round() as usize;

    // Build the track: filled portion, knob, empty portion
    let track: String = (0..track_width)
        .map(|i| {
            if i + 1 == filled.max(1) {
                PROGRESS_KNOB
            } else if i < filled {
                '━'
            } else {
                '─'
            }
        })
        .collect();

    let line = Line::from(vec![
        Span::styled(track, Style::default().fg(Color::Rgb(255, 160, 50))),
        Span::styled(time_label, Style::default().fg(Color::Rgb(180, 180, 200))),
    ]);

    frame.render_widget(Paragraph::new(vec![line]), inner);
}

// ── Footer ────────────────────────────────────────────────────────────────────

/// Key hints: one row when they fit, otherwise two, so a narrow pane doesn't
/// clip the volume readout off the end.
fn footer_lines(state: &AppState, width: u16) -> Vec<Line<'static>> {
    let spotify = state.service.as_deref() == Some("Spotify");
    let mut song = vec![
        ("[Space]", "Pause/Resume".to_string()),
        ("[f]", "Fullscreen".to_string()),
        ("[s]", "Favorite".to_string()),
    ];
    if spotify {
        song.push(("[ss]", state.spotify_like.label().to_string()));
    }
    // `l` only means something on a playlist track that isn't already the loop.
    if state.is_playlist && !state.solo_loop {
        song.push(("[l]", "Loop".to_string()));
    }
    let mut rest = Vec::new();
    if spotify {
        rest.push(("[a]", "Album".to_string()));
        rest.push(("[r]", "Radio".to_string()));
    }
    rest.extend([
        ("[-/+]", format!("Vol {:.0}%", state.volume * 100.0)),
        ("[p]", "Played".to_string()),
        ("[q]", "Quit".to_string()),
    ]);

    let one_row = key_hints(&[song.clone(), rest.clone()].concat(), "   ");
    if one_row.width() <= width as usize {
        return vec![one_row];
    }
    [song, rest]
        .iter()
        .map(|keys| {
            let roomy = key_hints(keys, "   ");
            if roomy.width() <= width as usize {
                roomy
            } else {
                key_hints(keys, " ")
            }
        })
        .collect()
}

fn key_hints(keys: &[(&'static str, String)], gap: &'static str) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, (key, label)) in keys.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(gap));
        }
        spans.push(Span::styled(
            *key,
            Style::default().fg(Color::Rgb(255, 160, 50)),
        ));
        spans.push(Span::raw(format!(" {label}")));
    }
    Line::from(spans)
}

fn draw_footer(frame: &mut ratatui::Frame, area: ratatui::layout::Rect, state: &AppState) {
    let text = footer_lines(state, area.width.saturating_sub(2));

    let block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Rgb(60, 60, 80)));

    frame.render_widget(
        Paragraph::new(text)
            .block(block)
            .alignment(Alignment::Center),
        area,
    );
}

// ── Fullscreen micro status ───────────────────────────────────────────────────

fn draw_micro_status(frame: &mut ratatui::Frame, area: ratatui::layout::Rect, state: &AppState) {
    let elapsed = state.elapsed().as_secs();
    let time_str = match state.duration {
        Some(dur) if dur.as_secs() > 0 => {
            let t = dur.as_secs();
            format!(
                "{}:{:02}/{}:{:02}",
                elapsed / 60,
                elapsed % 60,
                t / 60,
                t % 60
            )
        }
        _ => format!("{}:{:02}", elapsed / 60, elapsed % 60),
    };

    let status = if state.paused {
        "⏸ PAUSED"
    } else if state.is_live {
        "● STREAMING"
    } else {
        "● PLAYING"
    };
    let secondary_info = if state.solo_loop {
        format!("∞ Loop #{} · [n] playlist", state.loop_count)
    } else if state.is_playlist {
        let base = format!("Track {}/{}", state.track_index, state.total_tracks);
        if state.loop_armed {
            format!("{base} · ⟲ will loop")
        } else {
            base
        }
    } else if state.is_live {
        "LIVE".to_string()
    } else {
        format!("Loop #{}", state.loop_count)
    };
    let secondary_style = if state.loop_armed {
        Style::default().fg(Color::Rgb(255, 180, 80))
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let cache_info = state.cache_status.as_ref().and_then(|status| {
        if status.complete {
            None
        } else if let Some(fraction) = status.progress.fraction() {
            Some(format!("CACHE {}%", (fraction * 100.0).round() as u64))
        } else if status.progress.downloaded_bytes.is_some() {
            Some("BUFFERING".to_string())
        } else {
            None
        }
    });

    let mut spans = vec![
        Span::styled(" ♪ ", Style::default().fg(Color::Rgb(255, 180, 80))),
        service_badge(&state.service),
        Span::raw(" "),
        favorite_badge(state.is_favorite),
        Span::raw(if state.is_favorite { " " } else { "" }),
        Span::styled(&state.filename, Style::default().fg(Color::White)),
        Span::raw("  "),
        Span::styled(time_str, Style::default().fg(Color::Rgb(180, 180, 200))),
        Span::raw("  "),
        Span::styled(secondary_info, secondary_style),
        Span::raw("  "),
        Span::styled(
            status,
            Style::default().fg(if state.is_live {
                Color::Rgb(255, 80, 80)
            } else {
                Color::Rgb(120, 220, 80)
            }),
        ),
    ];
    if let Some(cache_info) = cache_info {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            cache_info,
            Style::default().fg(Color::Rgb(255, 180, 80)),
        ));
    }
    if !matches!(state.spotify_like, SpotifyLike::Idle) {
        spans.push(Span::styled(
            format!("  {}", state.spotify_like.label()),
            Style::default().fg(Color::Rgb(120, 220, 80)),
        ));
    }
    spans.push(Span::styled(
        format!("  Vol {:.0}%", state.volume * 100.0),
        Style::default().fg(Color::Rgb(180, 180, 200)),
    ));
    spans.push(Span::styled(
        "  [f] exit fullscreen",
        Style::default().fg(Color::Rgb(80, 80, 100)),
    ));

    let line = Line::from(spans);

    frame.render_widget(Paragraph::new(vec![line]), area);
}

fn service_badge(service: &Option<String>) -> Span<'static> {
    match service.as_deref() {
        Some("YouTube") => badge_span("YT", Color::Rgb(255, 90, 90)),
        Some("SoundCloud") => badge_span("SC", Color::Rgb(255, 150, 50)),
        Some("HypeM") => badge_span("HM", Color::Rgb(80, 200, 210)),
        Some("Spotify") => badge_span("SP", Color::Rgb(30, 215, 96)),
        Some("Online") => badge_span("ON", Color::Rgb(180, 180, 200)),
        _ => Span::raw(""),
    }
}

fn badge_span(label: &'static str, color: Color) -> Span<'static> {
    Span::styled(
        format!("[{label}]"),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )
}

fn favorite_badge(is_favorite: bool) -> Span<'static> {
    if is_favorite {
        Span::styled(
            "[*]",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::raw("")
    }
}

pub fn draw_search_overlay(frame: &mut ratatui::Frame, panel: &SearchPanelState) {
    let area = centered_rect(72, 72, frame.area());
    frame.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Rgb(90, 90, 120)));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // title + controls
            Constraint::Length(2), // query input
            Constraint::Min(0),    // results / status
        ])
        .split(inner);

    let controls = match panel.focus {
        SearchFocus::Query => "  •  type to edit  enter search  esc close",
        SearchFocus::Results => {
            "  •  j/k move  gg/G top/bottom  / edit query  enter play  esc close"
        }
    };
    frame.render_widget(
        Paragraph::new(vec![Line::from(vec![
            Span::styled(
                "Spotify Search",
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(controls, Style::default().fg(Color::Rgb(150, 150, 170))),
        ])]),
        chunks[0],
    );

    let cursor = if panel.focus == SearchFocus::Query {
        "▏"
    } else {
        ""
    };
    frame.render_widget(
        Paragraph::new(vec![Line::from(vec![
            Span::styled("/ ", Style::default().fg(Color::Rgb(255, 180, 80))),
            Span::styled(
                format!("{}{cursor}", panel.input),
                Style::default().fg(Color::White),
            ),
        ])]),
        chunks[1],
    );

    match &panel.status {
        SearchStatus::Searching => {
            frame.render_widget(
                Paragraph::new(vec![Line::from(Span::styled(
                    "searching…",
                    Style::default().fg(Color::Rgb(180, 180, 200)),
                ))]),
                chunks[2],
            );
            return;
        }
        SearchStatus::Error(message) => {
            // Multi-line: the missing-credentials message carries setup steps.
            let lines: Vec<Line> = message
                .lines()
                .map(|line| {
                    Line::from(Span::styled(
                        line.to_string(),
                        Style::default().fg(Color::Rgb(230, 130, 130)),
                    ))
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), chunks[2]);
            return;
        }
        SearchStatus::Idle => {}
    }

    let dim = Style::default().fg(Color::Rgb(170, 175, 200));
    let header_style = Style::default()
        .fg(Color::Rgb(255, 180, 80))
        .add_modifier(Modifier::BOLD);

    // Keep the selection visible: scroll so `selected` stays inside the
    // viewport (headers included in the row count).
    let height = chunks[2].height as usize;
    let skip = panel.selected.saturating_sub(height.saturating_sub(1));

    let lines: Vec<Line> = panel
        .entries
        .iter()
        .enumerate()
        .skip(skip)
        .take(height)
        .map(|(index, entry)| match entry {
            SearchEntry::Header(header) => Line::from(Span::styled(*header, header_style)),
            SearchEntry::Item(item) => {
                let selected = index == panel.selected && panel.focus == SearchFocus::Results;
                let marker = if selected { "▸ " } else { "  " };
                let row_style = if selected {
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Rgb(210, 210, 225))
                };
                let mut spans = vec![Span::styled(format!("{marker}{}", item.title), row_style)];
                if !item.byline.is_empty() {
                    spans.push(Span::styled(format!("  {}", item.byline), dim));
                }
                if !item.detail.is_empty() {
                    spans.push(Span::styled(format!("  {}", item.detail), dim));
                }
                Line::from(spans)
            }
        })
        .collect();

    frame.render_widget(Paragraph::new(lines), chunks[2]);
}

fn draw_history_panel(frame: &mut ratatui::Frame, _state: &AppState, panel: &HistoryPanelState) {
    let area = centered_rect(88, 72, frame.area());
    frame.render_widget(Clear, area);
    draw_history_table(
        frame,
        area,
        panel,
        "Played Songs",
        "Tiny jukebox historian online. It remembers everything, especially your repeats.",
    );
}

fn draw_history_table(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    panel: &HistoryPanelState,
    title_label: &str,
    footer_text: &str,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().fg(Color::Rgb(90, 90, 120)));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(2),
        ])
        .split(inner);

    let title = format!(
        "{title_label}  •  sort: {} {}{}",
        panel.sort_field.label(),
        if panel.descending { "↓" } else { "↑" },
        if panel.cached_only {
            "  •  filter: cached"
        } else {
            ""
        }
    );
    let controls = if area == frame.area() {
        "j/k move  h/l sort  r reverse  c cached  s star  d delete  enter replay  q quit"
    } else {
        "j/k move  h/l sort  r reverse  c cached  s star  d delete  enter replay  p/esc close"
    };
    // Title and hints get their own lines: together they ran past 140 columns
    // with the filter label showing, and the `p` overlay is only 88% wide.
    // The block already reserves three rows, so this costs no layout.
    let header = vec![
        Line::from(vec![Span::styled(
            title,
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(vec![Span::styled(
            controls,
            Style::default().fg(Color::Rgb(150, 150, 170)),
        )]),
    ];
    frame.render_widget(
        Paragraph::new(header).wrap(Wrap { trim: true }),
        chunks[0],
    );

    if panel.rows.is_empty() {
        // An empty list means two different things; saying "nothing played
        // yet" while a filter is hiding the rows would be a lie.
        let empty_message = if panel.cached_only && !panel.all_rows.is_empty() {
            "Nothing is cached on disk. Press c to show everything."
        } else {
            "No songs played yet. Play something once and it will show up here."
        };
        frame.render_widget(
            Paragraph::new(vec![Line::from(vec![Span::styled(
                empty_message,
                Style::default().fg(Color::Rgb(180, 180, 200)),
            )])]),
            chunks[1],
        );
    } else {
        let widths = [
            Constraint::Length(1),  // favorite marker
            Constraint::Length(1),  // cache marker
            Constraint::Min(20),    // title — flexes with terminal width
            Constraint::Length(10), // platform
            Constraint::Length(16), // last played: YYYY-MM-DD HH:MM
            Constraint::Length(8),  // total time, right-aligned
            Constraint::Length(5),  // play count, right-aligned
        ];

        let header_row = Row::new(vec![
            Cell::from(""),
            Cell::from(""),
            Cell::from("Title"),
            Cell::from("Platform"),
            Cell::from("Last Played"),
            Cell::from(Line::from("Time").alignment(Alignment::Right)),
            Cell::from(Line::from("Plays").alignment(Alignment::Right)),
        ]);

        let dim_style = Style::default().fg(Color::Rgb(170, 175, 200));
        let body_rows: Vec<Row> = panel
            .rows
            .iter()
            .map(|row| {
                let marker = if row.is_favorite { "★" } else { " " };
                let last_played = format_timestamp(row.last_played_at);
                let total_time = format_total_play_time(row.total_play_seconds);
                // ● on disk, ○ downloadable but absent, blank for sources
                // that never cache — a missing file only means something
                // where a file was possible in the first place.
                let cache_cell = match panel.cache_state(row) {
                    CacheState::Cached => {
                        Cell::from("●").style(Style::default().fg(Color::Rgb(110, 190, 130)))
                    }
                    CacheState::NotCached => {
                        Cell::from("○").style(Style::default().fg(Color::Rgb(110, 110, 135)))
                    }
                    CacheState::NotApplicable => Cell::from(" "),
                };
                Row::new(vec![
                    Cell::from(marker).style(Style::default().fg(Color::Yellow)),
                    cache_cell,
                    title_cell(&row.title, row.kind),
                    Cell::from(row.platform.clone()).style(dim_style),
                    Cell::from(last_played).style(dim_style),
                    Cell::from(Line::from(total_time).alignment(Alignment::Right)),
                    Cell::from(
                        Line::from(format!("{}", row.play_count)).alignment(Alignment::Right),
                    ),
                ])
            })
            .collect();

        let table = browser_table(body_rows, widths, header_row);

        let mut state = TableState::default();
        state.select(Some(panel.selected));
        frame.render_stateful_widget(table, chunks[1], &mut state);
    }
    frame.render_widget(
        Paragraph::new(vec![Line::from(vec![Span::styled(
            footer_text,
            Style::default().fg(Color::Rgb(120, 120, 145)),
        )])]),
        chunks[2],
    );

    if panel.pending_delete {
        if let Some(row) = panel.rows.get(panel.selected) {
            draw_delete_confirm(frame, area, &row.title);
        }
    }
}

/// Renders the delete-confirmation modal centered over the history panel. The
/// caller arms this via `HistoryPanelState::pending_delete`; `y` confirms and
/// any other key cancels (handled in the key router, not here).
fn draw_delete_confirm(frame: &mut ratatui::Frame, area: ratatui::layout::Rect, title: &str) {
    let modal = centered_area(area, 60, 9);
    frame.render_widget(Clear, modal);
    let truncated = truncate_str(title, 54);
    let lines = vec![
        Line::from(vec![Span::styled(
            "Remove this track from your history?",
            Style::default()
                .fg(Color::Rgb(255, 180, 80))
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(""),
        Line::from(vec![Span::styled(
            truncated,
            Style::default()
                .fg(Color::Rgb(230, 230, 240))
                .add_modifier(Modifier::BOLD),
        )]),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "[y]",
                Style::default()
                    .fg(Color::Rgb(255, 120, 100))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " delete    ",
                Style::default().fg(Color::Rgb(150, 150, 170)),
            ),
            Span::styled(
                "[n]",
                Style::default()
                    .fg(Color::Rgb(120, 200, 140))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" keep", Style::default().fg(Color::Rgb(150, 150, 170))),
        ]),
    ];
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" confirm delete ")
        .style(Style::default().fg(Color::Rgb(170, 90, 90)));
    frame.render_widget(Paragraph::new(lines).block(block), modal);
}

/// Truncates a string to `max` characters, appending an ellipsis when cut.
fn truncate_str(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let kept: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{kept}…")
    }
}

fn centered_rect(
    percent_x: u16,
    percent_y: u16,
    area: ratatui::layout::Rect,
) -> ratatui::layout::Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

fn format_timestamp(timestamp: i64) -> String {
    Local
        .timestamp_opt(timestamp, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "Unknown".to_string())
}

fn format_total_play_time(total_seconds: i64) -> String {
    let total_seconds = total_seconds.max(0) as u64;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;

    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn spinner_frame(frame_count: u64) -> char {
    const FRAMES: [char; 4] = ['◐', '◓', '◑', '◒'];
    FRAMES[((frame_count / 6) as usize) % FRAMES.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::path::PathBuf;

    fn buffer_contains(terminal: &Terminal<TestBackend>, needle: &str) -> bool {
        let buffer = terminal.backend().buffer();
        for y in 0..buffer.area.height {
            let line: String = (0..buffer.area.width)
                .map(|x| buffer.get(x, y).symbol().chars().next().unwrap_or(' '))
                .collect();
            if line.contains(needle) {
                return true;
            }
        }
        false
    }

    fn playback_state() -> AppState {
        AppState {
            filename: "song".into(),
            service: Some("Spotify".into()),
            is_favorite: false,
            duration: None,
            paused: false,
            loop_count: 4,
            track_index: 3,
            total_tracks: 12,
            is_playlist: false,
            collection: None,
            artist: None,
            album: None,
            loop_start: Instant::now(),
            pause_elapsed: Duration::default(),
            bands: vec![0.0; 4],
            prev_bands: vec![0.0; 4],
            band_peak: vec![0.02; 4],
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

    fn secondary_line(state: &AppState) -> String {
        header_lines(state)
            .last()
            .unwrap()
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn footer_offers_spotify_keys_only_for_spotify() {
        let mut state = playback_state();
        state.is_playlist = true;
        let wide = footer_lines(&state, 200);
        assert_eq!(wide.len(), 1);
        let wide = wide[0].to_string();
        assert!(wide.contains("[s] Favorite   [ss] Like on Spotify   [l] Loop   [a] Album"));

        state.service = Some("YouTube".into());
        let other = footer_lines(&state, 200)[0].to_string();
        assert!(!other.contains("[ss]") && !other.contains("Album") && !other.contains("Radio"));
    }

    #[test]
    fn footer_wraps_instead_of_clipping_at_80_columns() {
        let mut state = playback_state();
        state.is_playlist = true;
        for like in [SpotifyLike::Idle, SpotifyLike::Failed] {
            state.spotify_like = like;
            let rows = footer_lines(&state, 78);
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|row| row.width() <= 78));
            assert!(rows[1].to_string().contains("[-/+] Vol 100%"));
        }
    }

    #[test]
    fn header_names_loop_scope() {
        let mut state = playback_state();
        assert!(secondary_line(&state).contains("∞ looping track · Loop #4"));

        state.is_playlist = true;
        state.collection = Some("Focus Mix".into());
        assert!(secondary_line(&state).contains("Focus Mix · Track 3/12 · ∞ loops playlist"));

        state.loop_armed = true;
        assert!(secondary_line(&state).contains("Focus Mix · Track 3/12 · ⟲ will loop this song"));

        state.loop_armed = false;
        state.solo_loop = true;
        assert!(secondary_line(&state).contains("∞ looping track · Loop #4 · [n] resume playlist"));
    }

    #[test]
    fn header_byline_shows_artist_and_album() {
        let mut state = playback_state();
        assert_eq!(header_lines(&state).len(), 2);

        state.artist = Some("Twenty One Pilots".into());
        state.album = Some("Clancy".into());
        let lines = header_lines(&state);
        assert_eq!(lines.len(), 3);
        let byline: String = lines[1].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(byline.contains("Twenty One Pilots · Clancy"));

        // Playing an album directly: the album name already appears on the
        // collection line below, so the byline keeps only the artist.
        state.collection = Some("Clancy".into());
        let byline: String = header_lines(&state)[1]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(byline.contains("Twenty One Pilots"));
        assert!(!byline.contains("Clancy"));
    }

    fn item(title: &str) -> crate::spotify::SearchItem {
        crate::spotify::SearchItem {
            title: title.into(),
            byline: String::new(),
            detail: String::new(),
            uri: format!("spotify:track:{title}"),
        }
    }

    fn sample_entries() -> Vec<SearchEntry> {
        vec![
            SearchEntry::Header("SONGS"),
            SearchEntry::Item(item("a")),
            SearchEntry::Item(item("b")),
            SearchEntry::Header("ALBUMS"),
            SearchEntry::Item(item("c")),
        ]
    }

    #[test]
    fn search_navigation_skips_headers() {
        let entries = sample_entries();
        assert_eq!(first_item(&entries), Some(1));
        assert_eq!(last_item(&entries), Some(4));
        assert_eq!(next_item(&entries, 1), 2);
        assert_eq!(next_item(&entries, 2), 4); // hops the ALBUMS header
        assert_eq!(next_item(&entries, 4), 4); // pinned at end
        assert_eq!(prev_item(&entries, 4), 2); // hops back over the header
        assert_eq!(prev_item(&entries, 1), 1); // pinned at start
    }

    #[test]
    fn flatten_skips_empty_sections() {
        let results = crate::spotify::SearchResults {
            tracks: vec![item("t")],
            artists: Vec::new(),
            albums: Vec::new(),
            playlists: vec![item("p")],
        };
        let entries = flatten_results(results);
        let headers: Vec<&str> = entries
            .iter()
            .filter_map(|e| match e {
                SearchEntry::Header(h) => Some(*h),
                _ => None,
            })
            .collect();
        assert_eq!(headers, vec!["SONGS", "PLAYLISTS"]);
        assert_eq!(entries.len(), 4);
    }

    #[test]
    fn flatten_orders_artists_between_songs_and_albums() {
        let results = crate::spotify::SearchResults {
            tracks: vec![item("t")],
            artists: vec![item("r")],
            albums: vec![item("a")],
            playlists: vec![item("p")],
        };
        let headers: Vec<&str> = flatten_results(results)
            .iter()
            .filter_map(|e| match e {
                SearchEntry::Header(h) => Some(*h),
                _ => None,
            })
            .collect();
        assert_eq!(headers, vec!["SONGS", "ARTISTS", "ALBUMS", "PLAYLISTS"]);
    }

    #[test]
    fn flatten_discography_groups_with_headers() {
        let discography = crate::spotify::Discography {
            albums: vec![item("lp1"), item("lp2")],
            singles: Vec::new(),
            compilations: vec![item("comp")],
        };
        let entries = flatten_discography(discography);
        let headers: Vec<&str> = entries
            .iter()
            .filter_map(|e| match e {
                SearchEntry::Header(h) => Some(*h),
                _ => None,
            })
            .collect();
        // Empty SINGLES & EPS section is skipped entirely.
        assert_eq!(headers, vec!["ALBUMS", "COMPILATIONS"]);
        assert_eq!(entries.len(), 5);
    }

    #[test]
    fn fresh_panel_surfaces_just_played_track_first() {
        use crate::storage::{RecordKind, Storage, TrackRecord};

        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open_and_migrate_at(dir.path().join("history.sqlite3")).unwrap();

        // An older track with hours of accumulated playtime...
        storage
            .record_play(&TrackRecord {
                track_key: "yt:marathon".into(),
                replay_target: "yt:marathon".into(),
                title: "Marathon Focus Mix".into(),
                platform: "YouTube".into(),
                kind: RecordKind::Track,
            })
            .unwrap();
        storage.record_playback_time("yt:marathon", 70_000).unwrap();

        // ...then a brand-new play with zero accumulated seconds.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        storage
            .record_play(&TrackRecord {
                track_key: "spotify:track:thepath".into(),
                replay_target: "spotify:track:thepath".into(),
                title: "The Path".into(),
                platform: "Spotify".into(),
                kind: RecordKind::Track,
            })
            .unwrap();

        let panel = HistoryPanelState::fresh();
        let rows = storage
            .list_history(panel.sort_field, panel.descending)
            .unwrap();
        assert_eq!(rows[0].title, "The Path");
    }

    fn sample_warning() -> SyncWarning {
        SyncWarning {
            attempted_path: PathBuf::from(
                "/Users/test/Library/Mobile Documents/com~apple~CloudDocs/looper/looper.sqlite3",
            ),
            reason: "failed to open looper database: authorization denied".into(),
        }
    }

    #[test]
    fn startup_renders_sync_warning_banner() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let state = StartupScreenState {
            status: "loading".into(),
            quip: "warming up".into(),
            frame_count: 0,
            progress: None,
            sync_warning: Some(sample_warning()),
        };
        terminal.draw(|frame| draw_startup(frame, &state)).unwrap();
        assert!(buffer_contains(&terminal, "History sync disabled"));
        assert!(buffer_contains(&terminal, "Full Disk Access"));
        assert!(buffer_contains(&terminal, "looper.sqlite3"));
    }

    #[test]
    fn history_browser_renders_sync_warning_banner() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let panel = HistoryPanelState {
            rows: vec![],
            selected: 0,
            sort_field: HistorySortField::TimePlayed,
            descending: true,
            pending_delete: false,
            ..HistoryPanelState::fresh()
        };
        let warning = sample_warning();
        terminal
            .draw(|frame| draw_history_browser(frame, &panel, Some(&warning)))
            .unwrap();
        assert!(buffer_contains(&terminal, "History sync disabled"));
        assert!(buffer_contains(&terminal, "Full Disk Access"));
    }

    #[test]
    fn failure_modals_offer_removal_only_for_history_rows() {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        for in_history in [true, false] {
            terminal
                .draw(|f| draw_replay_error(f, "T", "gone", in_history))
                .unwrap();
            assert_eq!(
                buffer_contains(&terminal, "remove from history"),
                in_history
            );
            terminal
                .draw(|f| draw_download_error(f, "T", "403", false, in_history))
                .unwrap();
            assert_eq!(
                buffer_contains(&terminal, "remove from history"),
                in_history
            );
            assert!(buffer_contains(&terminal, "[esc] back"));
        }
    }

    #[test]
    fn picks_browser_renders_list_and_tabs() {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        let picks = crate::picks::all();
        terminal
            .draw(|f| draw_picks_browser(f, picks, 0, None))
            .unwrap();
        assert!(buffer_contains(&terminal, "[ Editor's Picks ]   History"));
        assert!(buffer_contains(&terminal, "tab switch"));
        assert!(buffer_contains(&terminal, "CITADEL Mountain Outpost"));
        assert!(!buffer_contains(&terminal, "≡ CITADEL"));
        assert!(buffer_contains(&terminal, "≡ TRON: Legacy Reconfigured"));
        assert!(buffer_contains(&terminal, "Ambient Outpost, 2 hours"));
    }

    #[test]
    fn spotify_premium_requirement_is_visible_before_and_at_login() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|f| draw_picks_browser(f, crate::picks::all(), 0, None))
            .unwrap();
        assert!(buffer_contains(&terminal, "Spotify picks need Premium."));
        terminal
            .draw(|f| draw_spotify_login_prompt(f, "no cached login"))
            .unwrap();
        assert!(buffer_contains(
            &terminal,
            "Log in with a Spotify Premium account to play this."
        ));
        // Shown to first-time users too, who have no login to expire.
        assert!(!buffer_contains(&terminal, "expired"));
        assert!(!buffer_contains(&terminal, "log in again"));
    }

    #[test]
    fn picks_browser_scrolls_to_selection_at_80x24() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let picks = crate::picks::all();
        terminal
            .draw(|f| draw_picks_browser(f, picks, picks.len() - 1, None))
            .unwrap();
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

    #[test]
    fn history_browser_marks_collection_rows_with_glyph() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let row = |title: &str, kind: RecordKind| HistoryRow {
            track_key: title.to_string(),
            replay_target: title.to_string(),
            title: title.to_string(),
            platform: "Spotify".into(),
            is_favorite: false,
            play_count: 1,
            total_play_seconds: 0,
            first_played_at: 0,
            last_played_at: 0,
            last_played_computer: String::new(),
            kind,
        };
        let panel = HistoryPanelState {
            rows: vec![
                row("Destiny Original Soundtrack", RecordKind::Collection),
                row("The Path", RecordKind::Track),
            ],
            selected: 0,
            sort_field: HistorySortField::LastPlayed,
            descending: true,
            pending_delete: false,
            ..HistoryPanelState::fresh()
        };
        terminal
            .draw(|frame| draw_history_browser(frame, &panel, None))
            .unwrap();
        assert!(buffer_contains(&terminal, "≡ Destiny Original Soundtrack"));
        assert!(buffer_contains(&terminal, "The Path"));
        assert!(!buffer_contains(&terminal, "≡ The Path"));
    }

    #[test]
    fn history_table_marks_cached_missing_and_not_applicable_rows() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let row = |title: &str, replay_target: &str, platform: &str| HistoryRow {
            track_key: title.to_string(),
            replay_target: replay_target.to_string(),
            title: title.to_string(),
            platform: platform.into(),
            is_favorite: false,
            play_count: 1,
            total_play_seconds: 0,
            first_played_at: 0,
            last_played_at: 0,
            last_played_computer: String::new(),
            kind: RecordKind::Track,
        };
        let mut panel = HistoryPanelState {
            cached_ids: HashSet::from(["onDisk".to_string()]),
            ..HistoryPanelState::fresh()
        };
        panel.all_rows = vec![
            row("Cached One", "https://www.youtube.com/watch?v=onDisk", "YouTube"),
            row("Missing One", "https://www.youtube.com/watch?v=gone", "YouTube"),
            row("Streamed", "spotify:track:abc", "Spotify"),
        ];
        panel.rows = panel.all_rows.clone();

        assert_eq!(panel.cache_state(&panel.rows[0]), CacheState::Cached);
        assert_eq!(panel.cache_state(&panel.rows[1]), CacheState::NotCached);
        assert_eq!(panel.cache_state(&panel.rows[2]), CacheState::NotApplicable);

        terminal
            .draw(|frame| draw_history_browser(frame, &panel, None))
            .unwrap();
        assert!(buffer_contains(&terminal, "●"), "cached rows get a filled dot");
        assert!(buffer_contains(&terminal, "○"), "missing rows get a hollow dot");
    }

    #[test]
    fn cached_only_filter_hides_uncached_rows_and_keeps_selection_valid() {
        let row = |title: &str, replay_target: &str| HistoryRow {
            track_key: title.to_string(),
            replay_target: replay_target.to_string(),
            title: title.to_string(),
            platform: "YouTube".into(),
            is_favorite: false,
            play_count: 1,
            total_play_seconds: 0,
            first_played_at: 0,
            last_played_at: 0,
            last_played_computer: String::new(),
            kind: RecordKind::Track,
        };
        let mut panel = HistoryPanelState {
            cached_ids: HashSet::from(["onDisk".to_string()]),
            ..HistoryPanelState::fresh()
        };
        panel.all_rows = vec![
            row("Missing One", "https://www.youtube.com/watch?v=gone"),
            row("Cached One", "https://www.youtube.com/watch?v=onDisk"),
        ];
        panel.rows = panel.all_rows.clone();
        panel.selected = 1;

        panel.toggle_cached_only();
        assert_eq!(panel.rows.len(), 1);
        assert_eq!(panel.rows[0].title, "Cached One");
        assert_eq!(panel.selected, 0, "the selected row followed the filter");

        panel.toggle_cached_only();
        assert_eq!(panel.rows.len(), 2);
        assert_eq!(
            panel.rows[panel.selected].title,
            "Cached One",
            "and stayed selected on the way back"
        );
    }

    #[test]
    fn selection_is_clamped_when_the_filter_empties_the_list() {
        let mut panel = HistoryPanelState::fresh();
        panel.all_rows = vec![HistoryRow {
            track_key: "a".into(),
            replay_target: "https://www.youtube.com/watch?v=gone".into(),
            title: "Missing".into(),
            platform: "YouTube".into(),
            is_favorite: false,
            play_count: 1,
            total_play_seconds: 0,
            first_played_at: 0,
            last_played_at: 0,
            last_played_computer: String::new(),
            kind: RecordKind::Track,
        }];
        panel.rows = panel.all_rows.clone();

        panel.toggle_cached_only();
        assert!(panel.rows.is_empty());
        assert_eq!(panel.selected, 0);

        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| draw_history_browser(frame, &panel, None))
            .unwrap();
        assert!(
            buffer_contains(&terminal, "Nothing is cached on disk"),
            "an empty filtered list must not claim nothing has ever played"
        );
        assert!(!buffer_contains(&terminal, "No songs played yet"));
    }

    #[test]
    fn header_hints_are_not_truncated_on_a_narrow_terminal() {
        // 100 columns: the hints used to share one line with the title, which
        // ran 139+ chars with the filter active and clipped off the tail.
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut panel = HistoryPanelState::fresh();
        panel.all_rows = vec![HistoryRow {
            track_key: "a".into(),
            replay_target: "https://www.youtube.com/watch?v=onDisk".into(),
            title: "Cached One".into(),
            platform: "YouTube".into(),
            is_favorite: false,
            play_count: 1,
            total_play_seconds: 0,
            first_played_at: 0,
            last_played_at: 0,
            last_played_computer: String::new(),
            kind: RecordKind::Track,
        }];
        panel.cached_ids = HashSet::from(["onDisk".to_string()]);
        panel.rows = panel.all_rows.clone();
        // The filter label is what pushed the line over the edge.
        panel.toggle_cached_only();

        terminal
            .draw(|frame| draw_history_browser(frame, &panel, None))
            .unwrap();

        assert!(buffer_contains(&terminal, "filter: cached"));
        for hint in [
            "j/k move",
            "h/l sort",
            "r reverse",
            "c cached",
            "s star",
            "d delete",
            "enter replay",
            "q quit",
        ] {
            assert!(
                buffer_contains(&terminal, hint),
                "hint {hint:?} was clipped at 100 columns"
            );
        }
    }

    #[test]
    fn startup_without_warning_omits_banner() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let state = StartupScreenState {
            status: "loading".into(),
            quip: "warming up".into(),
            frame_count: 0,
            progress: None,
            sync_warning: None,
        };
        terminal.draw(|frame| draw_startup(frame, &state)).unwrap();
        assert!(!buffer_contains(&terminal, "History sync disabled"));
    }

    #[test]
    fn startup_renders_download_progress() {
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        let state = StartupScreenState {
            status: "single track • YouTube • downloading `song`".into(),
            quip: "teaching bytes to moonwalk into the cache".into(),
            frame_count: 12,
            progress: Some(StartupProgressState {
                label: "downloading audio".into(),
                progress: Some(DownloadProgress {
                    downloaded_bytes: Some(1_048_576),
                    total_bytes: Some(4_194_304),
                    speed_bytes_per_sec: Some(524_288),
                    eta_seconds: Some(6),
                }),
            }),
            sync_warning: None,
        };
        terminal.draw(|frame| draw_startup(frame, &state)).unwrap();
        assert!(buffer_contains(&terminal, "downloading audio"));
        assert!(buffer_contains(&terminal, "25%"));
        assert!(buffer_contains(&terminal, "1.0 MB / 4.0 MB"));
        assert!(buffer_contains(&terminal, "512.0 KB/s"));
        assert!(buffer_contains(&terminal, "eta 0:06"));
    }
}
