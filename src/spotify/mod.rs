//! Spotify playback via librespot.
//!
//! Spotify exposes no downloadable audio, so unlike the yt-dlp-backed services
//! we can't cache an MP3 and play it as a `File`. The only way to play a full
//! track is librespot, which authenticates as a Spotify Connect device
//! (Premium required) and decodes the DRM Ogg/Vorbis stream in-process. The
//! decoded PCM is bridged into rodio by [`sink`].
//!
//! A single authenticated [`Session`] is shared (lazily initialised) between
//! metadata resolution and playback. Credentials come from an OAuth login run
//! once via `looper spotify login`.

mod login;
mod search;
mod sink;

pub use login::{start_login, LoginPhase};
pub use search::{artist_albums, is_artist_uri, search, Discography, SearchItem, SearchResults};

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use color_eyre::eyre::{eyre, Result, WrapErr};
use stream_download::http::reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE};
use stream_download::http::reqwest::{Client as HttpClient, Method};

use librespot_core::authentication::Credentials;
use librespot_core::cache::Cache;
use librespot_core::config::SessionConfig;
use librespot_core::session::Session;
use librespot_core::spotify_uri::SpotifyUri;
use librespot_metadata::audio::AudioItem;
use librespot_metadata::{Album, Metadata, Playlist, Track};
use librespot_playback::config::{Bitrate, PlayerConfig};
use librespot_playback::mixer::NoOpVolume;
use librespot_playback::player::{Player, PlayerEvent};
use tokio::runtime::Runtime;

use crate::playback_input::PlaybackInput;
use crate::plugin::TrackInfo;

use sink::{SpotifySource, SPOTIFY_CHANNELS, SPOTIFY_SAMPLE_RATE};

/// Loopback address librespot's OAuth flow redirects to after browser consent.
const OAUTH_REDIRECT_URI: &str = "http://127.0.0.1:8898/login";
/// 1 GiB on-disk cache of encrypted audio chunks. Looping a single track then
/// replays from disk instead of re-fetching from the network each loop.
const AUDIO_CACHE_BYTES: u64 = 1024 * 1024 * 1024;

/// True for both share URLs (`https://open.spotify.com/...`) and `spotify:` URIs.
pub fn is_spotify_url(url: &str) -> bool {
    let url = url.trim();
    url.starts_with("spotify:") || url.contains("open.spotify.com")
}

/// Run the OAuth browser flow and cache reusable credentials (CLI path;
/// the TUI drives [`start_login`] itself).
pub fn login() -> Result<()> {
    let handle = start_login();
    loop {
        match handle.phases.recv() {
            Ok(LoginPhase::WaitingForBrowser { auth_url }) => {
                println!("Opening your browser to authorize looper with Spotify...");
                println!("If it doesn't open, browse to:\n{auth_url}");
            }
            Ok(LoginPhase::Connecting) => println!("Connecting to Spotify..."),
            Ok(LoginPhase::Done(Ok(username))) => {
                println!(
                    "Logged in to Spotify as {username}. Credentials cached — you won't need to do this again."
                );
                return Ok(());
            }
            Ok(LoginPhase::Done(Err(message))) => return Err(eyre!(message)),
            Err(_) => return Err(eyre!("Spotify login stopped unexpectedly")),
        }
    }
}

/// Prefix of looper's own "song radio" target. Spotify has no URI for this; we
/// keep the seed track in the target (rather than the generated playlist) so a
/// radio flows through the normal replay rail and stays replayable from history.
const RADIO_PREFIX: &str = "spotify:radio:";

/// The [`resolve`] target that plays the radio seeded by `track_uri`.
pub fn radio_target(track_uri: &str) -> Option<String> {
    let id = track_uri.strip_prefix("spotify:track:")?;
    Some(format!("{RADIO_PREFIX}{id}"))
}

