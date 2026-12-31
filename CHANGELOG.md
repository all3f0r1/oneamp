# Changelog

All notable changes to OneAmp are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Clear voices and night, for films** (`DspParams::film`). Clear voices
  brings speech in front of the music and the effects. Night raises
  whispers and holds back explosions and bass. Both work in stereo and in
  5.1, on every channel. For hosts that embed the processing chain: the
  player itself has no control for them yet.
- **Android bridge without the player.** An app that has a player already
  can embed the processing chain alone, 0.5 MB instead of 5.8. Every build
  now loads on devices with memory pages of 16 KB, as Google Play asks.

### Changed

- A 5.1 or 7.1 track played in stereo is as loud as its front channels
  were: it was up to 7.7 dB quieter. The limiter catches the peaks that go
  over full scale.

## [2.0.0] — 2026-12-23

Every part of the player has been gone over, from the decoders to the title
bar, with the sound first: every common format plays whole and from any
place, the equalizer plays the curve its sliders show, and a setting is
heard as soon as you change it. A 1.4 profile opens as you left it, with
its playlist, position, equalizer, presets and skin.

### Highlights

- **More formats, and all of each file.** Opus, HE-AAC and WebM are new.
  No format loses its beginning, its end or its place after a seek any
  more, and tracks join without a gap wherever the file says where its
  music starts and ends.
- **Linux: straight to PipeWire or PulseAudio.** A track plays at its own
  sample rate, bit for bit, when the device can follow. When it can't,
  OneAmp's own resampler does the work, flat to 20 kHz. Through ALSA, as
  before, a 44.1 kHz track could lose 13 dB up there.
- **An equalizer that plays what it shows**, at the frequencies printed on
  the skin. Ten sliders at +6 dB used to play at +12.3 dB, and the one
  marked "1K" acted on 500 Hz.
- **Controls that answer at once.** Equalizer, preamp, balance, loudness
  and mono are heard after a tenth of a second instead of about one.
- **No more clicks** at a pause, a seek, a stop or a track change.
- **A new equalizer window, mini mode and visualizer**, drawn from the
  skin pixel by pixel and in time with the sound.
- **A playlist that keeps going.** Shuffle really shuffles, and a file that
  can't be played is marked and passed over instead of stopping the music.

### Upgrading from 1.4

- **ReplayGain is off until you choose a mode again** (*Audio ›
  ReplayGain*). 1.4 applied the track gain while its preferences said
  "Off", so its setting doesn't tell what you wanted and isn't carried
  over.
- **The equalizer's sliders move.** They used to act on other frequencies
  than the ones printed under them. A saved curve keeps its sound, and its
  sliders go where that sound is. If you had set it by the labels, set it
  again. The frequencies of 1.4 (ISO octaves) are still there, in
  *Preferences › Equalizer*.
- **A saved curve may play softer than it has to.** 1.4 lowered the preamp
  further than needed. Double-click the preamp to get the level back.
- **The preamp goes off with the equalizer**, as in Winamp. It used to stay
  on.

### Added

- **Formats:** Opus (in Ogg, WebM and MP4, up to 7.1 channels), HE-AAC v1
  and v2 over their full band (they played at half of it), WebM, MP2, MP1
  and ADPCM. APE and ID3v1 tags are read, and R128 gains where a file has
  those instead of ReplayGain.
- **Linux output** through the sound server itself. It follows the default
  device, sleeps while paused, and takes a longer buffer after a dropout.
  Without a server, ALSA is used as before.
- **A menu for the equalizer's presets**, behind PRESETS: load one of the
  built-in ones, one of yours or a file; save as a preset, to a file or for
  this track only; delete. The preset that plays is ticked. Winamp's `.q1`
  libraries are read too, with all their presets.
- **A choice of frequencies** for the equalizer: Winamp's, or ISO octaves.
- **Mouse wheel:** the volume from anywhere on the player, the balance over
  its slider, 1 dB at a time over a slider of the equalizer. Touchpads
  work too.
- **Mute** in both keyboard profiles (`M`) and in the Audio menu.
- **Docked windows** move the whole player by their title bars.
- **Stations from their links:** of the `.pls` or `.m3u` file a station hands
  out, the first stream that works is played. The name, genre and bitrate the
  station gives are used.
