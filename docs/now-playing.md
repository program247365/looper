[← Back to README](../README.md)

# Now Playing & Media Keys

looper registers with the OS media session, so whatever it's playing shows up in
the system **Now Playing** surface — macOS Control Center, the lock screen, and
AirPods/keyboard controls; Linux MPRIS clients — with full metadata:

| Field | Where it comes from |
|-------|---------------------|
| Title | the track title |
| Artist | the real artist when the source provides one (Spotify, and YouTube/SoundCloud/HypeM via `yt-dlp`); falls back to the service name |
| Album | the playlist or album name, when playing one |
| Artwork | the Spotify cover, the YouTube/SoundCloud/HypeM thumbnail, or — for local files, which have no embedded art — a bundled fallback cover so the widget is never blank |

Media keys work even while looper is in the background:

| Key | Action |
|-----|--------|
| Play / Pause | Toggle pause |
| Next | Skip to the next track (playlist mode) |
| Previous | Skip to the previous track (playlist mode) |
| Stop | Quit looper |

On macOS this uses `MPRemoteCommandCenter` + `MPNowPlayingInfoCenter`; on Linux,
MPRIS over D-Bus. Windows is not wired up.

## Raycast's Now Playing widget

On macOS, looper ships inside `Looper.app` (bundle id `com.program247365.looper`)
so it also shows in Raycast's built-in **Now Playing** widget, with the looper
icon in the card's corner. Raycast drops media from any process that isn't
running from inside an app bundle, and a bare binary would show up as an anonymous
`looper-<hash>` client.

Both install paths keep that true: `make install` puts the bundle in
`/usr/local/lib/looper/` and Homebrew puts it in the formula's prefix, and in
both cases `looper` on your `PATH` is a small script that `exec`s the binary
inside the bundle. Don't replace that script with a symlink, because then the
process runs from outside the bundle and Raycast ignores it again.

