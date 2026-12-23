# OneAmp

> *It really whips the penguin's ass.*

<p align="center">
  <img src="assets/screenshot.png" alt="OneAmp 2.0 with the classic Winamp skin: player, equalizer and playlist" width="550">
</p>

A **cross-platform**, **retro-modern** Winamp-faithful audio player, written in Rust. Native on Linux, macOS, and Windows — no Wine, no compatibility shim, just a real native binary that loads your old `.wsz` skins and plays your music.

Retro-modern in the same spirit as Rust itself: a modernisation built on the lessons of the past. The interface is 25 years old by design; the audio stack underneath it is 2026.

## OneAmp 2.0 is here

Version **2.0.0** goes over every part of the player again, starting with the sound.

- **Every common format, all of it.** Opus, HE-AAC and WebM join the list. Nothing is missing at either end of a track, a seek lands on the sample, and albums play without gaps.
- **Straight to PipeWire or PulseAudio on Linux**, at the track's own sample rate, and bit for bit when the device can follow.
- **An equalizer that plays what it shows**, at the frequencies printed under its sliders, with a proper menu for its presets.
- **Settings you hear at once** — the equalizer, the balance or the loudness answer in a tenth of a second where it took about one. And nothing clicks any more.
- **A new mini mode**, a visualizer in time with the sound, titles in any script, and a Shuffle button that actually shuffles.