- **Taskbar:** the title of the window names the current track.
- **Equalizer marks:** +12, 0 and −12 dB, beside the preamp, set all ten
  sliders at once.

### Changed

- **Equalizer:** the gains of its filters are worked out from all the
  sliders together, so that the response goes through every one of them, at
  every sample rate. Each change glides over 10 ms, on and off included.
  The small display draws what the filters do, not a line through the
  thumbs.
- **ReplayGain** is one setting, off by default. It never raises a track
  beyond its own peak: a quiet track with full peaks used to be pushed into
  the limiter.
- **Visualizer:** it follows the sound that leaves the speakers, where it
  ran half a second ahead. 19 half-octave bars go from 30 Hz to 18 kHz at
  every sample rate, show real levels and fall slowly. The oscilloscope
  draws a line by default.
- **Mini mode** is the player in another shape, on the strip that skins have
  for it, with visualizer, time, buttons and seek bar. Equalizer and
  playlist fold away with it, can be opened below it, and come back
  afterwards.
- **Title display:** number, artist and title of the current track, as in
  the playlist, stopped or not. A long title waits two seconds before it
  scrolls. While a control moves, it tells what it is being set to.
- **Buttons act when they are let go**, so that a click can be taken back.
  Those that switch something on stay lit while it is.
- **Sliders** stay where they are taken, and stop easily at 100 % volume and
  at the centre of the balance, the only settings that leave the sound
  untouched.
- **Next and Previous** start the new track at once: the output stays open.
- **Command line:** `oneamp-cli` goes on with the next file after one that
  can't be played, and no longer refuses a file by its name.

### Fixed

#### Sound output

- The first samples after a seek or a track change were sometimes lost.
- Every new output opened with a burst near full level, whatever the volume
  was set to.
- Pauses, seeks, stops and track changes cut the wave where it stood, which
  clicks. They fade over 20 ms, and so do dropouts.
- The end of the last track was cut on devices with a long buffer, such as
  Bluetooth headsets.
- Headphones unplugged in the last second of a track ended the playlist
  there.
- An output device chosen in the menu was only used after a stop.
- A mono track plays on both sides like any other: the balance works on it,
  and it joins stereo tracks without a gap.
- Stereo on a mono device lost its right side, and surround the channels the
  device didn't have. They are folded in.
- A paused player sent dither noise to the device; now it sends silence.
- Files under 8 kHz and above 384 kHz play too.

#### Formats and seeking

- M4A, CAF, Matroska and WebM files join without a gap.
- Seeks landed in the wrong place, or on nothing, in small FLAC files,
  ADPCM, CAF, Matroska, WebM, and MP4 files with chapters.
- MP3 files of varying bitrate without an index were cut short, and so were
  files joined end to end.
- A stream that changes its sample rate or channels between two songs played
  on at the wrong pitch.
- A damaged packet costs its own length and nothing after it moves. A file
  that breaks a decoder no longer takes the player with it.

#### Equalizer

- `.eqf` files were read and written with the preamp in the place of the
  first band, and every band one place off.
- While a track played with a curve of its own, the first touch of a slider
  wrote that curve over your usual one.
- Switching the equalizer on or off clicked.
- The colour behind a slider was upside down below 0 dB.

#### Playback and playlist

- **Shuffle** only lit its button, and turned gapless playback and crossfade
  off. Each pass now plays every track once, in an order of its own, without
  gaps.
- A missing or unreadable file stopped playback. It is dimmed in the
  playlist, with the reason in its hint, and passed over until it comes
  back.
- After a dropped stream or a lost output, Play goes on from the same place.
- Seeking back in the last second of a track jumped into the next one.
- The sleep timer moved the volume setting to fade out, and the music came
  back for a moment under the pause.
- Removing the track that plays skipped the one after it, a single track on
  Repeat All had a gap, and Play did nothing in a list without a current
  track.
- Playlist files from other players load: other text encodings, Windows
  paths, `file:` addresses, relative paths in PLS. Their tracks get their
  tags, which ReplayGain's Auto mode needs.
