use color_eyre::eyre::Result;
use std::sync::mpsc;
use structopt::StructOpt;

mod audio;
mod cache;
mod download;
#[cfg(target_os = "macos")]
mod macos_runloop;
mod media_controls;
mod palette;
mod picks;
mod play_loop;
mod playback_input;
mod plugin;
mod quips;
mod schema;
mod spotify;
mod startup_logo;
mod storage;
mod tui;
use play_loop::{browse_history, play_file, PlaybackContext};

/// A CLI audio looper with a TUI visualizer — play local files, YouTube,
/// SoundCloud, or HypeM tracks and playlists on repeat so you can stay in the zone.
///
/// Run `looper` with no arguments to pick something from Editor's Picks, or press
/// Tab there to browse your playback history.
///
/// Requires yt-dlp and ffmpeg for remote playback.
///
/// Visit https://kbr.sh/looper for more!
#[derive(StructOpt, Debug)]
#[structopt(
    name = "looper",
    after_help = "\
EXAMPLES:
    Open Editor's Picks and your playback history (default):
        looper

    Play a local audio file on loop:
        looper play --url ~/music/focus.mp3

    Play a YouTube video on loop:
        looper play --url https://www.youtube.com/watch?v=dQw4w9WgXcQ

    Play an entire YouTube playlist:
        looper play --url https://www.youtube.com/playlist?list=PLrAXtmErZgOeiKm4sgNOknGvNjby9efdf

    Play a SoundCloud track:
        looper play --url https://soundcloud.com/artist/track-name

    Play a HypeM track:
        looper play --url https://hypem.com/track/2d8a0/

    Play the r/listentothis subreddit (via a YouTube mirror):
        looper play --url r/listentothis

    Inspect or clear the downloaded audio cache:
        looper cache list
        looper cache delete all

SUPPORTED SOURCES:
    Local files    .mp3, .wav, .flac, .ogg, and other formats supported by symphonia
    YouTube        Single videos and playlists
    SoundCloud     Single tracks and playlists/sets
    HypeM          Individual tracks
    r/listentothis Weekly top posts, via a YouTube mirror playlist

PLAYBACK BEHAVIOR:
    Single track   Loops forever until you quit
    Playlist       Plays each track once, then loops the whole playlist

TUI CONTROLS:
    q / Ctrl-C     Quit
    Space          Pause / resume
    Left / Right   Seek backward / forward 5 seconds (local/cached)
    - / +          Volume down / up (persisted per machine)
    n              Next track (playlist mode)
    b              Previous track (playlist mode)
    f              Toggle fullscreen visualizer
    s              Toggle favorite
    p / Esc        Toggle history panel

  macOS only — media keys (works while TUI is in the background):
    Play/Pause     Toggle pause
    Next           Skip to next track in playlist
    Previous       Skip to previous track in playlist
    Track info also appears in the system Now Playing widget
    (Control Center, lock screen, AirPods controls).

  Editor's Picks (what `looper` opens on):
    j / k          Navigate up / down
    Enter          Play selected pick (Spotify picks need Premium)
    Tab            Switch between Editor's Picks and History

  History panel:
    j / k          Navigate up / down
    h / l          Change sort column
    r              Reverse sort order
    c              Show only tracks cached on disk
    s              Toggle favorite
    d              Delete selected row
    Enter          Replay selected track

    A ● marks a track whose audio is cached, ○ one that would be downloaded.
    Sources that never cache (Spotify, local files) show neither.
    Manage the cache with `looper cache list` / `looper cache delete`."
)]
struct Opt {
    #[structopt(subcommand)]
    cmd: Option<Command>,
}

