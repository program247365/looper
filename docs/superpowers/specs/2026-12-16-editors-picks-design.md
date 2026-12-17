# Editor's Picks

Status: approved 2026-12-16; list chosen 2026-12-17

## Why

Kevin has started and stopped saving favorite songs and playlists several
times. A static list that ships with looper can't be lost with a database, and
gives anyone who installs looper something to play straight away.

## What it does

Running `looper` with no arguments opens on a new Picks tab. `tab` switches
between Picks and History.

```
 [ Editor's Picks ]   History                  tab switch
 enter play  j/k move  / search  q quit

   Title                            Platform   Note
   CITADEL Mountain Outpost         YouTube    Ambient Outpost, 2 hours
 ≡ TRON: Legacy Reconfigured        Spotify    Daft Punk
```

- `enter` plays the pick. If it can't play, backing out returns to the tab it
  came from. `q` during playback still exits looper, as today.
- Picks show in file order. No sort, star, delete or cached filter; those keys
  do nothing on this tab.
- Playing a pick records it in History exactly as `play --url` does. Picks
  themselves are never written to the database.
- `/` search works on both tabs.
- When `looper play --url X` hits a dead end and the user chooses "[esc]
  back", the browser opens on History.
- The `p` overlay during playback stays history-only.

## The list

`assets/picks.toml`, embedded with `include_str!`:

```toml
[[pick]]
title = "TRON: Legacy Reconfigured"
url = "https://open.spotify.com/album/382ObEPsp2rxGrnsizN5TX"
kind = "collection"          # or "track"; drives the ≡ marker
note = "Daft Punk"           # optional
```

Platform is derived from the URL. Changing the list means editing this file
and releasing.

Kevin chose 20: 13 kept from the review page plus 7 he added. Items he left
undecided are out. YouTube comes first so that the top pick plays without
Spotify Premium; otherwise his order is kept. Notes are factual (artist or
channel, length). The exact entries are in the implementation plan, Task 1.

## Constraints

- HypeM: only `hypem.com/track/...` URLs. yt-dlp has no HypeM playlist support.
- No personalized Spotify mixes; they may differ or be missing for other users.
- Spotify picks need Premium. A failed pick shows the existing modals.

## Approaches considered

- Seed picks into history on first run: least UI, but invents play dates, needs
  deletion tracking, and needs merging on every list change.
- Pin picks above history on one screen: all visible at once, but sort, filter,
  star and delete would each need special cases.
- **Separate tab (chosen by Kevin).** Costs one keypress to reach History.

## Not included

- Fetching the list from GitHub between releases
- Adding picks from inside looper, or a personal picks file
- HypeM playlist support

## Build notes (Claude's calls)

- New `src/picks.rs` owns parsing. `toml` becomes a direct dependency; it is
  already in `Cargo.lock`.
- Selected row is kept separately per tab.
- In the "track unavailable" and "download failed" modals, `d` (prune) is hidden
  whenever there is no history row to remove, which covers unplayed picks.
- The "download failed" modal's "[esc] history" becomes "[esc] back", since it
  can now return to Picks.
- Tests: the shipped file parses, is non-empty, has no duplicate URLs, and every
  URL is a supported service (HypeM tracks only); key routing per tab; the
  starting tab for each entry point.
- Update README, `docs/usage.md`, `--help` and CLAUDE.md.