Coming from 1.4? Playlist, position, equalizer, presets and skin come along, and there are [four things worth knowing](CHANGELOG.md#upgrading-from-14). The whole story is in the [changelog](CHANGELOG.md), the downloads are on the [release page](https://github.com/all3f0r1/oneamp/releases/tag/v2.0.0).

---

## Why "One"?

One ring to rule them all — minus the world-domination subtext. **One** audio player, doing the music side of the desktop properly. Linux-born (Debian-family was the first home), macOS and Windows now native too.

## What it's trying to be

A Winamp — native on Linux, macOS, and Windows. No Wine, no Bottles, no glue around a Win32 binary — just an ELF / Mach-O / PE that opens an MP3, plays it, and *looks like the player you remember*. And while we're rebuilding a 25-year-old player from scratch in 2026, we may as well do it in Rust, so the next 25 years are someone else's problem.

## Why this exists at all

I grew up on Windows. Liked it, mostly because I didn't know any better. Windows 10 was fine — not as good as 7, but fine. Then 11 happened: a cascade of unanswerable *whys*. Then Microsoft announced Windows 12 with bright, mandatory, always-on AI snooping baked in. That was the line.

The Linux transition was almost painless. **One** exception: I tried every audio player I could find — Audacious, Clementine, Strawberry, Rhythmbox, Lollypop, DeaDBeeF, QMMP, you name it — and **not a single one** made me happy. And as a young boomer, I'd never really left Winamp anyway.

So: build the thing.

## What's in the box

- **Audio engine** — what is in the file is what leaves the player:
    - *Formats* — MP3 (MP2 and MP1 too), AAC with HE-AAC v1 and v2, Opus, Vorbis, FLAC, ALAC, WAV and AIFF; bare or in M4A / MP4, Ogg, Matroska / WebM and CAF. Symphonia 0.6 decodes, with other decoders for AAC and Opus, and OneAmp's own readers where Symphonia's lose something.
    - *Gapless* — the samples an encoder adds at both ends are cut wherever the file says how many: LAME tag, edit list or iTunes tag in M4A, Ogg, Opus, Matroska, CAF. The next track is ready before the last one ends.
    - *Seeking* lands on the sample, and gives what playing up to there would have given. A damaged packet costs its own length and no more: what follows stays in its place.
    - *Native rate* — the output opens at the rate of the track. On Linux OneAmp speaks to the sound server (PipeWire or PulseAudio) itself; elsewhere, and on bare ALSA, it goes through cpal in the most precise format the device has. Where the track's rate is refused, a band-limited FFT resampler (rubato) takes over, flat to 20 kHz, instead of the one of the server, which loses 13 dB there.
    - *Bit-perfect* — with the EQ flat, no preamp or ReplayGain, balance centred and volume at 100 %, every stage is skipped, and integer samples up to 24 bits leave as they are in the file. TPDF dither comes in only when something is rounded. The guarantee stops at the system: its mixer is shared, and may still convert.
    - *Controls* work at the very output, behind everything that was decoded ahead: a move of the volume, the balance or the equalizer is heard about a tenth of a second later, and glides over 10 ms. What gets too loud, volume above 100 % included, meets a 0 dBFS limiter that looks 2 ms ahead and is a pure delay until something passes full scale. Pauses, seeks and stops fade over 20 ms: nothing clicks.
    - *Surround* is folded down to stereo, centre and surrounds included, where there are only two channels.
- **Internet radio + podcasts** — `Ctrl+L` or the playlist's right-click *Add URL…* takes an `http://` / `https://` URL, of the stream itself or of the `.pls` / `.m3u` file a station hands out: the first stream in it that works is played. The connection is `ureq 3` + rustls + webpki-roots, no system OpenSSL. What the station says it is playing (ICY metadata) is shown beside its name in the playlist, and announced when track notifications are on. Two seconds are received before a station starts, so that a hiccup of the network isn't heard, and a dropped connection is taken up again. Podcast files are fetched piece by piece and can be entered anywhere.
- **Tag editor** — right-click any playlist row → *Edit tags…* opens a modal that reads the file's tags via `lofty`, lets you edit Title / Artist / Album / Album artist / Genre / Year / Track # / Comment, and writes them back in place. Format support tracks lofty: ID3v1 / ID3v2.3 / ID3v2.4 (MP3), Vorbis Comments (FLAC, OGG), MP4 atoms (M4A / MP4), RIFF (WAV), APE. Non-edited tags (cover art, ReplayGain, MusicBrainz IDs) are preserved on save. After a successful write the playlist row's cached metadata refreshes in place — no restart.
- **Customisable playlist row format** — default `{artist} - {title}` (Winamp / iTunes convention), editable in-app via the playlist right-click *Edit display format…* dialog. Tokens: `{artist}`, `{title}`, `{album}`, `{genre}`, `{tracknumber}` (zero-padded to 2 digits), `{year}`, `{duration}` (`M:SS`), `{filename}`. Missing tags collapse separators automatically — an untagged file under `"{artist} - {title}"` falls back to the filename instead of rendering as `" - "`.
- **10-band equalizer** — what the sliders show is what is heard: at the frequency of a slider the gain is its own, to a tenth of a dB, whatever the ones beside it do and at every sample rate. (The filters of a graphic equalizer overlap: taken straight from the sliders, ten of them at +6 dB play at +12. Here their gains are worked out from all the sliders together.) The sliders act on Winamp's frequencies, 60 Hz to 16 kHz, the ones printed on the skins, or on ISO octaves (*Preferences › Equalizer*). Every change glides over 10 ms, on and off included; with the curve flat the samples are left alone. The preamp follows the curve so that nothing plays louder than in the file, until it is set by hand. The little display draws the response of the filters themselves, not a line through the thumbs. 16 presets, those you save, and Winamp's `.eqf` files and `.q1` libraries.
- **Loudness compensation** — opt-in Fletcher-Munson / ISO 226 curve under Options → Loudness. Two RBJ shelves (120 Hz low + 4 kHz high, S=1) tilt up as master volume drops so perceived tonal balance stays roughly constant at low listening levels (≈1.8 dB lift at volume = 0.5, 3.1 dB at 0.3, 6 dB cap). Mathematically pass-through at full volume; coefficient ramping over 10 ms means dragging the volume slider doesn't click; inserted after the EQ and before preamp / balance / limiter so the shelves shape the EQ'd signal and the limiter sees the post-loudness peak.
- **ReplayGain** — Off / Track / Album / Auto under Audio → ReplayGain; Auto uses album gain while an album plays in order and track gain under shuffle or in a mixed playlist. Files without ReplayGain tags can be measured in the background (Audio → ReplayGain → *Analyze untagged files*, Escape cancels): EBU R128 loudness against the ReplayGain 2.0 reference of −18 LUFS, album loudness over the whole album so the tracks keep their relative levels. The figures are kept in `replaygain.json` next to the config; the files themselves are never modified.
- **Stereo balance** — Winamp-style: unity at centre (a bit-exact no-op), panning attenuates only the opposite channel linearly to silence.
- **Playlist** — drag-drop files and folders (added in the background, `Esc` cancels), M3U / M3U8 / PLS load and save, double-click to play, play-next queue, undo (`Ctrl+Z`), native-skinned frame, resizable. *Jump to file* (`J` / `F3`) finds a track by typing a few words and plays or queues it without touching the playlist view.
- **Session restore** — the playlist, current track, queue and playhead come back at launch, along with window layout and audio settings. Nothing plays until you press Play; files that went missing stay in the list, dimmed.
- **Detached windows** — equalizer and playlist can live in their own windows (*View › Detached windows*). Windows docked to the player move with it, and a moved window snaps to nearby edges. X11, Windows and macOS; Wayland can't position windows, so it keeps the docked stack, which moves by any of its title bars.
- **EQ AUTO** — a track can have a curve of its own: *PRESETS › Save › For this track only*. While it plays with AUTO on, the sliders show and change that one, and your usual curve comes back with the next track. The mouse wheel moves the slider under it by 1 dB, a double click puts it back, and the marks +12, 0 and −12 dB beside the preamp set all ten at once.
- **Preferences** — `Ctrl+P`: General, Playback, Playlist, Equalizer (rename / delete presets), Appearance, Shortcuts.
- **Native `.wsz` skins** — drop any classic Winamp skin onto OneAmp via `Alt+S`. Winamp's own base skin ships embedded in the binary, so first launch is never naked egui, and what another skin lacks is taken from it.
- **Visualizer** — spectrum, oscilloscope or level meter, one click after the other, pixel by pixel in the skin's own colours. It follows the sound that leaves the speakers, not the half second and more that is decoded ahead of it:
    - *Spectrum* — 19 half-octave bars from 30 Hz to 18 kHz, whatever the sample rate. Each shows the power in its band, both channels together, over 60 dB: a tone reads its real level, and music, close to pink noise, fills the display evenly. Bars rise at once and fall slowly, with a mark hanging above them.
    - *Oscilloscope* — 13 ms, starting where the wave rises through zero so that a steady tone stands still, with the highest and lowest value of every column so that nothing fast is lost. Lines, dots or solid.
    - *Level meter* — left above right: the level of the last 300 ms over 40 dB, and a mark on the peaks.
- **Custom chrome** — no OS title bar fighting the skin, and a window you can drag by anything that isn't a button.
- **Mini mode** — double-click the title bar and the player folds into it, with its own small displays, buttons and seek bar from the skin. Equalizer and playlist fold away with it and come back afterwards; the mouse wheel still sets the volume.
- **Update check** — a one-shot background ping to the GitHub Releases API at startup, surfaced as a single desktop notification when a newer version ships. No download, no auto-install, no network call after the first second of launch.
- **Distribution** — every tag produces a tarball, a `.deb`, an `.rpm`, a Flatpak bundle, a Snap, a Windows MSI + portable ZIP, and a macOS universal DMG. Arch users build from source via the [`PKGBUILD`](packaging/arch/PKGBUILD).

## What this is *not*

A media library. A CD ripper. An iPod sync tool. A podcast subscription manager (we play URLs you paste in, we don't crawl RSS feeds). A music-discovery service. A "smart" anything. A 17-tab Swiss-army-app.

It's a music player. It plays music. It looks good doing it.

## Install

Grab the artefact that fits your OS from the [latest release](https://github.com/all3f0r1/oneamp/releases/latest).

### Linux

| Format | How |
|---|---|
| **`.deb`** (Debian / Ubuntu / Mint / …) | `sudo apt install ./oneamp-vX.Y.Z-linux-x86_64.deb` |
| **`.rpm`** (Fedora / openSUSE) | `sudo dnf install ./oneamp-vX.Y.Z-x86_64.rpm` |
| **Flatpak** (anything else) | `flatpak install --user OneAmp-vX.Y.Z-x86_64.flatpak && flatpak run io.github.all3f0r1.OneAmp` |
| **Tarball** | `tar xzf oneamp-vX.Y.Z-linux-x86_64.tar.gz && ./oneamp-vX.Y.Z-linux-x86_64/oneamp` |
| **Snap** (manual) | `sudo snap install --dangerous ./oneamp-vX.Y.Z-amd64.snap` — Snap Store publication pending. |
| **Arch** (source) | `git clone … && cd packaging/arch && makepkg -si` — see [`packaging/arch/README.md`](packaging/arch/README.md). |

### Windows

| Format | How |
|---|---|
| **MSI installer** (recommended) | Double-click the `.msi`, accept the UAC prompt, follow the wizard. Installs to `C:\Program Files\OneAmp\` with Start Menu + optional desktop shortcut, and upgrades over a previous install in place. Unsigned — SmartScreen still warns on first launch (*More info → Run anyway*). |
| **Portable ZIP** | Unzip anywhere, run `oneamp.exe`. Same SmartScreen caveat; right-click `oneamp.exe` → *Properties → Unblock* if Windows quarantines the file. |

### macOS

| Format | How |
|---|---|
| **Universal DMG** (Intel + Apple Silicon) | Open the DMG, drag `OneAmp.app` to `/Applications`. Unsigned / unnotarised — on first launch right-click → *Open*, then *Open* in the Gatekeeper dialog. Subsequent launches are normal double-click. |

## Build from source

```bash
git clone https://github.com/all3f0r1/oneamp
cd oneamp
cargo build --release -p oneamp-desktop
./target/release/oneamp
```

Toolchain: stable Rust 1.89+ (edition 2024). System
dependencies vary by OS:

- **Linux (Debian / Ubuntu / Mint)** —
  `sudo apt install build-essential pkg-config libasound2-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libdbus-1-dev libgtk-3-dev libayatana-appindicator3-dev`
- **Linux (Fedora)** —
  `sudo dnf install gcc pkgconf alsa-lib-devel libxkbcommon-devel wayland-devel dbus-devel gtk3-devel libayatana-appindicator3-devel`
- **Linux (Arch)** — `sudo pacman -S base-devel alsa-lib libxkbcommon wayland dbus gtk3 libayatana-appindicator`
- **macOS** — Xcode Command Line Tools (`xcode-select --install`).
  Universal `.app` + `.dmg`: `rustup target add x86_64-apple-darwin aarch64-apple-darwin && bash packaging/build-mac-app.sh`.
- **Windows** — MSVC build tools (the standard `rustup-init.exe`
  installer offers them). No extra system libraries needed.

## Hotkeys

The default *Winamp Classic* profile follows Winamp 2.x / 5. Shortcuts
depend on which window has focus, and none fire while you type in a
field. `F1` lists them all; the OneAmp 1.0 layout (`N` / `P` / `S`
transport, letters jump in the playlist) is in *Preferences › Shortcuts*.

| Key | Action |
|---|---|
| `Z` `X` `C` `V` `B` | Previous / Play / Pause / Stop / Next |
| `Space` | Play / pause |
| `S` / `R` | Shuffle / cycle repeat |
| `Ctrl+V` | Stop after current track |
| `Up` / `Down` | Volume, 5 % (`Shift`: 1 %) |
| `M` | Mute |
| `Left` / `Right` | Seek 5 s (`Shift`: 30 s) |
| `L` / `Ctrl+O` | Open file (replaces the playlist) |
| `Shift+L` / `Ctrl+Shift+O` | Add folder |
| `Ctrl+L` | Open URL (internet radio / podcast) |
| `J` / `F3` | Jump to file |
| `Ctrl+F` | Filter the playlist |
| `Ctrl+Z` | Undo playlist change |
| `Alt+E` / `Alt+G` | Show / hide playlist / equalizer |
| `Ctrl+W` | Mini mode |
| `Ctrl+A` | Always on top |
| `Ctrl+T` | Elapsed / remaining time |
| `Ctrl+D` | Double size |
| `Ctrl+P` | Preferences |
| `Alt+S` | Skins |
| `F1` | Keyboard shortcuts |

Playlist window: arrows / `Home` / `End` / `PgUp` / `PgDn` select
(`Shift` extends), `Alt+Up` / `Alt+Down` move the selection, `Enter`
plays, `Del` removes, `Q` queues, `Ctrl+A` selects all.

The mouse wheel sets the volume from anywhere on the player, the balance
over its slider, and seeks over the seek bar.

The right button opens the main menu, or the one of the visualizer over it. The
window moves by any place that isn't a button. On the left, `O` opens the main
menu, `A` keeps the player above the other windows, `D` doubles its size and `V`
opens the menu of the visualizer.

Equalizer window: `1`–`0` raise and `Q`–`P` lower the ten bands, `` ` ``
/ `Tab` preamp, `N` EQ on / off, `A` AUTO.

## Architecture

Three kinds of threads, arranged so that none waits for another:

1. **GUI** (`egui` + `wgpu`) — input, skin rendering, UI state. It sends commands through a bounded queue, and reads events and a snapshot of the player's state.
2. **Engine** (`symphonia` + `rubato`) — each media is decoded by a worker of its own, so that a slow server holds nothing up. The engine brings them to the format of the output, applies ReplayGain and crossfades, and keeps a lock-free ring (`ringbuf`) filled up to a second ahead. With nothing to do, it sleeps.
3. **Output** — the thread of the audio device, which runs in real time. It empties the ring through the processing chain: equalizer, loudness, mono, preamp and volume, balance, limiter, then fades and dither. As it comes last, a setting is heard with the device's next block. This thread never waits and never allocates, which a test checks. On Linux it talks to the sound server in PulseAudio's protocol; elsewhere, and on bare ALSA, it belongs to `cpal`.

The visualizer follows the sound being heard, not what is decoded ahead of it: the engine hands over spectrum, waveform and levels wait-free, and works them out only while somebody looks.

The cross-platform desktop integrations (single-instance IPC, media bus, notifications) live behind `oneamp-desktop/src/platform/` and route to per-OS backends via `interprocess`, `souvlaki`, and `notify-rust`.

Workspace layout:

- `oneamp-core` — audio engine + WSZ skin loader, no GUI deps.
- `oneamp-desktop` — egui app, window coordination, skin renderer, platform abstraction layer.
- `oneamp-cli` — minimal CLI player, mostly for smoke-testing the engine.
- `oneamp-android`, `oneamp-wasm` — the engine for Kotlin, and its processing chain for the browser. To put OneAmp into another application, start with [`docs/embedding`](docs/embedding/README.md).

## Status

Pixel-perfect WSZ rendering: done. Cross-platform distribution pipeline (Linux `.deb` / `.rpm` / Flatpak / Snap / Arch source, macOS universal DMG, Windows MSI + ZIP): done. Up next: code signing for macOS and Windows. Per-version detail in [`CHANGELOG.md`](CHANGELOG.md).

## License

MIT or Apache-2.0, your pick. See [`LICENSE-MIT`](LICENSE-MIT) and [`LICENSE-APACHE`](LICENSE-APACHE).

## Credits

- The original Winamp team — *it really whipped the llama's ass.*
- The Strider, Fyre/SacRat, and Skinz crews for keeping the WSZ format documented decades after the fact.
- The Rust audio crowd — Symphonia, cpal, rubato, rodio, fundsp, egui — without whom this would still be a daydream on a sticky note.