/// Add a track to the user's Liked Songs. Blocks on the network.
///
/// INTERNAL ENDPOINT, COULD BREAK: `/collection/v2/write` is the private API
/// Spotify's own clients sync their library with. It is undocumented, and
/// Spotify can change or block it without notice.
///
/// Where it comes from: the message schema is `collection2v2.proto` in the
/// `librespot-protocol` crate, extracted from the Spotify 1.2.52.442 Windows
/// client. librespot itself never calls the endpoint; the path, content type,
/// and `collection` set name were confirmed by testing against a live account
/// (2026-12-16). The public Web API isn't an option here because it rejects
/// librespot-session tokens. If likes start failing, look here first.
pub fn like_track(track_uri: &str) -> Result<()> {
    const PROTO_TYPE: HeaderValue =
        HeaderValue::from_static("application/vnd.collection-v2.spotify.proto");
    let ctx = ctx()?;
    let session = session()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let body = like_request(&session.username(), track_uri, now);
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, PROTO_TYPE);
    headers.insert(ACCEPT, PROTO_TYPE);
    ctx.runtime
        .block_on(session.spclient().request(
            &Method::POST,
            "/collection/v2/write",
            Some(headers),
            Some(&body),
        ))
        .map_err(|e| eyre!("failed to like the song on Spotify: {e}"))?;
    Ok(())
}