- Adding files while others were being added cancelled the first batch.
- One file name that isn't valid Unicode kept the whole session from being
  saved.

#### Internet radio

- Song titles in Latin-1 lost their accents.
- A song title replaced the station's name in the playlist for good. It is
  shown beside it while the song plays.
- Every hiccup of the network was heard in a live stream. It now starts with
  two seconds in hand.
- `oneamp http://…` did nothing.

#### Windows and display

- **Wayland:** minimised or on another workspace, the player stopped after
  the next track and no longer answered to media keys.
- Titles in Japanese, Chinese, Korean, Thai, Hebrew and other scripts were
  rows of squares.
- Changing the skin blanked the time and title, and reset the equalizer and
  the sliders on screen.
- The remaining time lost its tens of minutes (`-2:30` for 12 minutes), and
  a bitrate of 1411 kbps read `141`.
- Double size did nothing on HiDPI screens.
- Menus could open past the edge of the screen, and the one on `O` swallowed
  the next click. A click beside a menu closes it.
- Fast clicks were lost, or taken for the place the pointer had moved to.

#### Skins

- What a skin lacks comes from Winamp's base skin, as in Winamp. It was
  filled in with flat colours, on which buttons and figures can't be seen.
- Skins zipped with their folder were refused, as were those with a single
  unreadable file. Sheets in PNG are read.
- Titles lost most of their letters with some skins, *Winamp5 Classified*
  among them.
- A skin with a font that can't be read ended the player, and did so again
  at every start.

### Removed

- The second options menu and the equalizer's mini mode, which had been out
  of reach for several versions.

### For applications that embed OneAmp

See the [integration guide](docs/embedding/README.md), and the
[list of what is tested](docs/embedding/matrix.md).

- **Outputs:** the `OutputStream` trait is gone. A backend opens an `Output`,
  and a host with a device of its own uses the pull output. The processing
  chain runs behind the buffer, on the thread that takes the sound out, and
  neither waits nor allocates there. The feature `cpal-output` is now
  `system-output`.
- **Equalizer:** `EqCurve` (bands, gains, preamp) is what everything hands
  around, with one command, `SetEqualizerCurve`, and one event,
  `EqualizerUpdated { enabled, curve }`.
- **ReplayGain:** `AudioSettings::replaygain` replaces the flag and the mode,
  and clipping is prevented by default, in `DspParams` and `oneamp.js` too.
- **Queue:** `Next`, `Previous`, `SetShuffle` and the events `RequestNext`,
  `RequestPrevious` and `ShuffleUpdated` are gone. The order is the host's:
  `Finished` says that nothing was set to follow.
- **Errors** name the media and say whether it stopped (`fatal`).
- **Position** comes at once when a media starts or a seek moves it, playing
  or not.
- **Visualizer:** `AudioEngine::visuals` replaces the three snapshots, and
  costs nothing until it is called.
- **New:** `FadeOut` (`fadeOut` on Android), `AUDIO_EXTENSIONS`, playlist
  files behind a media's address. `untouched_to_output` takes the volume
  into account.
- **Android:** the JSON of the events `equalizer`, `replayGain` and `error`
  has changed accordingly; `preamp`, `shuffle`, `requestNext` and
  `requestPrevious` are gone.

### Known limits

- Wayland without Vulkan (the OpenGL fallback): the player still hangs while
  its window is hidden.
- X11 without a compositor: the area around an open menu is black.
- A few HE-AAC streams lose the top of their band in some passages.
- A seek in a remote MP3 of varying bitrate without an index can land a
  third of a second off.

### Dependencies

- Building takes Rust 1.89 or newer.
- New: `pulseaudio`, `aac-decoder` and `aac-decoder-symphonia` (MIT),
  `symphonia-opus` (MPL-2.0, like Symphonia itself).
- Security: serde_json 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650,
  RUSTSEC-2026-0659), url 2.5.9 (RUSTSEC-2026-0592), rustix 1.1.7
  (RUSTSEC-2026-0486).

## [1.4.2] — 2026-11-05

