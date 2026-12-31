//! r/listentothis, played through a YouTube mirror of the subreddit.
//!
//! Reddit ended anonymous `.json` and `.rss` access during 2026 and takes no
//! new API apps, so looper can't read the subreddit itself. The mirror is a
//! third-party playlist of its weekly top posts. It is only as fresh as its
//! owner keeps it (last updated 2026-09-01 when this was added); to switch
//! mirrors, change `MIRROR_PLAYLIST`.

use color_eyre::eyre::Result;
use std::path::Path;

use super::{youtube::YouTube, ServicePlugin, TrackInfo};

/// The one spelling stored in history, so `r/listentothis` and every Reddit
/// URL for the subreddit share a row.
const CANONICAL_URL: &str = "https://www.reddit.com/r/listentothis";
const MIRROR_PLAYLIST: &str =
    "https://www.youtube.com/playlist?list=PLuzTjMXq02-IybTRUp5fDCd1K7wwxlPWU";
/// Says "mirror" because the songs may lag behind the subreddit.
const COLLECTION: &str = "r/listentothis (YouTube mirror)";

pub struct ListenToThis;

impl ServicePlugin for ListenToThis {
    fn name(&self) -> &str {
        "r/listentothis"
    }

    fn matches_url(&self, url: &str) -> bool {
        canonical_url(url).is_some()
    }

    fn resolve(&self, _url: &str, cache_dir: &Path) -> Result<Vec<TrackInfo>> {
        let mut tracks = YouTube.resolve(MIRROR_PLAYLIST, cache_dir)?;
        for track in &mut tracks {
            track.collection = Some(COLLECTION.to_string());
        }
        Ok(tracks)
    }
}

/// `Some` when `target` names the subreddit: `r/listentothis`, or a Reddit URL
/// for its front page or a sorted listing. A link to a single post is not a
/// match; yt-dlp may be able to play the post itself.
pub fn canonical_url(target: &str) -> Option<&'static str> {
    let target = target.trim().to_ascii_lowercase();
    let path = match target
        .strip_prefix("https://")
        .or_else(|| target.strip_prefix("http://"))
    {
        Some(rest) => {
            let (host, path) = rest.split_once('/')?;
            if host != "reddit.com" && !host.ends_with(".reddit.com") {
                return None;
            }
            path
        }
        None => target.strip_prefix('/').unwrap_or(&target),
    };
    let path = path.split(['?', '#']).next()?.trim_end_matches('/');

    match path.strip_prefix("r/listentothis")? {
        "" | "/hot" | "/new" | "/top" | "/rising" | "/best" => Some(CANONICAL_URL),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_spelling_of_the_subreddit_is_one_target() {
        for target in [
            "r/listentothis",
            "/r/listentothis",
            "/r/ListenToThis/",
            "https://www.reddit.com/r/listentothis",
            "https://old.reddit.com/r/listentothis/",
            "http://reddit.com/r/listentothis/top/?t=week",
            CANONICAL_URL,
        ] {
            assert_eq!(canonical_url(target), Some(CANONICAL_URL), "{target}");
        }
    }

    #[test]
    fn other_targets_are_left_alone() {
        for target in [
            "listentothis",
            "r/listentothismusic",
            "music/r/listentothis",
            "https://www.reddit.com/r/music",
            "https://www.reddit.com/r/listentothis/comments/abc123/artist_song/",
            "https://notreddit.com/r/listentothis",
            MIRROR_PLAYLIST,
        ] {
            assert_eq!(canonical_url(target), None, "{target}");
        }
    }

    #[test]
    #[ignore = "fetches the mirror playlist with yt-dlp"]
    fn live_mirror_resolves_to_a_playlist() {
        let dir = tempfile::tempdir().unwrap();
        let tracks = ListenToThis.resolve(CANONICAL_URL, dir.path()).unwrap();
        assert!(tracks.len() > 1);
        assert!(tracks
            .iter()
            .all(|track| track.collection.as_deref() == Some(COLLECTION)));
    }
}