#[derive(StructOpt, Debug)]
enum Command {
    /// Play a local file or remote URL on loop
    ///
    /// Accepts local file paths, YouTube URLs (videos and playlists),
    /// SoundCloud URLs (tracks and playlists), and HypeM track URLs.
    ///
    /// Remote tracks are cached locally after the first download.
    /// Playlists are prefetched in the background for gapless playback.
    #[structopt(after_help = "\
EXAMPLES:
    looper play --url ~/music/focus.mp3
    looper play --url https://www.youtube.com/watch?v=dQw4w9WgXcQ
    looper play --url https://soundcloud.com/artist/track-name")]
    Play {
        /// Path to a local audio file or a remote URL (YouTube, SoundCloud, HypeM),
        /// or r/listentothis
        #[structopt(short, long)]
        url: String,
    },
    /// Configure looper settings
    Config {
        #[structopt(subcommand)]
        cmd: ConfigCmd,
    },
    /// Manage Spotify access (Premium account required)
    Spotify {
        #[structopt(subcommand)]
        cmd: SpotifyCmd,
    },
    /// Inspect and clear the downloaded audio cache
    #[structopt(after_help = "\
EXAMPLES:
    looper cache list
    looper cache delete xAR6N9N8e6U
    looper cache delete all --yes")]
    Cache {
        #[structopt(subcommand)]
        cmd: CacheCmd,
    },
}

#[derive(StructOpt, Debug)]
enum SpotifyCmd {
    /// Authorize looper with your Spotify account via your browser.
    ///
    /// Run this once. Credentials are cached so future playback needs no
    /// re-login. Requires a Spotify Premium subscription.
    Login,
}

#[derive(StructOpt, Debug)]
enum CacheCmd {
    /// List every downloaded track, newest first, with its size on disk
    List,
    /// Delete one cached track by id (from `cache list`) or URL, or `all`
    Delete {
        /// A cache id, the URL the track was played from, or `all`
        target: String,
        /// Skip the confirmation prompt when deleting everything
        #[structopt(short = "y", long = "yes")]
        yes: bool,
    },
}

#[derive(StructOpt, Debug)]
enum ConfigCmd {
    /// Set a configuration value
    Set {
        #[structopt(subcommand)]
        key: ConfigKey,
    },
    /// Show current configuration
    Show,
}

#[derive(StructOpt, Debug)]
enum ConfigKey {
    /// Set a folder to replicate looper.sqlite3 to (e.g. iCloud Drive, Dropbox).
    /// looper always reads and writes a fast local copy in the platform data
    /// directory; on startup it pulls from this folder if it has newer
    /// activity, and on quit it pushes the local copy back. By default no
    /// replication runs. Run once per machine.
    SyncFolder { path: String },
}

fn main() -> Result<()> {
    color_eyre::install()?;
    let opt = Opt::from_args();

    if let Err(err) = run_app(opt) {
        print_fatal(&err);
        std::process::exit(1);
    }
    Ok(())
}

fn print_fatal(err: &color_eyre::Report) {
    if is_disk_full_error(err) {
        eprintln!("looper: your disk is full (or the drive hit an I/O error).");
        eprintln!("Free up some space and try again.");
    } else {
        eprintln!("{err:?}");
    }
}