### Fixed
- Linux: the 1.4.1 tarball and `.deb` would not start on Ubuntu 24.04,
  Linux Mint 22 and other distributions older than glibc 2.43
  (`version 'GLIBC_2.43' not found`). Linux release binaries are now
  built on Ubuntu 22.04 and need glibc 2.35 or newer.
- Web (AudioWorklet): `setParams` did nothing in browsers.
  `AudioWorkletGlobalScope` has no `TextEncoder`, so the worklet threw on
  every `params` message and nothing reported it. `oneamp.js` now encodes
  the JSON on the main thread and transfers a `Uint8Array`. Applying it
  still allocates inside wasm: keep `setParams` for occasional changes
  and use the typed setters for anything continuous.
- Web: a mono source played on the left channel only, and a 5.1 source
  lost its centre. The node now uses `channelInterpretation: 'speakers'`.

### Changed
- Web: processor errors are reported instead of being dropped. A failing
  message (an invalid `DspParams`, `oneamp_set_params_json` returning
  non-zero, an unknown type, a message after `dispose`) is posted as
  `{ type: 'error', message }` and delivered to the new `onError` option
  of `createOneAmpNode`. The `params` message now carries
  `bytes: Uint8Array` instead of `params: object`.

### Added
- Browser test (`oneamp-wasm/browser-test/`, Playwright, Chromium and
  Firefox, in CI): checks the rendered audio for the transparent delay,
  the typed setters, `setParams`, error reporting, and mono and 5.1
  centre mixing.

## [1.4.1] — 2026-11-04

### Added
- ReplayGain analysis of untagged files: Audio → ReplayGain → *Analyze
  untagged files* measures the playlist's files that carry no ReplayGain
  tags in the background (EBU R128, −18 LUFS reference; album loudness
  over the whole album). Figures are stored in `replaygain.json`, never
  written to the files, and used on the next load.
- EQ preamp assistance: while the preamp is at its automatic value (flat
  curve or a built-in preset as applied), boosting a band by hand lowers
  the preamp to match, so the limiter isn't left doing the EQ's job. A
  hand-set preamp is left alone.

### Changed
- ReplayGain Auto in the desktop player: album gain when the track sits
  next to another track of its album and plays in order, track gain under
  shuffle or in a mixed playlist (it used album gain everywhere).
- rubato 5.0.0 → 5.0.1.

### Fixed
- When the device refuses the track's rate, the resampler's overshoot on
  full-scale masters is now
  caught by a lookahead peak guard instead of being clipped by the
  output. The native-rate path is unchanged.
- Dependency advisories: rustls-webpki 0.103.16 (RUSTSEC-2026-0382),
  webpki-roots 1.0.11 (RUSTSEC-2026-0381), ctutils 0.4.8
  (RUSTSEC-2026-0385).

## [1.4.0] — 2026-10-19

### Added
- `oneamp-core` is embeddable (docs/embedding/): media descriptors with a
  host identity, metadata, gains, start position and timeline offset;
  seekable on-demand HTTP (bounded Range requests, exact resume with
  `If-Range`, changed-resource detection); an injectable access contract
  with coordinated renewal and redacted diagnostics; a standalone PCM
  processor; versioned audio settings; EQ AUTO and Repeat One handled in
  the engine; a host-pulled output; structured errors, command results
  per playback instance and a coherent state snapshot.
- `oneamp-android` (Kotlin/JNI bridge) and `oneamp-wasm` (AudioWorklet
  processor).

### Changed
- Cargo features: the processor builds alone (also for wasm32); cpal,
  HTTP, skins, tags and desktop services are optional.
- The desktop and the CLI use the new API: resume positions are applied
  before the first sample instead of a seek after load; the next track is
  prepared by the engine (`SetNext`) instead of a time-based pre-queue;
  the CLI plays several files or URLs gaplessly.

### Fixed
- Seeking no longer refuses the last two seconds, and lands on the exact
  frame (samples before the target are decoded and dropped).
- A full output ring no longer drops audio; surround sources are folded
  down instead of losing channels; a cut HTTP transfer is no longer
  treated as the end of a podcast.

## [1.3.4] — 2026-10-16

