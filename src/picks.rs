//! Editor's Picks: the curated list that ships inside the binary.
//! Edit `assets/picks.toml` to change it.

use crate::storage::RecordKind;
use serde::Deserialize;
use std::sync::OnceLock;

#[derive(Clone, Debug, Deserialize)]
pub struct Pick {
    pub title: String,
    pub url: String,
    pub kind: RecordKind,
    pub note: Option<String>,
}

impl Pick {
    pub fn platform(&self) -> &'static str {
        if self.url.contains("open.spotify.com") {
            "Spotify"
        } else if self.url.contains("youtube.com") {
            "YouTube"
        } else if self.url.contains("soundcloud.com") {
            "SoundCloud"
        } else if self.url.contains("hypem.com") {
            "HypeM"
        } else {
            "Online"
        }
    }
}

#[derive(Deserialize)]
struct PicksFile {
    pick: Vec<Pick>,
}

pub fn all() -> &'static [Pick] {
    static PICKS: OnceLock<Vec<Pick>> = OnceLock::new();
    PICKS.get_or_init(|| {
        toml::from_str::<PicksFile>(include_str!("../assets/picks.toml"))
            .expect("assets/picks.toml is valid (checked by tests)")
            .pick
    })
}

pub fn title_for_url(url: &str) -> Option<&'static str> {
    all()
        .iter()
        .find(|pick| pick.url == url)
        .map(|pick| pick.title.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert!(
                canonical.iter().any(|p| pick.url.starts_with(p)),
                "{}",
                pick.url
            );
            assert!(
                !pick.url.contains("?si=") && !pick.url.contains("&si="),
                "{}",
                pick.url
            );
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
}