/// Protobuf-encode a collection `WriteRequest` adding one track.
fn like_request(username: &str, track_uri: &str, now: Duration) -> Vec<u8> {
    let mut item = Vec::new();
    put_bytes(&mut item, 1, track_uri.as_bytes()); // uri
    item.push(2 << 3); // added_at
    put_varint(&mut item, now.as_secs());

    let mut request = Vec::new();
    put_bytes(&mut request, 1, username.as_bytes());
    put_bytes(&mut request, 2, b"collection"); // set
    put_bytes(&mut request, 3, &item); // items
    let update_id = format!("{:016x}", now.as_nanos() as u64);
    put_bytes(&mut request, 4, update_id.as_bytes()); // client_update_id
    request
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn put_bytes(out: &mut Vec<u8>, field: u8, bytes: &[u8]) {
    out.push(field << 3 | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// Ask Spotify for the playlist it generates as a track's radio.
///
/// INTERNAL ENDPOINT, COULD BREAK: librespot's `get_radio_for_track` calls the
/// undocumented `/inspiredby-mix/v2/seed_to_playlist`, and Spotify can change
/// it without notice.
async fn radio_playlist(session: &Session, track_id: &str) -> Result<SpotifyUri> {
    let seed = SpotifyUri::from_uri(&format!("spotify:track:{track_id}"))
        .map_err(|e| eyre!("invalid Spotify radio seed: {e}"))?;
    let body = session
        .spclient()
        .get_radio_for_track(&seed)
        .await
        .map_err(|e| eyre!("failed to fetch Spotify radio: {e}"))?;
    parse_radio_response(&body)
}

fn parse_radio_response(body: &[u8]) -> Result<SpotifyUri> {
    let json: serde_json::Value =
        serde_json::from_slice(body).wrap_err("unexpected Spotify radio response")?;
    let uri = json["mediaItems"][0]["uri"]
        .as_str()
        .ok_or_else(|| eyre!("Spotify has no radio for this song"))?;
    parse_uri(uri)
}

/// Resolve a Spotify URL/URI to playable tracks: a single track, or every
/// track of a playlist, album, or song radio (see [`radio_target`]).
pub fn resolve(url: &str) -> Result<Vec<TrackInfo>> {
    let ctx = ctx()?;
    let (uri, session) = match url.trim().strip_prefix(RADIO_PREFIX) {
        Some(track_id) => {
            let session = session()?;
            let uri = ctx.runtime.block_on(radio_playlist(&session, track_id))?;
            (uri, session)
        }
        None => (parse_uri(url)?, session()?),
    };
    match &uri {
        SpotifyUri::Track { .. } => {
            let info = ctx.runtime.block_on(async {
                let track = Track::get(&session, &uri)
                    .await
                    .map_err(|e| eyre!("failed to fetch Spotify track metadata: {e}"))?;
                let track_uri = uri
                    .to_uri()
                    .map_err(|e| eyre!("failed to build Spotify track URI: {e}"))?;
                ensure_track_available(&session, &uri).await?;
                let thumbnail = download_cover(&HttpClient::new(), &track, &art_dir()?, 0).await;
                Ok::<_, color_eyre::eyre::Report>(track_info(track, track_uri, None, thumbnail))
            })?;
            Ok(vec![info])
        }
        SpotifyUri::Playlist { .. } => {
            let tracks = ctx.runtime.block_on(async {
                let playlist = Playlist::get(&session, &uri)
                    .await
                    .map_err(|e| eyre!("failed to fetch Spotify playlist: {e}"))?;
                let name = Some(playlist.name().to_string());
                let uris: Vec<SpotifyUri> = playlist.tracks().cloned().collect();
                fetch_track_infos(&session, uris, name).await
            })?;
            ensure_nonempty(tracks, "playlist")
        }
        SpotifyUri::Album { .. } => {
            let tracks = ctx.runtime.block_on(async {
                let album = Album::get(&session, &uri)
                    .await
                    .map_err(|e| eyre!("failed to fetch Spotify album: {e}"))?;
                let name = Some(album.name.clone());
                let uris: Vec<SpotifyUri> = album.tracks().cloned().collect();
                fetch_track_infos(&session, uris, name).await
            })?;
            ensure_nonempty(tracks, "album")
        }
        _ => Err(eyre!(
            "unsupported Spotify link — pass a track, playlist, or album URL"
        )),
    }
}

/// Build a `TrackInfo` from track metadata and its canonical URI. The URI is
/// both the playback target and the history identity (it's a valid replay URL).
/// `collection` is the playlist/album name this track came from, if any;
/// `thumbnail_path` is its downloaded album cover, if any.
fn track_info(
    track: Track,
    track_uri: String,
    collection: Option<String>,
    thumbnail_path: Option<PathBuf>,
) -> TrackInfo {
    let artist = if track.artists.is_empty() {
        None
    } else {
        Some(
            track
                .artists
                .iter()
                .map(|a| a.name.clone())
                .collect::<Vec<_>>()
                .join(", "),
        )
    };
    let album = Some(track.album.name.clone()).filter(|name| !name.is_empty());
    let album_uri = track.album.id.to_uri().ok();
    TrackInfo {
        title: track.name,
        duration_secs: Some((track.duration.max(0) as f64) / 1000.0),
        playback: PlaybackInput::spotify(track_uri.clone()),
        source_url: Some(track_uri),
        pending_download: None,
        service: Some("Spotify".to_string()),
        thumbnail_path,
        is_live: false,
        collection,
        artist,
        album,
        album_uri,
    }
}

/// Fetch metadata (and album art) for many track URIs, preserving order. Runs
/// in bounded concurrent batches so a large playlist resolves quickly without
/// firing hundreds of simultaneous requests. Tracks that fail to fetch are
/// dropped. `collection` (the playlist/album name) is stamped onto every track.
async fn fetch_track_infos(
    session: &Session,
    uris: Vec<SpotifyUri>,
    collection: Option<String>,
) -> Result<Vec<TrackInfo>> {
    const CONCURRENCY: usize = 16;
    let client = HttpClient::new();
    let art = art_dir()?;
    let mut infos: Vec<Option<TrackInfo>> = (0..uris.len()).map(|_| None).collect();
    let mut base = 0;
    for chunk in uris.chunks(CONCURRENCY) {
        let mut set = tokio::task::JoinSet::new();
        for (offset, uri) in chunk.iter().enumerate() {
            let session = session.clone();
            let client = client.clone();
            let art = art.clone();
            let collection = collection.clone();
            let uri = uri.clone();
            let position = base + offset;
            set.spawn(async move {
                let info = match Track::get(&session, &uri).await {
                    Ok(track) => match uri.to_uri() {
                        Ok(track_uri) => {
                            let thumbnail = download_cover(&client, &track, &art, position).await;
                            Some(track_info(track, track_uri, collection, thumbnail))
                        }
                        Err(_) => None,
                    },
                    Err(_) => None,
                };
                (position, info)
            });
        }
        while let Some(joined) = set.join_next().await {
            if let Ok((position, Some(info))) = joined {
                infos[position] = Some(info);
            }
        }
        base += chunk.len();
    }
    Ok(infos.into_iter().flatten().collect())
}

/// Download a track's album cover (the largest size) from Spotify's public
/// image CDN into the art cache, returning its path. Covers are keyed by file
/// ID, so tracks sharing an album reuse one cached file. Best-effort: any
/// failure yields `None` (art is optional).
async fn download_cover(
    client: &HttpClient,
    track: &Track,
    art_dir: &Path,
    temp_tag: usize,
) -> Option<PathBuf> {
    let cover = track.album.covers.iter().max_by_key(|image| image.width)?;
    let hex = cover.id.to_base16().ok()?;
    let target = art_dir.join(format!("{hex}.jpg"));
    if target.exists() {
        return Some(target);
    }
    let url = format!("https://i.scdn.co/image/{hex}");
    let bytes = client
        .get(url)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .bytes()
        .await
        .ok()?;
    // Write to a per-task temp file then atomically rename, so concurrent
    // downloads of the same shared album cover can't corrupt the target.
    let temp = art_dir.join(format!("{hex}.{temp_tag}.tmp"));
    std::fs::write(&temp, &bytes).ok()?;
    std::fs::rename(&temp, &target).ok()?;
    Some(target)
}

/// Error if a track won't play for this account. librespot computes
/// availability against the account's country and follows relinked
/// alternatives, so this matches the player's own verdict: unavailable with no
/// playable alternative. Surfacing it as an error lets the caller show the
/// "track unavailable" modal instead of playing silence. Used only for a single
/// directly-requested track; playlist/album tracks are dropped at resolve.
async fn ensure_track_available(session: &Session, uri: &SpotifyUri) -> Result<()> {
    let item = AudioItem::get_file(session, uri.clone())
        .await
        .map_err(|_| {
            eyre!("this Spotify track couldn't be loaded (it may be removed or region-locked)")
        })?;
    let has_alternative = item
        .alternatives
        .as_ref()
        .is_some_and(|alts| !alts.is_empty());
    if item.availability.is_err() && !has_alternative {
        return Err(eyre!(
            "this Spotify track is unavailable (removed or region-locked)"
        ));
    }
    Ok(())
}

fn art_dir() -> Result<PathBuf> {
    let dir = crate::plugin::cache_dir_path()?.join("spotify").join("art");
    std::fs::create_dir_all(&dir).wrap_err("failed to create Spotify art cache directory")?;
    Ok(dir)
}

fn ensure_nonempty(tracks: Vec<TrackInfo>, kind: &str) -> Result<Vec<TrackInfo>> {
    if tracks.is_empty() {
        Err(eyre!("Spotify {kind} has no playable tracks"))
    } else {
        Ok(tracks)
    }
}

/// Active librespot playback. Dropping it stops the track and tears down the
/// end-of-track loop listener, releasing the `Player` it kept alive.
pub struct SpotifyPlayback {
    player: Arc<Player>,
    listener: tokio::task::AbortHandle,
}

impl Drop for SpotifyPlayback {
    fn drop(&mut self) {
        self.player.stop();
        self.listener.abort();
    }
}

/// Start playing a track. Returns the rodio source to append, a handle that
/// keeps playback alive, and the stream's PCM format + track duration.
pub fn open_playback(
    track_uri: &str,
    repeat: bool,
) -> Result<(SpotifySource, SpotifyPlayback, u32, u16, Option<Duration>)> {
    let ctx = ctx()?;
    let session = session()?;
    let uri =
        SpotifyUri::from_uri(track_uri).map_err(|e| eyre!("invalid Spotify track URI: {e}"))?;
    let (spotify_sink, source, end_signal) = sink::bridge();

    let (player, duration, listener) = ctx.runtime.block_on(async move {
        let duration = match Track::get(&session, &uri).await {
            Ok(track) => Some(Duration::from_millis(track.duration.max(0) as u64)),
            Err(_) => None,
        };

        let player = Player::new(
            // librespot defaults to 160 kbps. 320 is Premium's lossy maximum and
            // the best librespot can do: it doesn't support Spotify Lossless
            // (librespot-org/librespot#1583).
            PlayerConfig {
                bitrate: Bitrate::Bitrate320,
                ..PlayerConfig::default()
            },
            session,
            Box::new(NoOpVolume),
            move || Box::new(spotify_sink),
        );

        let mut events = player.get_player_event_channel();
        player.load(uri.clone(), true, 0);

        // On end-of-track: in single-track mode (`repeat`) re-load the same
        // track to loop it — the bridge emits silence during the brief reload
        // gap so audio never stops. In playlist mode, signal the source to end
        // so the sink empties and play_loop advances to the next track.
        let listener = {
            let player = player.clone();
            let loop_uri = uri.clone();
            tokio::spawn(async move {
                while let Some(event) = events.recv().await {
                    if matches!(event, PlayerEvent::EndOfTrack { .. }) {
                        if repeat {
                            player.load(loop_uri.clone(), true, 0);
                        } else {
                            end_signal.finish();
                            break;
                        }
                    }
                }
            })
            .abort_handle()
        };

        (player, duration, listener)
    });

    Ok((
        source,
        SpotifyPlayback { player, listener },
        SPOTIFY_SAMPLE_RATE,
        SPOTIFY_CHANNELS,
        duration,
    ))
}

/// Shared librespot runtime plus a session that can be rebuilt on demand. The
/// runtime is created once and never replaced — it hosts every track's player
/// tasks, so dropping it would kill playback. Only the session is swapped when
/// its connection dies.
struct SpotifyCtx {
    runtime: Runtime,
    session: Mutex<Option<Session>>,
}

static CTX: OnceLock<SpotifyCtx> = OnceLock::new();

/// The shared runtime + session slot, created once per process. Does not
/// connect — that happens lazily in [`session`].
fn ctx() -> Result<&'static SpotifyCtx> {
    if let Some(ctx) = CTX.get() {
        return Ok(ctx);
    }
    let ctx = SpotifyCtx {
        runtime: build_runtime()?,
        session: Mutex::new(None),
    };
    // A racing thread may have set it first; that's fine, drop ours.
    let _ = CTX.set(ctx);
    Ok(CTX.get().expect("context was just set"))
}

/// A connected librespot session (a cheap `Arc` clone). Reconnects from cached
/// credentials if the previous session died — e.g. after sleep/wake or a
/// network change — so playback recovers at the next track instead of failing.
/// librespot's core `Session` does not auto-reconnect, so we do it here. Called
/// at each track boundary (resolve / open_playback), never inside an async
/// context, so the blocking reconnect is safe.
fn session() -> Result<Session> {
    let ctx = ctx()?;
    let mut slot = ctx.session.lock().unwrap();
    let needs_connect = slot.as_ref().map_or(true, |session| session.is_invalid());
    if needs_connect {
        *slot = Some(connect_session(&ctx.runtime)?);
    }
    Ok(slot.as_ref().expect("session connected above").clone())
}

/// The cached Spotify login is missing, expired, or revoked. Typed so the TUI
/// can offer re-login instead of the generic "track unavailable" modal.
#[derive(Debug)]
pub struct SpotifyAuthError(pub String);

impl std::fmt::Display for SpotifyAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for SpotifyAuthError {}

/// The auth-failure message if `err`'s chain contains a [`SpotifyAuthError`].
pub fn auth_error(err: &color_eyre::eyre::Report) -> Option<String> {
    err.chain()
        .find_map(|e| e.downcast_ref::<SpotifyAuthError>())
        .map(|e| e.0.clone())
}

/// librespot maps LoginFailed → PermissionDenied and other auth failures →
/// Unauthenticated; those mean the saved login is dead. Everything else
/// (network down, AP unreachable) keeps its generic wording.
fn classify_connect_error(e: librespot_core::Error) -> color_eyre::eyre::Report {
    use librespot_core::error::ErrorKind;
    match e.kind {
        ErrorKind::PermissionDenied | ErrorKind::Unauthenticated => {
            color_eyre::eyre::Report::new(SpotifyAuthError(format!(
                "Spotify rejected the saved login: {e}"
            )))
        }
        _ => eyre!("failed to connect to Spotify: {e}"),
    }
}

/// Connect a fresh session from cached OAuth credentials. Auth failures
/// (missing/expired/revoked credentials) surface as [`SpotifyAuthError`] so the
/// TUI can offer re-login. `Session::new` calls `Handle::current()`, so it must
/// be built inside the runtime.
fn connect_session(runtime: &Runtime) -> Result<Session> {
    let cache = open_cache()?;
    let credentials = cache.credentials().ok_or_else(|| {
        color_eyre::eyre::Report::new(SpotifyAuthError("not logged in to Spotify".to_string()))
    })?;
    runtime
        .block_on(async move {
            let session = Session::new(SessionConfig::default(), Some(cache));
            session.connect(credentials, true).await.map(|()| session)
        })
        .map_err(classify_connect_error)
}

/// Connect a brand-new session from a fresh OAuth access token, persist
/// reusable credentials into the cache (`store_credentials = true`), and
/// install the session into the shared slot so the next resolve reuses it.
/// Returns the username.
pub(crate) fn connect_with_token(access_token: String) -> Result<String> {
    let ctx = ctx()?;
    let cache = open_cache()?;
    let session = ctx
        .runtime
        .block_on(async move {
            let session = Session::new(SessionConfig::default(), Some(cache));
            session
                .connect(Credentials::with_access_token(access_token), true)
                .await
                .map(|()| session)
        })
        .map_err(|e| eyre!("Spotify login failed (Premium required): {e}"))?;
    let username = session.username();
    *ctx.session.lock().unwrap() = Some(session);
    Ok(username)
}

fn open_cache() -> Result<Cache> {
    let dir = crate::plugin::cache_dir_path()?.join("spotify");
    let audio_dir = dir.join("audio");
    std::fs::create_dir_all(&audio_dir).wrap_err("failed to create Spotify cache directory")?;
    Cache::new(
        Some(dir.clone()),
        Some(dir),
        Some(audio_dir),
        Some(AUDIO_CACHE_BYTES),
    )
    .map_err(|e| eyre!("failed to open Spotify cache: {e}"))
}

fn build_runtime() -> Result<Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .wrap_err("failed to create Spotify async runtime")
}

/// Accepts `spotify:track:<id>` URIs and `https://open.spotify.com/<type>/<id>`
/// share URLs (including `/intl-xx/` locale prefixes and `?si=` query strings).
fn parse_uri(url: &str) -> Result<SpotifyUri> {
    let url = url.trim();
    if url.starts_with("spotify:") {
        return SpotifyUri::from_uri(url).map_err(|e| eyre!("invalid Spotify URI: {e}"));
    }
    if let Some(rest) = url.split("open.spotify.com/").nth(1) {
        let path = rest.split(['?', '#']).next().unwrap_or("");
        let segments: Vec<&str> = path
            .split('/')
            .filter(|s| !s.is_empty() && !s.starts_with("intl-"))
            .collect();
        if segments.len() >= 2 {
            let uri = format!("spotify:{}:{}", segments[0], segments[1]);
            return SpotifyUri::from_uri(&uri)
                .map_err(|e| eyre!("unsupported Spotify URL ({}): {e}", segments[0]));
        }
    }
    Err(eyre!("not a recognized Spotify URL: {url}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_spotify_links() {
        assert!(is_spotify_url("spotify:track:4uLU6hMCjMI75M1A2tKUQC"));
        assert!(is_spotify_url(
            "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=abc"
        ));
        assert!(!is_spotify_url("https://soundcloud.com/artist/track"));
        assert!(!is_spotify_url("/Users/me/music/focus.mp3"));
    }

    #[test]
    fn parses_track_url_to_uri() {
        let uri = parse_uri("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=x").unwrap();
        assert_eq!(
            uri.to_uri().unwrap(),
            "spotify:track:4uLU6hMCjMI75M1A2tKUQC"
        );
    }

    #[test]
    fn parses_intl_prefixed_url() {
        let uri =
            parse_uri("https://open.spotify.com/intl-de/track/4uLU6hMCjMI75M1A2tKUQC").unwrap();
        assert_eq!(
            uri.to_uri().unwrap(),
            "spotify:track:4uLU6hMCjMI75M1A2tKUQC"
        );
    }

    #[test]
    fn classifies_auth_kinds_as_auth_errors() {
        let denied = classify_connect_error(librespot_core::Error::permission_denied("bad creds"));
        assert!(auth_error(&denied).is_some());

        let unauth = classify_connect_error(librespot_core::Error::unauthenticated("token dead"));
        assert!(auth_error(&unauth).is_some());
    }

    #[test]
    fn network_failures_are_not_auth_errors() {
        let network = classify_connect_error(librespot_core::Error::unavailable("no route"));
        assert!(auth_error(&network).is_none());
        assert!(network.to_string().contains("failed to connect to Spotify"));
    }

    #[test]
    fn auth_error_carries_its_message() {
        let report = color_eyre::eyre::Report::new(SpotifyAuthError("not logged in".into()));
        assert_eq!(auth_error(&report).as_deref(), Some("not logged in"));
    }

    #[test]
    fn like_request_encodes_the_collection_write() {
        let body = like_request("kev", "spotify:track:x", Duration::from_secs(300));
        let mut expected = vec![0x0a, 3];
        expected.extend(b"kev");
        expected.extend([0x12, 10]);
        expected.extend(b"collection");
        expected.extend([0x1a, 20, 0x0a, 15]);
        expected.extend(b"spotify:track:x");
        expected.extend([0x10, 0xac, 0x02]); // 300 as a varint
        expected.extend([0x22, 16]);
        assert_eq!(&body[..expected.len()], &expected[..]);
        assert_eq!(body.len(), expected.len() + 16);
    }

    #[test]
    fn radio_target_keeps_the_seed_track() {
        let target = radio_target("spotify:track:4uLU6hMCjMI75M1A2tKUQC").unwrap();
        assert_eq!(target, "spotify:radio:4uLU6hMCjMI75M1A2tKUQC");
        assert!(is_spotify_url(&target));
        assert_eq!(radio_target("https://soundcloud.com/a/b"), None);
    }

    #[test]
    fn radio_response_yields_its_playlist() {
        let body = br#"{"total":1,"mediaItems":[{"uri":"spotify:playlist:37i9dQZF1DXcBWIGoYBM5M"}]}"#;
        assert!(matches!(
            parse_radio_response(body).unwrap(),
            SpotifyUri::Playlist { .. }
        ));
        let empty = parse_radio_response(br#"{"total":0,"mediaItems":[]}"#).unwrap_err();
        assert!(empty.to_string().contains("no radio"));
    }

    /// Needs network and a cached `looper spotify login`.
    #[test]
    #[ignore]
    fn live_radio_and_album_resolve() {
        let seed = "spotify:track:4uLU6hMCjMI75M1A2tKUQC";
        let radio = resolve(&radio_target(seed).unwrap()).unwrap();
        assert!(radio.len() > 1);
        println!("radio: {:?} ({} tracks)", radio[0].collection, radio.len());
        let track = resolve(seed).unwrap().remove(0);
        let album = resolve(track.album_uri.as_deref().unwrap()).unwrap();
        println!("album: {:?} ({} tracks)", album[0].collection, album.len());
        assert_eq!(album[0].collection, track.album);
    }

    #[test]
    fn parses_playlist_and_album_urls() {
        assert!(matches!(
            parse_uri("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M").unwrap(),
            SpotifyUri::Playlist { .. }
        ));
        assert!(matches!(
            parse_uri("https://open.spotify.com/album/4aawyAB9vmqN3uQ7FjRGTy?si=x").unwrap(),
            SpotifyUri::Album { .. }
        ));
    }
}
