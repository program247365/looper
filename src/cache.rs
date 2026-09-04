//! The local audio cache: what is on disk, which history rows map to it, and
//! the operations that inspect and clear it.
//!
//! Cache files are named `<id>.<ext>` by yt-dlp, but a [`HistoryRow`] only
//! knows the replay URL. For YouTube the id is recoverable from the URL; for
//! SoundCloud's download-first fallback it is an internal number that never
//! appears in the URL. So every successful download also records a
//! `source_url -> id` entry in a sidecar `index.json`.
//!
//! The index lives *in* the cache directory on purpose: wiping the cache takes
//! the index with it, leaving no stale state behind. It is machine-local and
//! deliberately stays out of the synced SQLite DB, for the same reason the
//! volume setting does.

use color_eyre::eyre::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::storage::RecordKind;

/// Extensions yt-dlp can leave behind for an audio-only download. `mp3` is
/// what looper asks for; the rest appear if a conversion was skipped.
const AUDIO_EXTENSIONS: &[&str] = &["mp3", "m4a", "opus", "webm", "ogg", "flac", "wav", "aac"];

const INDEX_FILE: &str = "index.json";

/// Whether a history row's audio is on disk. `NotApplicable` is distinct from
/// `NotCached` on purpose: Spotify streams in-process and local files are
/// already where they live, so neither has a cache file to be missing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheState {
    Cached,
    NotCached,
    NotApplicable,
}

/// One cached audio file on disk, joined with whatever the index knows about it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CacheEntry {
    pub id: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub title: Option<String>,
    pub source_url: Option<String>,
    pub service: Option<String>,
    pub modified: Option<SystemTime>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct IndexEntry {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    service: String,
}

/// `source_url -> IndexEntry`. A `BTreeMap` so the file has a stable order and
/// diffs cleanly if anyone ever looks at it.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CacheIndex {
    #[serde(default)]
    entries: BTreeMap<String, IndexEntry>,
}

impl CacheIndex {
    fn id_for(&self, source_url: &str) -> Option<&str> {
        self.entries.get(source_url).map(|entry| entry.id.as_str())
    }

    /// Owned variant for callers that outlive the index, e.g. `cache delete`
    /// resolving a URL the user typed.
    pub fn id_for_url(&self, source_url: &str) -> Option<String> {
        self.id_for(source_url).map(str::to_string)
    }
}

fn index_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join(INDEX_FILE)
}

/// A missing or corrupt index is not an error — it just means nothing is known
/// yet, and the URL-derived fallback still resolves YouTube rows.
pub fn read_index_in(cache_dir: &Path) -> CacheIndex {
    fs::read_to_string(index_path(cache_dir))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_index_in(cache_dir: &Path, index: &CacheIndex) -> Result<()> {
    fs::create_dir_all(cache_dir).wrap_err("failed to create the looper cache directory")?;
    let serialized = serde_json::to_string_pretty(index)?;
    let temp = cache_dir.join(format!("{INDEX_FILE}.tmp"));
    fs::write(&temp, serialized).wrap_err("failed to write the cache index")?;
    fs::rename(&temp, index_path(cache_dir)).wrap_err("failed to replace the cache index")?;
    Ok(())
}

/// Records a completed download so the history browser can tell it is cached
/// and `looper cache list` can name it. Best-effort by design — a failure here
/// must never fail the playback that just succeeded.
pub fn record_in(cache_dir: &Path, source_url: &str, path: &Path, title: &str, service: &str) {
    let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return;
    };
    let mut index = read_index_in(cache_dir);
    index.entries.insert(
        source_url.to_string(),
        IndexEntry {
            id: id.to_string(),
            title: title.to_string(),
            service: service.to_string(),
        },
    );
    let _ = write_index_in(cache_dir, &index);
}

/// File stems of every audio file in the cache. Read once per history refresh
/// so classifying N rows costs one directory scan rather than N stat calls.
pub fn cached_ids_in(cache_dir: &Path) -> HashSet<String> {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return HashSet::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !is_audio_file(&path) {
                return None;
            }
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_string)
        })
        .collect()
}

fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| AUDIO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Every cached audio file, newest first, joined with its index entry.
///
/// The directory is the source of truth for what exists; the index only adds
/// names. A file with no index entry still shows up, identified by its id.
pub fn scan_in(cache_dir: &Path) -> Vec<CacheEntry> {
    let index = read_index_in(cache_dir);
    let by_id: BTreeMap<&str, (&String, &IndexEntry)> = index
        .entries
        .iter()
        .map(|(url, entry)| (entry.id.as_str(), (url, entry)))
        .collect();

    let Ok(dir) = fs::read_dir(cache_dir) else {
        return Vec::new();
    };
    let mut entries: Vec<CacheEntry> = dir
        .flatten()
        .filter_map(|dir_entry| {
            let path = dir_entry.path();
            if !is_audio_file(&path) {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_string();
            let metadata = dir_entry.metadata().ok();
            let known = by_id.get(id.as_str());
            Some(CacheEntry {
                title: known.map(|(_, entry)| entry.title.clone()),
                source_url: known.map(|(url, _)| (*url).clone()),
                service: known.map(|(_, entry)| entry.service.clone()),
                bytes: metadata.as_ref().map(|m| m.len()).unwrap_or(0),
                modified: metadata.and_then(|m| m.modified().ok()),
                id,
                path,
            })
        })
        .collect();
    entries.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id.cmp(&b.id)));
    entries
}

/// Removes one cached track: its audio file, its thumbnail, and its index
/// entry. Returns the bytes reclaimed, or `None` if no such id is cached.
pub fn delete_in(cache_dir: &Path, id: &str) -> Result<Option<u64>> {
    let Some(entry) = scan_in(cache_dir).into_iter().find(|entry| entry.id == id) else {
        return Ok(None);
    };
    let mut freed = entry.bytes;
    fs::remove_file(&entry.path)
        .wrap_err_with(|| format!("failed to delete {}", entry.path.display()))?;

    for ext in ["jpg", "jpeg", "png", "webp"] {
        let art = cache_dir.join(format!("{id}.{ext}"));
        if let Ok(metadata) = fs::metadata(&art) {
            freed += metadata.len();
            let _ = fs::remove_file(&art);
        }
    }

    let mut index = read_index_in(cache_dir);
    index.entries.retain(|_, value| value.id != id);
    let _ = write_index_in(cache_dir, &index);

    Ok(Some(freed))
}

/// Clears every cached track. Returns how many were removed and the bytes
/// reclaimed. Leaves the Spotify subdirectory alone — its album art is not
/// part of the downloadable audio cache.
pub fn delete_all_in(cache_dir: &Path) -> Result<(usize, u64)> {
    let entries = scan_in(cache_dir);
    let mut removed = 0;
    let mut freed = 0;
    for entry in entries {
        if let Some(bytes) = delete_in(cache_dir, &entry.id)? {
            removed += 1;
            freed += bytes;
        }
    }
    Ok((removed, freed))
}

/// The video id in a YouTube URL, if there is one.
///
/// This is the fallback for rows cached before the index existed. It covers
/// only YouTube because that is the only service whose id is visible in its
/// URL — a SoundCloud track cached via the download-first fallback reads as
/// `NotCached` until the next download records it in the index.
pub fn youtube_id_from_url(url: &str) -> Option<String> {
    let stripped = url
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let (host, rest) = stripped.split_once('/')?;
    let host = host.trim_start_matches("www.").trim_start_matches("m.");

    let candidate = match host {
        "youtu.be" => rest.split(['?', '&', '#']).next()?,
        "youtube.com" | "music.youtube.com" => {
            if let Some(short) = rest.strip_prefix("shorts/") {
                short.split(['?', '&', '#']).next()?
            } else if let Some(embed) = rest.strip_prefix("embed/") {
                embed.split(['?', '&', '#']).next()?
            } else {
                let query = rest.split_once('?').map(|(_, query)| query)?;
                query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("v="))
                    .map(|value| value.split('#').next().unwrap_or(value))?
            }
        }
        _ => return None,
    };

    if candidate.is_empty() {
        return None;
    }
    Some(candidate.to_string())
}