### Added
- Tooltips on every clickable control of the main, equalizer and
  playlist windows: hover a button, slider or menu row for half a second
  to see what it does (the skin sprites only say "EJECT", "CROP",
  "O A I D V"…).

### Fixed
- Double-clicking a file in the file manager that is already in the
  playlist now plays it (without adding it again); it used to do nothing.
- The tag editor only writes the fields you changed. Editing a title no
  longer rewrites a full recording date down to the year or a "3/12"
  track number down to "3"; a year or track number that isn't a number
  is refused with a message instead of clearing the tag.
- A skin whose `pledit.txt` holds a malformed colour no longer crashes
  the player.
- PLS playlists and EQF presets are saved atomically; a failed EQF
  export now shows an error.

### Changed
- Unused settings (`audio_effects`, `gapless`) are dropped from the
  config file on the next save.

## [1.3.3] — 2026-10-02

### Fixed
- Play and Play/Pause from the media keys, the desktop media widget or
  `playerctl` now start the current track when the player is stopped;
  they used to do nothing.
- With Repeat off, playback stops after the last track instead of
  starting the playlist over.
- An internet radio that is slow to answer no longer holds up Stop,
  Pause or volume changes: streams connect and decode off the audio
  thread.
- While a dropped stream reconnects, the output is silent instead of
  being fed filler data. After the last failed attempt the stream ends
  and the playlist moves on.
- A file played from a URL (a podcast episode) ends at its end instead
  of reconnecting and starting over.
- A stream URL inside an M3U playlist, or passed on the command line, is
  kept as a URL instead of being treated as a relative file path.
- After a crash or a kill, the next launch is the single instance again:
  the leftover socket no longer makes every relaunch open a new window.

### Performance
- CPU use drops from about 18 % to 3 % of a core when stopped or paused,
  and from about 22 % to 17 % while playing: the window repaints 30
  times a second while playing and 10 otherwise instead of
  continuously, and the audio thread sleeps when it has nothing to
  decode.
- The window appears about 75 ms sooner on Linux: the tray icon is set
  up in the background.

## [1.3.2] — 2026-09-26

### Fixed
- A radio stream that stops sending without closing the connection no
  longer freezes Stop and app exit: after 10 s of silence the stream
  reconnects, and closing the app waits at most 2 s for the audio thread.
- The player no longer shows "playing" after the last track of the
  playlist ends.
- EQ AUTO: changing only the preamp while a per-track preset plays now
  counts as a manual edit, so the old global curve no longer comes back.
- Output device names with accented or non-Latin characters no longer
  crash the app when the menus shorten them.
- Play and Pause behave the same on every surface (main window, window
  shade, keyboard, playlist buttons): Play starts, resumes or restarts
  the track; Pause toggles and does nothing when stopped.
- Saved M3U playlists write `#EXTINF:-1` for an unknown duration and
  `Artist - Title` only when both are known.
- User EQ presets and saved playlists are written atomically, like the
  config and session, so a crash mid-save can't truncate them.

### Performance
- The EQ presets menu no longer rebuilds the built-in presets on every
  frame while open.

### Changed
- `oneamp-core`: the `audio` and `serialization` Cargo features are gone;
  their dependencies are always on. The security audit now fails CI.

## [1.3.1] — 2026-09-26

### Fixed
- The last ~0.5 s of a track is no longer cut when playback stops there
  (last track, stop after current, repeat one, format change): the queued
  audio, the limiter's lookahead and the resampler's last partial chunk
  now play out before the output closes.
- EQ bands above the source's Nyquist frequency (16 kHz on a 22.05 kHz
  file) produced an unstable filter; they are now bypassed.
- FLAC was never treated as bit-exact (symphonia leaves its sample format
  unset), so integer outputs got TPDF dither at neutral settings.
- 32-bit integer PCM no longer claims bit-exactness: the f32 pipeline
  rounds it.
- Crossfade: the next track is preloaded before the fade starts (was 2 s
  before the end, whatever the fade length), gains move per frame instead
  of per packet, and the incoming track gets its own ReplayGain.

