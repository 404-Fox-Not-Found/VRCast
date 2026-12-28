# vrcast

A portable Windows app that streams one program’s audio, with a background and visualizer, to a VRChat video player.

## Features

- Captures a single app, not your whole desktop audio
- Image, GIF or video background, plus an optional logo
- Live visualizer: spectrum bars, oscilloscope, vectorscope or spectrogram
- Five on-screen messages (color, font, size, multiple lines) with a countdown timer
- CRT and VHS filters in 4:3
- Private preview before going live
- Sharing over LAN, Tailscale, Cloudflare Tunnel or VRCDN
- Self-update from GitHub releases

## How it works

```
app audio ──► vrcast (WASAPI loopback) ──┬──────────────► FFmpeg ──► HLS files
                                         └─► visualizer ─►   ▲          │
background, logo, message ───────────────────────────────────┘          ▼
                                   VRChat ◄── tunnel ◄── built-in web server
```

FFmpeg encodes 720p, 30 fps H.264 with AAC audio into short HLS segments, with bursts held under 3500 kb/s. vrcast serves them, but only while you are live.

## Requirements

- Windows 10 or 11
- FFmpeg (and `cloudflared` for Cloudflare modes): **Advanced** tab > **Download tools**
- Tailscale, installed and signed in, for the Tailscale modes

## Use

1. Open the app you want to capture.
2. On the **Setup** tab, choose it, then pick a background, logo and who can watch.
3. Press **Start preview**, check the look, then **Go live**.
4. Paste the link into an AVPro video player in VRChat.

Viewers need **Allow Untrusted URLs** enabled. Public instances also require the world to allow your domain. Expect several seconds of delay.

| Mode | Who can watch |
|---|---|
| Local / LAN | Your network (plain HTTP, not for Quest) |
| Tailscale | Devices on your tailnet |
| Tailscale Funnel | Anyone with the link |
| Cloudflare quick tunnel | Anyone with the link; it changes every time |
| Cloudflare named tunnel | Anyone with your hostname; needs a tunnel token |
| VRCDN | Your VRCDN viewers; needs a VRCDN account, stream key and stream name |

## Controls

| Tab | Contains |
|---|---|
| Setup | App, background, logo, sharing mode |
| Messages | Text, styles, countdown timer |
| Visuals | CRT/VHS filter, visualizer |
| Advanced | Port, tool download, updates, log |

In a message, `{x}` is the slider’s minutes and `{t}` is a clock. Both tick down while the timer runs. The retro filter, text color, font and size can change during preview (the encoder restarts) but are locked while live. Visualizer settings, message text and the timer can change at any time.

## Updates

vrcast checks GitHub releases at startup. With automatic updates on, a newer version is downloaded and used after a restart.

## Settings

Settings are saved in `vrcast.ini` beside the program. Close vrcast before editing it. It stores the tunnel token in plain text, so don’t share it. In messages, `\n` is a line break.

## Build

Install [Rust](https://rustup.rs) with the Visual Studio C++ build tools, then:

```
build.bat
build.bat -Version 0.2.0 -Publish
```

The first command builds into `dist`. The second also creates a GitHub release (needs the [GitHub CLI](https://cli.github.com)).

## Source layout

| File | Purpose |
|---|---|
| `src/main.rs` | Window, settings, capture, FFmpeg, web server, tunnels |
| `src/viz.rs` | Visualizer drawing |
| `src/update.rs` | Version check and self-update |

## Troubleshooting

Press **Open log**. For stuttering, test the link in VLC, then try a still background with the visualizer off.

## Project page

<https://github.com/404-Fox-Not-Found/VRCast>

## License

MIT. See [LICENSE](LICENSE).