/// Classifies one history row. `cached_ids` and `index` come from a single
/// scan so this stays cheap to call per row.
pub fn state_for(
    replay_target: &str,
    kind: RecordKind,
    platform: &str,
    index: &CacheIndex,
    cached_ids: &HashSet<String>,
) -> CacheState {
    // A collection is a URL that expands to many tracks, not one file.
    if kind == RecordKind::Collection {
        return CacheState::NotApplicable;
    }
    // Spotify decodes in-process and local files are already on disk: neither
    // has a cache file whose absence would mean anything.
    if platform.eq_ignore_ascii_case("Spotify") || platform.eq_ignore_ascii_case("Local") {
        return CacheState::NotApplicable;
    }

    let id = index
        .id_for(replay_target)
        .map(str::to_string)
        .or_else(|| youtube_id_from_url(replay_target));

    match id {
        Some(id) if cached_ids.contains(&id) => CacheState::Cached,
        _ => CacheState::NotCached,
    }
}

/// Thin wrappers over the real cache directory, for callers that are not tests.
pub fn cached_ids() -> HashSet<String> {
    crate::plugin::cache_dir_path()
        .map(|dir| cached_ids_in(&dir))
        .unwrap_or_default()
}

pub fn read_index() -> CacheIndex {
    crate::plugin::cache_dir_path()
        .map(|dir| read_index_in(&dir))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("looper-cache-test-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_audio(dir: &Path, id: &str, bytes: usize) -> PathBuf {
        let path = dir.join(format!("{id}.mp3"));
        fs::write(&path, vec![0u8; bytes]).unwrap();
        path
    }

    #[test]
    fn index_round_trips_through_disk() {
        let dir = temp_dir("round-trip");
        let path = write_audio(&dir, "xAR6N9N8e6U", 4);
        record_in(
            &dir,
            "https://www.youtube.com/watch?v=xAR6N9N8e6U",
            &path,
            "Music for Work",
            "YouTube",
        );

        let index = read_index_in(&dir);
        assert_eq!(
            index.id_for("https://www.youtube.com/watch?v=xAR6N9N8e6U"),
            Some("xAR6N9N8e6U")
        );
        assert_eq!(index.id_for("https://example.com/other"), None);
    }

    #[test]
    fn missing_index_reads_as_empty_rather_than_failing() {
        let dir = temp_dir("no-index");
        assert_eq!(read_index_in(&dir).entries.len(), 0);
        fs::write(dir.join("index.json"), "{ not json").unwrap();
        assert_eq!(read_index_in(&dir).entries.len(), 0);
    }

    #[test]
    fn youtube_ids_are_recovered_from_every_url_shape() {
        let cases = [
            ("https://www.youtube.com/watch?v=xAR6N9N8e6U", "xAR6N9N8e6U"),
            ("https://youtube.com/watch?v=xAR6N9N8e6U", "xAR6N9N8e6U"),
            ("https://m.youtube.com/watch?v=xAR6N9N8e6U", "xAR6N9N8e6U"),
            (
                "https://www.youtube.com/watch?v=xAR6N9N8e6U&list=PL123",
                "xAR6N9N8e6U",
            ),
            (
                "https://www.youtube.com/watch?list=PL123&v=xAR6N9N8e6U",
                "xAR6N9N8e6U",
            ),
            ("https://youtu.be/xAR6N9N8e6U", "xAR6N9N8e6U"),
            ("https://youtu.be/xAR6N9N8e6U?t=30", "xAR6N9N8e6U"),
            ("https://www.youtube.com/shorts/xAR6N9N8e6U", "xAR6N9N8e6U"),
            ("https://www.youtube.com/embed/xAR6N9N8e6U", "xAR6N9N8e6U"),
        ];
        for (url, expected) in cases {
            assert_eq!(
                youtube_id_from_url(url).as_deref(),
                Some(expected),
                "failed on {url}"
            );
        }
    }

    #[test]
    fn non_youtube_urls_yield_no_id() {
        assert_eq!(youtube_id_from_url("https://soundcloud.com/a/b"), None);
        assert_eq!(youtube_id_from_url("https://hypem.com/track/2d8a0/"), None);
        assert_eq!(youtube_id_from_url("spotify:track:abc"), None);
        assert_eq!(youtube_id_from_url("https://www.youtube.com/watch"), None);
    }

    #[test]
    fn state_distinguishes_cached_missing_and_not_applicable() {
        let dir = temp_dir("state");
        write_audio(&dir, "xAR6N9N8e6U", 4);
        let ids = cached_ids_in(&dir);
        let index = read_index_in(&dir);

        // Cached: the id is derivable from the URL and the file is on disk.
        assert_eq!(
            state_for(
                "https://www.youtube.com/watch?v=xAR6N9N8e6U",
                RecordKind::Track,
                "YouTube",
                &index,
                &ids
            ),
            CacheState::Cached
        );
        // Downloadable but absent.
        assert_eq!(
            state_for(
                "https://www.youtube.com/watch?v=someOtherId",
                RecordKind::Track,
                "YouTube",
                &index,
                &ids
            ),
            CacheState::NotCached
        );
        // Sources that never produce a cache file.
        for platform in ["Spotify", "Local"] {
            assert_eq!(
                state_for("whatever", RecordKind::Track, platform, &index, &ids),
                CacheState::NotApplicable,
                "{platform} should be n/a"
            );
        }
        // A collection is a URL that expands to many tracks, not one file.
        assert_eq!(
            state_for(
                "https://www.youtube.com/playlist?list=PL123",
                RecordKind::Collection,
                "YouTube",
                &index,
                &ids
            ),
            CacheState::NotApplicable
        );
    }

    #[test]
    fn index_resolves_ids_that_the_url_cannot() {
        let dir = temp_dir("soundcloud");
        let path = write_audio(&dir, "156056499", 4);
        record_in(
            &dir,
            "https://soundcloud.com/artist/track",
            &path,
            "A Track",
            "SoundCloud",
        );

        assert_eq!(
            state_for(
                "https://soundcloud.com/artist/track",
                RecordKind::Track,
                "SoundCloud",
                &read_index_in(&dir),
                &cached_ids_in(&dir)
            ),
            CacheState::Cached
        );
    }

    #[test]
    fn scan_reports_files_with_and_without_index_entries() {
        let dir = temp_dir("scan");
        let named = write_audio(&dir, "known", 10);
        write_audio(&dir, "orphan", 20);
        fs::write(dir.join("known.jpg"), vec![0u8; 5]).unwrap();
        record_in(&dir, "https://example.com/known", &named, "Known", "YouTube");

        let entries = scan_in(&dir);
        assert_eq!(entries.len(), 2, "thumbnails must not count as audio");

        let known = entries.iter().find(|e| e.id == "known").unwrap();
        assert_eq!(known.title.as_deref(), Some("Known"));
        assert_eq!(known.bytes, 10);

        let orphan = entries.iter().find(|e| e.id == "orphan").unwrap();
        assert_eq!(orphan.title, None, "an unindexed file still gets listed");
    }

    #[test]
    fn delete_removes_audio_thumbnail_and_index_entry() {
        let dir = temp_dir("delete-one");
        let path = write_audio(&dir, "known", 10);
        fs::write(dir.join("known.jpg"), vec![0u8; 5]).unwrap();
        record_in(&dir, "https://example.com/known", &path, "Known", "YouTube");

        let freed = delete_in(&dir, "known").unwrap();
        assert_eq!(freed, Some(15), "audio plus thumbnail bytes");
        assert!(!dir.join("known.mp3").exists());
        assert!(!dir.join("known.jpg").exists());
        assert_eq!(read_index_in(&dir).id_for("https://example.com/known"), None);

        assert_eq!(delete_in(&dir, "known").unwrap(), None, "already gone");
    }

    #[test]
    fn delete_all_clears_every_track_but_spares_other_files() {
        let dir = temp_dir("delete-all");
        write_audio(&dir, "one", 10);
        write_audio(&dir, "two", 20);
        fs::create_dir_all(dir.join("spotify")).unwrap();
        fs::write(dir.join("spotify").join("art.jpg"), vec![0u8; 5]).unwrap();

        let (removed, freed) = delete_all_in(&dir).unwrap();
        assert_eq!((removed, freed), (2, 30));
        assert!(scan_in(&dir).is_empty());
        assert!(
            dir.join("spotify").join("art.jpg").exists(),
            "the Spotify art directory is not part of the audio cache"
        );
    }
}