### Documentation
- "Bit-perfect" is scoped to what OneAmp hands the OS: output uses the
  shared-mode device (WASAPI shared, ALSA default/PipeWire, CoreAudio),
  so the system mixer may still convert. No exclusive mode yet.
- Known limitation: multichannel sources on a device with fewer channels
  keep only the first channels (no downmix).

## [1.3.0] — 2026-09-26 — The audio quality release

Audiophile audio path: bit-perfect by default, native sample rate, no
hidden processing.

### Changed
- Output goes straight to cpal 0.18 (rodio removed). The stream opens at
  the track's native sample rate in the most precise format the device
  offers; rodio resampled everything to the device's default rate with
  linear interpolation. A band-limited FFT resampler (rubato) is used
  only when the device refuses the native rate.
- Bit-perfect at neutral settings: balance is unity at centre (the
  constant-power law cost −3 dB on both channels), the limiter ceiling is
  0 dBFS with 2 ms lookahead (it was always shaving masters peaking above
  −1 dBFS, with a zero-attack gain step), the flat EQ and idle loudness
  shelves are skipped, and TPDF dither is only added when the samples are
  actually requantized — matched to the device's bit depth.
- Volume ≤ 100 % acts in the output callback (instant, smoothed); the
  boost above 100 % goes before the limiter, so it no longer clips.
- Symphonia 0.6: gapless trimming of MP3/AAC encoder delay and padding,
  SIMD, hardened demuxers, MP3 silent-frame fix; codec names in the info
  readout (FLAC, MP3, …).
- EQ biquads run in f64.
- The audio callback thread gets real-time priority on Linux (rtkit).
- Dependencies: lofty 0.25, souvlaki 0.8, dirs 7, indicatif 0.18.

### Added
- AIFF, CAF and Matroska audio (.mka) playback.

### Fixed
- Crossfade dropped part of the incoming track whenever the two files
  used different packet sizes (e.g. MP3 into FLAC), and both decoders
  shared one set of EQ filter states.
- Conversion to 16/24-bit devices rounds instead of truncating toward
  zero, and full scale no longer wraps on 24-bit output.

## [1.2.0] — 2026-09-26

Playlist editor polish: Winamp's popup menus, time fields and sizing, with
every menu entry wired.

### Added
- Playlist menus: ADD URL, ADD DIR, REM CROP (keep only the selection) and
  REM MISC (remove files that no longer exist) now work. Undo with
  `Ctrl+Z`.
- Master volume goes up to 150 % (default stays 100 %, two thirds of the
  slider). Above 100 % loud tracks can clip.

### Changed
- Playlist popup menus behave like Winamp's: the bottom row covers the
  button, the hovered row lights up, and press-drag-release picks an entry
  in one gesture (a plain click still opens the menu).
- The playlist's upper time field shows the selection / playlist length
  (`+` when some lengths are unknown); the small lower field shows the
  current track's elapsed time, blank when stopped.
- The playlist resizes in 29-px steps, like Winamp.
- Equalizer range is ±12 dB (was ±20 dB), matching the skin's labels.
  `.eqf` files map to the same range, so imported presets are gentler than
  before; saved gains beyond ±12 dB are clamped.
- The playlist's mini play button starts a stopped track, pause toggles,
  and eject replaces the playlist like the main window's.

### Fixed
- ADD/REM/SEL/MISC/LIST buttons stopped responding after the playlist was
  resized.
- The pressed scrollbar thumb showed a cyan column; LIST OPTS was one
  pixel off.
- The pressed Eject sprite was read two pixels too low.
- Clicking a popup entry no longer also selects the playlist row beneath.

## [1.1.0] — 2026-09-24

Winamp Classic habits: arrange your windows, get your session back and
drive everything from the keyboard.

### Added
- **Session restore**: the playlist, its order, the current track, the
  play-next queue and the playhead come back at launch. Playback never
  starts on its own; the saved position is applied when you press Play.
  Files that can't be found stay in the list, dimmed, and are counted in
  a toast. Window layout, playlist height and shade mode are restored.
