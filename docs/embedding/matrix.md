# Capabilities, limits and evidence

Evidence levels: **T** automated test (name given) · **C** compiled in CI
(job `embedding` or `test`) · **R** run by hand during development, not
automated · **—** not verified. "Simulated" means a memory output or a
local HTTP server, not a real device or network.

## Engine (`oneamp-core`, Linux desktop)

| capability | evidence |
|---|---|
| local playback, sample-exact | T `engine_local::plays_a_file_bit_exact_and_finishes` (simulated output) |
| start at a position without hearing the beginning | T `starts_at_a_position_without_playing_the_beginning` |
| prepare / start paused / resume / seek exact frame | T `load_paused_then_resume_and_seek_reaches_the_exact_frame` |
| seek in the last seconds, past the end | T `seeking_to_the_last_seconds_and_past_the_end_works` |
| gapless, same format | T `gapless_join_has_no_loss_or_duplication`, `remote_media_join_gaplessly_and_repeat` |
| gapless across rates (fixed output) | T `fixed_output_joins_different_rates_gaplessly` |
| format change without host (native output) | T `native_policy_reopens_for_a_new_format_without_the_host` |
| crossfade length exact, per-media ReplayGain | T `crossfade_overlaps_by_its_length_and_keeps_each_media_gain` |
| Repeat One gapless (local, remote) | T `repeat_one_replays_gaplessly_…`, `remote_media_join_gaplessly_and_repeat` |
| next media replaced before commit | T `replacing_the_next_media_cancels_the_old_preparation` |
| rapid command sequences, no leak between loads | T `abandoned_loads_never_leak_into_the_next_one` |
| slow event consumer, bounded memory | T `a_slow_event_consumer_keeps_memory_bounded`, `engine::events` unit tests |
| multichannel fold-down / passthrough | T `surround_is_folded_…`, `dsp::channels` unit tests |
| audible position vs consumed frames (±80 ms) | T `audible_position_tracks_what_the_device_consumed` (simulated clock) |
| route change: reopen, resume from audible frame | T `route_change_reopens_and_resumes_from_the_audible_frame` (simulated fault) |
| a setting is heard with the device's next block, what was decoded ahead included | T `a_setting_is_heard_at_once`; R through PipeWire: about 0.1 s |
| EQ AUTO by media id, global curve preserved | T `eq_auto_follows_the_media_and_never_overwrites_the_global_curve` |
| an auto preset starts with the first sample of its media | T `an_auto_preset_starts_with_the_first_sample_of_its_media` |
| the thread of the device never allocates | T `realtime::an_output_never_allocates`, `realtime::a_processor_never_allocates` |
| threads released (local, connect, stalled read, preparation) | T `threads::every_scenario_releases_its_threads` |
| Linux: the sound server's rate follows the media, or our resampler steps in; pause, move to another device, server gone | T `output::pulse::tests::*` (a server made for the tests); R on PipeWire: 24-bit files come out bit for bit at 44.1, 48 and 96 kHz |
| Linux without a server: cpal on a real ALSA device | R `remote_playback --device "Discard all samples…"` (null device: open, callbacks, gapless remote transition, 0 underruns) |
| cpal device loss → reopen | — (code path shared with the simulated route change; no hardware unplug test) |

## Remote (`http`)

| capability | evidence |
|---|---|
| on-demand via bounded Range requests | T `engine_http::on_demand_media_plays_exactly_through_ranged_requests` |
| seek through demuxer → byte range | T `seeking_remote_media_uses_the_demuxer_and_byte_ranges` |
| Range ignored (200): forward-only, seek refused | T `a_server_ignoring_range_plays_forward_only_and_refuses_seeks` |
| invalid `Content-Range` | T `an_invalid_content_range_fails_the_load` |
| cut transfer resumed at the exact byte (`If-Range`) | T `a_cut_transfer_resumes_at_the_exact_byte` |
| resource changed → `ResourceChanged`, no splice | T `a_resource_changed_mid_read_is_an_error_not_a_splice` |
| 401 → one renewal, identity kept | T `an_expired_access_is_renewed_once_and_the_identity_is_kept` |
| renewal refused / rejected again → final, no loop | T `a_refused_renewal_…`, `a_renewed_access_rejected_again_is_final` |
| 403 never renewed | T `forbidden_is_a_refusal_and_never_triggers_renewal` |
| concurrent renewals coordinated | T `access::tests::concurrent_rejections_renew_once` |
| redirects: secrets kept to the origin, refusal policy | T `redirects_never_carry_secrets_to_another_origin` |
| credentials redacted in errors / Debug | T `error::tests::redact_url_…`, `access::tests::static_access_…`, `a_renewed_access_rejected_again_is_final` |
| cancel during connect / read / preparation | T `threads::every_scenario_releases_its_threads`, `stream_responsiveness` |
| live ICY stream, titles, no seek | T `live_streams_carry_icy_titles_and_cannot_seek`, `http_stream` unit tests |
| playlist files followed, never for on-demand media | T `a_link_to_a_playlist_plays_the_first_stream_that_works` |
| HLS/DASH refused with a clear error | T `segmented_delivery_is_refused_with_a_clear_error` |
| transcode starting mid-media (`timeline_offset`) | T `a_delivery_starting_mid_media_reports_the_media_timeline` |
| against a real Tesserafin server | — |