#[cfg(target_os = "macos")]
fn run_app(opt: Opt) -> Result<()> {
    // On macOS, MPRemoteCommandCenter callbacks dispatch from the main thread's
    // AppKit run loop. Create the media session here, then move the TUI work
    // onto a worker thread. The main thread runs NSApp.run() until the worker
    // exits the process.
    let (session, cmd_rx) = match media_controls::MediaSession::start() {
        Ok((s, rx)) => (Some(s), rx),
        Err(err) => {
            eprintln!("looper: media controls unavailable: {err}");
            (None, mpsc::channel::<play_loop::KeyCommand>().1)
        }
    };
    let media_handle = session.as_ref().map(|s| s.handle());
    // Keep the session alive for the lifetime of the process.
    let _session = session;

    macos_runloop::run_with_tui_thread(move || {
        let ctx = PlaybackContext {
            cmd_rx: &cmd_rx,
            media: media_handle.clone(),
        };
        let result = match opt.cmd {
            Some(Command::Play { url }) => play_file(&url, ctx),
            Some(Command::Config { cmd }) => cmd_config(cmd),
            Some(Command::Spotify { cmd }) => cmd_spotify(cmd),
            Some(Command::Cache { cmd }) => cmd_cache(cmd),
            None => browse_history(ctx),
        };
        match result {
            Ok(()) => 0,
            Err(err) => {
                print_fatal(&err);
                1
            }
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn run_app(opt: Opt) -> Result<()> {
    // Linux: souvlaki spawns its own DBus thread; the main thread stays free
    // for the TUI. Windows: deferred (would need a hidden HWND + message pump).
    #[cfg(target_os = "linux")]
    let (session, cmd_rx) = match media_controls::MediaSession::start() {
        Ok((s, rx)) => (Some(s), rx),
        Err(err) => {
            eprintln!("looper: media controls unavailable: {err}");
            (None, mpsc::channel::<play_loop::KeyCommand>().1)
        }
    };
    #[cfg(not(target_os = "linux"))]
    let (session, cmd_rx): (Option<media_controls::MediaSession>, _) =
        (None, mpsc::channel::<play_loop::KeyCommand>().1);

    let media_handle = session.as_ref().map(|s| s.handle());
    let _session = session;

    let ctx = PlaybackContext {
        cmd_rx: &cmd_rx,
        media: media_handle,
    };
    match opt.cmd {
        Some(Command::Play { url }) => play_file(&url, ctx),
        Some(Command::Config { cmd }) => cmd_config(cmd),
        Some(Command::Spotify { cmd }) => cmd_spotify(cmd),
        Some(Command::Cache { cmd }) => cmd_cache(cmd),
        None => browse_history(ctx),
    }
}

fn cmd_spotify(cmd: SpotifyCmd) -> Result<()> {
    match cmd {
        SpotifyCmd::Login => spotify::login(),
    }
}

fn cmd_cache(cmd: CacheCmd) -> Result<()> {
    let cache_dir = plugin::cache_dir_path()?;
    match cmd {
        CacheCmd::List => {
            let entries = cache::scan_in(&cache_dir);
            if entries.is_empty() {
                println!("No downloaded tracks cached in {}.", cache_dir.display());
                return Ok(());
            }
            println!("{}\n", cache_dir.display());
            println!(
                "{:<14}  {:<48}  {:>9}  {}",
                "ID", "TITLE", "SIZE", "AGE"
            );
            let mut total = 0_u64;
            for entry in &entries {
                total += entry.bytes;
                let title = entry
                    .title
                    .clone()
                    .unwrap_or_else(|| "(not in index)".to_string());
                println!(
                    "{:<14}  {:<48}  {:>9}  {}",
                    entry.id,
                    truncate(&title, 48),
                    format_bytes(entry.bytes),
                    format_age(entry.modified),
                );
            }
            println!(
                "\n{} track{} · {} total",
                entries.len(),
                if entries.len() == 1 { "" } else { "s" },
                format_bytes(total)
            );
        }
        CacheCmd::Delete { target, yes } if target == "all" => {
            let entries = cache::scan_in(&cache_dir);
            if entries.is_empty() {
                println!("Nothing to delete — the cache is already empty.");
                return Ok(());
            }
            let total: u64 = entries.iter().map(|entry| entry.bytes).sum();
            if !yes && !confirm(&format!(
                "Delete all {} cached track{} ({})? [y/N] ",
                entries.len(),
                if entries.len() == 1 { "" } else { "s" },
                format_bytes(total)
            ))? {
                println!("Cancelled.");
                return Ok(());
            }
            let (removed, freed) = cache::delete_all_in(&cache_dir)?;
            println!("Deleted {removed} track(s), freed {}.", format_bytes(freed));
        }
        CacheCmd::Delete { target, .. } => {
            // Accept a URL as well as an id, since `cache list` shows both and
            // a URL is what you have on hand after a failed download.
            let id = cache::read_index_in(&cache_dir)
                .id_for_url(&target)
                .or_else(|| cache::youtube_id_from_url(&target))
                .unwrap_or(target);
            match cache::delete_in(&cache_dir, &id)? {
                Some(freed) => println!("Deleted {id}, freed {}.", format_bytes(freed)),
                None => {
                    eprintln!("looper: nothing cached with id '{id}'.");
                    eprintln!("Run `looper cache list` to see what is cached.");
                    std::process::exit(1);
                }
            }
        }
    }
    Ok(())
}

fn confirm(prompt: &str) -> Result<bool> {
    use std::io::Write;
    print!("{prompt}");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "Yes"))
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{kept}…")
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn format_age(modified: Option<std::time::SystemTime>) -> String {
    let Some(elapsed) = modified.and_then(|time| time.elapsed().ok()) else {
        return "-".to_string();
    };
    let secs = elapsed.as_secs();
    match secs {
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

fn cmd_config(cmd: ConfigCmd) -> Result<()> {
    match cmd {
        ConfigCmd::Set {
            key: ConfigKey::SyncFolder { path },
        } => {
            let folder = std::path::Path::new(&path);
            storage::write_sync_folder_config(folder)?;
            println!("Replication folder set to: {path}");
            println!(
                "looper will pull from this folder at startup and push to it on quit.\n\
                 The live DB stays at the platform data directory."
            );
            if is_under_icloud_drive(folder) {
                println!();
                println!(
                    "note: iCloud Drive uploads are async, so a quit on one machine isn't\n\
                     visible on another until iCloud syncs. Running looper on two machines\n\
                     at the same time can produce iCloud conflict copies — close one before\n\
                     opening the other."
                );
            }
        }
        ConfigCmd::Show => {
            match storage::read_sync_folder_config() {
                Some(folder) => println!(
                    "sync_folder = {} (replicated on startup/quit)",
                    folder.display()
                ),
                None => println!("sync_folder = (none — local DB only, no replication)"),
            }
            match storage::read_volume_config() {
                Some(volume) => println!(
                    "volume = {:.0}% (adjust with -/+ during playback)",
                    volume * 100.0
                ),
                None => println!("volume = 100% (default — adjust with -/+ during playback)"),
            }
        }
    }
    Ok(())
}

fn is_disk_full_error(err: &color_eyre::Report) -> bool {
    err.chain().any(|cause| {
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            if io_err.raw_os_error() == Some(libc::ENOSPC) {
                return true;
            }
        }
        let msg = cause.to_string();
        msg.contains("disk I/O error") || msg.contains("No space left on device")
    })
}

fn is_under_icloud_drive(path: &std::path::Path) -> bool {
    let Some(home) = directories::UserDirs::new().map(|d| d.home_dir().to_path_buf()) else {
        return false;
    };
    let icloud = home.join("Library/Mobile Documents/com~apple~CloudDocs");
    path.starts_with(&icloud)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bare_looper_as_history_browser() {
        let opt = Opt::from_iter_safe(["looper"]).expect("bare looper should parse");
        assert!(opt.cmd.is_none());
    }

    #[test]
    fn parses_explicit_play_command() {
        let opt = Opt::from_iter_safe(["looper", "play", "--url", "sound.mp3"])
            .expect("play command should parse");
        assert!(matches!(
            opt.cmd,
            Some(Command::Play { ref url }) if url == "sound.mp3"
        ));
    }

    #[test]
    fn detects_sqlite_disk_io_error_in_chain() {
        use color_eyre::eyre::WrapErr;
        use diesel::result::{DatabaseErrorKind, Error as DieselError};

        let sqlite_err = DieselError::DatabaseError(
            DatabaseErrorKind::Unknown,
            Box::new("disk I/O error".to_string()),
        );
        let report = Err::<(), _>(sqlite_err)
            .wrap_err("failed to load history")
            .unwrap_err();
        assert!(is_disk_full_error(&report));
    }

    #[test]
    fn detects_no_space_left_io_error_in_chain() {
        use color_eyre::eyre::WrapErr;

        let enospc = std::io::Error::from_raw_os_error(libc::ENOSPC);
        let report = Err::<(), _>(enospc)
            .wrap_err("failed to cache track")
            .unwrap_err();
        assert!(is_disk_full_error(&report));
    }

    #[test]
    fn ignores_unrelated_errors() {
        let report = color_eyre::eyre::eyre!("track unavailable");
        assert!(!is_disk_full_error(&report));
    }
}