- **Detached windows** (View › Detached windows, or Preferences):
  equalizer and playlist in their own windows, moved by their title
  bars. Windows docked to the player follow it; a moved window snaps to
  nearby edges. X11, Windows and macOS (Wayland can't place windows).
- **Winamp Classic keyboard profile**, on by default, from one shortcut
  table shared with the menus: `Z X C V B` everywhere, `S` shuffle, `R`
  repeat, `J` / `F3` Jump to file, `Ctrl+P` preferences, `Alt+E` /
  `Alt+G` panels, `Ctrl+W` shade, `Ctrl+A` always on top, `Ctrl+T`
  elapsed/remaining. Focus-aware: in the playlist, arrows / Home / End /
  Page keys select (Shift extends), `Alt+↑/↓` move the selection, `Enter`
  plays, `Del` removes, `Q` queues, `Ctrl+A` selects all; in the
  equalizer, `1`–`0` / `Q`–`P` raise and lower bands, `` ` `` / `Tab`
  the preamp, `N` toggles the EQ, `A` AUTO. No shortcut fires while you
  type. The OneAmp 1.0 layout stays available (Preferences › Shortcuts).
  `F1` lists the active shortcuts.
- **Jump to file** box: type words, pick with the arrows, `Enter` plays,
  `Shift+Enter` queues. The playlist view is left untouched.
- **Undo** (`Ctrl+Z`) for playlist remove, clear, sort, reorder and
  replace, 20 steps.
- **EQ AUTO**: per-track auto-load presets (PRESETS › Auto-load for this
  track / Remove track auto-load). An auto-loaded preset never replaces
  your saved curve; editing the EQ by hand makes the edited curve the
  saved one. Double-click a slider to reset it; hovering a slider shows
  its exact frequency and gain.
- **Preferences** window (`Ctrl+P`): General, Playback, Playlist,
  Equalizer (rename / delete your presets), Appearance, Shortcuts.
- **Playlists**: M3U8 and PLS load and save alongside M3U, from the file
  picker, drag-drop and the file manager (MIME types registered).
- Large folders are added in the background with progress in the toast;
  `Escape` cancels.

### Changed
- Open file (`L`, `Ctrl+O`, Eject) replaces the playlist and plays, like
  Winamp's Play file; Add files still appends. `Ctrl+Z` restores the
  previous list.
- In the Winamp Classic profile, `S` toggles shuffle (it was Stop) and
  `J` opens Jump to file instead of the inline filter (still on
  `Ctrl+F`).

### Fixed
- Opening a dialog (URL, tags, presets, welcome) on a HiDPI screen shrank
  the player until restart: egui's zoom is global to every window. The
  player is now magnified by its own render scale and egui's zoom stays
  at 1.
- Playing a missing file opened a blocking error dialog; it's now a
  toast.

## [1.0.3] — 2026-09-24

### Fixed
- Settings autosave never fired while the app was running: the per-frame
  drift check re-armed the 300 ms debounce every frame, so EQ bands,
  preamp, EQ on/off, volume and other preferences only reached disk on a
  clean exit. The debounce now starts on the first divergence only.
- A failed config write was treated as done, so nothing retried it. The
  pending state is now kept, retried every 5 s, and a toast reports it.
- Launching OneAmp without files while it was already running opened a
  second instance, which could later overwrite the first one's settings
  with stale values. A bare relaunch now raises the existing window.
- "Stop after current track" was bypassed by gapless transitions,
  crossfades and Repeat One/All. The engine now honours it at end of
  stream and drops any preloaded next track.
- Long-file resume positions were only written on exit; a crash lost the
  whole session's progress. They are now written on each 15 s tick.
- EQ sliders: clicking a thumb changed its value (input used the 63 px
  track instead of the 52 px thumb travel). Input and painting now share
  one conversion and the grab point is kept during the drag.
- EQ fills: positive and negative gains of the same magnitude shared a
  texture-cache key, so a band could show the wrong-sign fill colour.

### Changed
- Dependencies: `crossbeam-epoch`, `rustls`, `ringbuf`, `webbrowser`,
  `quick-xml` (wayland), `notify-rust` and others bumped for RustSec
  advisories; remaining unfixable transitive advisories triaged in
  `.cargo/audit.toml`.
- Code adjusted for Rust 1.98 Clippy lints (`as_chunks`, float literal
  fallback).

## [1.0.2] — 2026-07-15

### Fixed
- Playlist sort: the UI's "Sort by title" action (`sort_by_title`) went
  through a second sort implementation that cleared the selection and the
  shift-click anchor. It now delegates to the canonical `sort_by`, so a
  sort preserves every index-backed pointer — currently-playing track,
  play queue, history, multi-selection and anchor — by track identity.
- Config: lenient (partial) config loading silently reset `show_remaining`
  and `resume_long_files` to their defaults whenever another field forced
  the recovery path; both settings are now preserved.
- Playlist and equalizer-preset edge cases hardened (see #1).

### Changed
- `AudioEvent::ShuffleUpdated` is now handled by the app state reducer,
  keeping the UI shuffle indicator in sync with the audio engine.
- Config file IO split into path-explicit `load_from`/`save_to`; the
  save/load round-trip test runs against a temp dir instead of the real
  user config.

## [1.0.0] — 2026-06-16

First public release. A cross-platform, Winamp-faithful audio player written
in Rust — native on Linux, macOS, and Windows.

### Audio engine
- Symphonia decoding: MP3, FLAC, OGG/Vorbis, WAV, AAC, M4A/MP4, ALAC.
- rodio output over a lock-free SPSC ring buffer — no mutex on the cpal
  real-time callback, no priority inversion under compositor load.
- Gapless transitions between same-format tracks via a preloaded decoder
  swapped into the live stream (no device rebuild, no audible silence).
- Pre-buffer brickwall limiter (−1 dBFS ceiling, zero-attack clamp, 100 ms
  one-pole release) at the end of the per-sample chain.
- Stream position read from each packet's PTS, not a frame-count accumulator,
  so skipped frames don't drift the position slider.

### Equalizer & DSP
- 10-band equalizer: RBJ biquads at ISO 266 / IEC 61260 octave centres,
  ±20 dB, zero-alloc on the decode path, constant-Q gain-dependent bandwidth,
  ~10 ms coefficient ramping (click-free).
- 16 built-in presets with auto-computed per-preset preamp (headroom derived
  from the cascaded transfer function) so the limiter isn't pumped.
- Opt-in loudness compensation (Fletcher-Munson / ISO 226) via two RBJ shelves.
- Constant-power sin/cos stereo balance (no centre loudness hump).

### Playback & sources
- Internet radio + podcast streaming over a custom Symphonia `MediaSource`
  (ureq 3 + rustls + webpki-roots, no system OpenSSL), with inline ICY
  metadata parsing and wait-free "now playing" publication.
- Playlist: drag-drop files and folders, M3U save/load, native-skinned frame.
- In-place tag editor (lofty 0.24): ID3v1/v2, Vorbis Comments, MP4 atoms,
  RIFF, APE — preserving cover art, ReplayGain, and MusicBrainz IDs.
- Customisable playlist row format with collapsing separators for missing tags.

### Interface
- Native `.wsz` skin support with a bundled default embedded in the binary.
- Custom window chrome (no OS title bar), pixel-perfect drag and window shade.
- Visualizer: spectrum analyzer (Hann-windowed FFT), oscilloscope (zero-crossing
  triggered), and peak/RMS meter — all in the skin's authentic viscolor palette.
- Authentic Winamp hotkeys.

### Platform integration
- Single-instance handoff (Unix socket / named pipe), media keys (MPRIS2 /
  MediaRemote / SMTC), and track notifications behind a per-OS abstraction layer
  (`interprocess`, `souvlaki`, `notify-rust`).
- One-shot startup update check against the GitHub Releases API.

### Distribution
- Linux: `.deb`, `.rpm`, Flatpak, Snap, tarball, and an AUR `PKGBUILD`.
- Windows: per-machine MSI (WiX 3) + portable ZIP.
- macOS: universal DMG (Intel + Apple Silicon).

[2.0.0]: https://github.com/all3f0r1/oneamp/releases/tag/v2.0.0
[1.0.0]: https://github.com/all3f0r1/oneamp/releases/tag/v1.0.0