## Formats (gapless claims)

Each encoded from a sound whose formula is known, and compared with it:
T `formats::each_format_comes_out_whole_and_in_its_place`.

| format | exact start and length |
|---|---|
| WAV, AIFF, FLAC, ALAC (bare, Ogg, MP4, CAF, Matroska) | yes |
| MP3 with a LAME tag | yes |
| AAC in MP4 with an edit list or an iTunes tag, in CAF | yes |
| Vorbis in Ogg and WebM | yes |
| Opus in Ogg, WebM and MP4, up to 7.1 | yes |
| MP3 without a tag, MP2, ADTS AAC, fragmented MP4 without an edit list | what the encoder added at the start stays: nothing in the file says how much |
| HE-AAC, HE-AAC v2 | R: full band, rate, channels and length on conformance streams |

| on all of them | evidence |
|---|---|
| a seek gives what playing up to there would | T `formats::going_somewhere_gives_what_playing_up_to_there_does`: to the sample; Opus within −90 dBFS; lossy formats in Matroska within the millisecond its clock has |
| remote files are opened and entered with small reads | T `formats::little_is_read_of_a_remote_file` |
| a damaged packet costs its own length | T `formats::a_damaged_packet_costs_no_more_than_itself` |
| no damage panics, hangs or gives NaN | T `formats::no_damage_stops_the_player`; R > 900 000 damaged files |
| files joined together, chained Ogg, format changes on the way | T `formats::files_joined_end_to_end_…`, `engine_local::a_media_that_changes_its_format_…` |

## Processor, desktop players, other platforms

| surface | evidence | limits |
|---|---|---|
| `dsp::Processor` (bypass exactness, ramps, flush, reset, fold-down, sanitizing) | T `dsp::tests::*`, `dsp::stages::tests::*` | stereo stages need ≤ 2 channels (fold or passthrough) |
| settings JSON (versioning, migration, sanitizing) | T `settings::tests::*` | — |
| desktop app | C + T (its unit tests); R in a nested X server: playback, equalizer, playlist, skins, mini mode, a profile of 1.4.2 taken over | file dialogs and Windows / macOS not run by hand |
| CLI (no skins/tags/desktop deps) | C; R `remote_playback` example (same engine) | CLI itself not run against a device |
| WebAssembly module | C `embedding` (wasm32 build, zero imports); T `test-worklet.mjs` in Node; T `browser-test/test-browser.mjs` in Chromium + Firefox (`OfflineAudioContext`) | not run in Safari/WebKit or on a live `AudioContext`; `setParams` allocates in wasm |
| Android bridge | C `embedding` (aarch64 + armv7 + x86_64 Android, with and without the player, JNI export count, 16 KB pages); T `wire` unit tests; R+CI Kotlin example on a desktop JVM (processor, player, file, HTTP via `AccessCallback`) | **not run on ART, emulator or device** |
| macOS / Windows | C `cross-platform-check` (`cargo check --all --all-targets`, lib tests) | engine integration tests run on Linux only |

## Known limits

* A transition is committed ~1 s (output buffer) before it is heard.
* Position accuracy is bounded by the latency the backend reports.
* `MultichannelMode::Passthrough` disables EQ, loudness, balance, mono.
* Pump threads stuck in a stalled socket outlive cancellation until the
  body timeout (ranged) or the OS (live).
* A remote MP3 or ADTS stream of varying bitrate without an index is
  entered at about the place asked for (≤ 0.35 s off in tests).
* Files joined together: over HTTP, the length is that of the first when
  less than 256 KiB follow it. Everything plays.
* HE-AAC streams that need six patches of the upper band where the standard
  allows five play that part without its upper half.
* HLS/DASH need a host adapter.
