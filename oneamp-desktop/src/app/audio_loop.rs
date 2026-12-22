//! Audio-engine plumbing: routing playback requests, draining engine
//! events back into the app, and telling the engine what plays next.
//!
//! Kept separate from `app/mod.rs` so the audio-side wiring (event
//! enum match arms, MPRIS / notification side-effects, request-next
//! re-entrancy) can evolve without scrolling through hundreds of
//! lines of UI dispatch.

use super::{OneAmpApp, PlaybackState};
use crate::audio::Transport;
use oneamp_core::{
    AudioCommand, ErrorCategory, MediaDescriptor, MediaId, PlayerError, Problem, RepeatMode,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

impl OneAmpApp {
    /// Make the entry at `index` current and play it.
    pub(super) fn play_entry(&mut self, index: usize) {
        self.playlist.set_current(index);
        self.play_current();
    }

    /// Play a file or URL: its entry when the playlist has it, else a new
    /// one at the end.
    pub(super) fn play_path(&mut self, path: PathBuf) {
        let known = self.playlist.entries().iter().position(|e| e.path == path);
        let index = known.unwrap_or_else(|| {
            self.playlist.add_track(path);
            self.playlist.len() - 1
        });
        self.play_entry(index);
    }

    /// Play the current entry. When its file is gone, the next one that is
    /// there takes its place.
    fn play_current(&mut self) {
        let mut missing = Vec::new();
        while let Some(index) = self.playlist.current_index() {
            let entry = &mut self.playlist.entries_mut()[index];
            if !crate::session::is_missing(&entry.path) {
                self.load(index);
                break;
            }
            entry.problem = Some(Problem::Missing);
            missing.push(entry.display_name());
            if self.repeat_off_at_end() || self.playlist.next_entry().is_none() {
                self.transport(Transport::Stop);
                break;
            }
        }
        match missing.as_slice() {
            [] => {}
            [name] => self.push_toast(format!("File not found: {name}"), Duration::from_secs(3)),
            names => self.push_toast(
                format!("{} files not found", names.len()),
                Duration::from_secs(3),
            ),
        }
    }

    /// Hand the entry at `index` to the engine.
    fn load(&mut self, index: usize) {
        let Some(mut media) = self.media_for(index) else {
            return;
        };
        // What was announced as the next media is moot: `Load` drops it on
        // the engine side, and it must not match this load's `TrackLoaded`.
        self.pending_next = None;
        // Starting a track means going on past it.
        self.stop_after_current = false;
        let path = self.playlist.entries()[index].path.clone();
        self.recent.add_file(path.clone());
        // The engine reaches the start position before the first sample is
        // output, so the beginning is never heard.
        if !oneamp_core::is_stream_url(&path)
            && let Some(start) = self.resume_position_for(&path)
        {
            media = media.starting_at(Duration::from_secs_f32(start));
            self.push_toast(
                format!(
                    "Resumed at {:02}:{:02}",
                    (start as u32) / 60,
                    (start as u32) % 60
                ),
                Duration::from_millis(1800),
            );
        }
        self.audio.send_command(AudioCommand::Load {
            media,
            paused: false,
        });
    }

    /// What the engine needs to play the entry at `index`.
    fn media_for(&self, index: usize) -> Option<MediaDescriptor> {
        let path = &self.playlist.entries().get(index)?.path;
        let media = MediaDescriptor::from_path_or_url(path)
            .with_listening_context(self.playlist.listening_context(index));
        Some(match self.analyzed_gain_for(path) {
            Some(gain) => media.with_gain(gain),
            None => media,
        })
    }

    /// The entry the engine knows as `id`, preferably the current one.
    fn entry_index(&self, id: &MediaId) -> Option<usize> {
        let entries = self.playlist.entries();
        let is = |i: &usize| entries[*i].path.to_string_lossy() == id.as_str();
        self.playlist
            .current_index()
            .filter(is)
            .or_else(|| (0..entries.len()).find(is))
    }

    /// Path of the track being heard. It comes from the playlist: a media
    /// id only holds the printable form of a file name.
    pub(super) fn playing_path(&self) -> Option<PathBuf> {
        let id = &self.state.current_track.as_ref()?.id;
        Some(match self.entry_index(id) {
            Some(i) => self.playlist.entries()[i].path.clone(),
            None => PathBuf::from(id.as_str()),
        })
    }

    /// No station is listened to any more.
    fn forget_song(&mut self) {
        for e in self.playlist.entries_mut() {
            e.now_playing = None;
        }
    }

    /// Files that were gone may be back: a drive plugged in again.
    pub(super) fn recheck_missing(&mut self) {
        for e in self.playlist.entries_mut() {
            if e.problem == Some(Problem::Missing) && !crate::session::is_missing(&e.path) {
                e.problem = None;
            }
        }
    }

    /// Where `path` should start: the restored session's playhead for the
    /// track that was current at exit (once), else the long-file resume
    /// slot when the user opted in.
    fn resume_position_for(&mut self, path: &Path) -> Option<f32> {
        if let Some((p, pos)) = self.session_resume.take()
            && p == path
        {
            return Some(pos);
        }
        if !self.config.resume_long_files {
            return None;
        }
        // Slots only exist for files past the long-file threshold
        // (`maybe_persist_resume`), and are removed near the end.
        self.resume
            .get(path)
            .filter(|&saved| saved >= crate::resume_store::RESUME_MIN_OFFSET_SECS)
    }

    /// Carry out a playback control, whichever surface it comes from.
    pub(super) fn transport(&mut self, control: Transport) {
        use PlaybackState::{Paused, Playing, Stopped};
        use Transport as T;
        self.recheck_missing();
        match (control, self.state.playback) {
            (T::Play | T::Pause | T::Toggle | T::MediaPlay, Paused) => {
                self.audio.send_command(AudioCommand::Resume);
                self.state.playback = Playing;
            }
            (T::Pause | T::Toggle | T::MediaPause, Playing) => {
                self.audio.send_command(AudioCommand::Pause);
                self.state.playback = Paused;
            }
            (T::Play, Playing | Stopped) | (T::Toggle | T::MediaPlay, Stopped) => {
                if self.playlist.start_entry().is_some() {
                    self.play_current();
                } else if control == T::Play && self.playlist.is_empty() {
                    // Winamp's answer to Play with nothing to play.
                    self.open_files_replace();
                }
            }
            (T::MediaPlay, Playing) | (T::Pause, Stopped) | (T::MediaPause, Paused | Stopped) => {}
            (T::Stop, _) => {
                self.audio.send_command(AudioCommand::Stop);
                self.state.stop();
                // Playback ends now, not at the end of this track.
                self.stop_after_current = false;
            }
            (T::Next, _) => {
                if self.playlist.next_entry().is_some() {
                    self.play_current();
                }
            }
            (T::Previous, _) => {
                if self.playlist.previous_entry().is_some() {
                    self.play_current();
                }
            }
        }
    }

    /// The current track is over, played to its end or not: go on with the
    /// next one, unless this is where playback stops.
    fn advance(&mut self) {
        let stop_here = std::mem::take(&mut self.stop_after_current);
        if stop_here {
            self.push_toast("Stopped at end of track", Duration::from_millis(2000));
        }
        // Repeat off stops after the last track, which stays current.
        if !stop_here && !self.repeat_off_at_end() && self.playlist.next_entry().is_some() {
            self.play_current();
        } else {
            // A real Stop, so that every window hears of it.
            self.transport(Transport::Stop);
        }
    }

    /// The engine reported an error, `fatal` when playback stopped on it.
    fn playback_error(&mut self, id: Option<&MediaId>, error: &PlayerError, fatal: bool) {
        if error.category == ErrorCategory::Cancelled {
            // A stop or a replaced load, confirmed.
            return;
        }
        let Some(id) = id.filter(|_| fatal) else {
            self.push_toast(error.message.clone(), Duration::from_secs(3));
            return;
        };
        let failed = self.entry_index(id);
        if self.blame(id, error) && (failed.is_none() || failed == self.playlist.current_index()) {
            self.advance();
        }
    }

    /// The media `id` can't be played. When that is its own doing, its
    /// entry is marked and `true` returned: playback goes on without it.
    /// A stream that dropped or an audio output that is gone may come back
    /// instead: playback waits, and Play tries again from the same place.
    fn blame(&mut self, id: &MediaId, error: &PlayerError) -> bool {
        let stream = oneamp_core::is_stream_url(Path::new(id.as_str()));
        if error.category == ErrorCategory::Output || (stream && error.recoverable) {
            self.push_toast(error.message.clone(), Duration::from_secs(4));
            return false;
        }
        let problem = if error.category == ErrorCategory::NotFound && !stream {
            Problem::Missing
        } else {
            Problem::Unplayable(error.message.clone())
        };
        let mut name = id.as_str().to_string();
        if let Some(i) = self.entry_index(id) {
            let entry = &mut self.playlist.entries_mut()[i];
            name = entry.display_name();
            entry.problem = Some(problem.clone());
        }
        self.push_toast(format!("{name}: {problem}"), Duration::from_secs(4));
        true
    }

    /// The current track is the playlist's last and Repeat is off:
    /// playback ends with it.
    fn repeat_off_at_end(&self) -> bool {
        self.state.repeat_mode == RepeatMode::Off && self.playlist.at_end()
    }

    /// Arm/disarm "stop after current". The engine gets the flag too so
    /// it can refuse gapless swaps, crossfades and repeat restarts —
    /// none of those emit `Finished`, which is where the UI side stops.
    pub(super) fn toggle_stop_after_current(&mut self) {
        self.stop_after_current = !self.stop_after_current;
        self.audio
            .send_command(AudioCommand::SetStopAfterCurrent(self.stop_after_current));
        let msg = if self.stop_after_current {
            "Will stop after current track"
        } else {
            "Stop after current — cancelled"
        };
        self.push_toast(msg, std::time::Duration::from_millis(1800));
    }

    /// Process audio events from engine. Returns the collected events so
    /// they can be forwarded to windows that need playback state.
    pub(super) fn process_audio_events(&mut self) -> Vec<oneamp_core::AudioEvent> {
        let mut events = Vec::new();
        while let Some(event) = self.audio.try_recv_event() {
            // Mirror every audio-side state change onto the MPRIS bus so
            // the desktop's media widget tracks the player. This and the
            // app state come before the local match, whose `Finished` and
            // `Error` arms move on to another track.
            if let Some(mpris) = self.mpris.as_mut() {
                mpris.sync_audio_event(&event);
            }
            self.state.handle_audio_event(event.clone());
            match &event {
                oneamp_core::AudioEvent::Error {
                    media_id,
                    error,
                    fatal,
                    ..
                } => self.playback_error(media_id.as_ref(), error, *fatal),
                oneamp_core::AudioEvent::NextFailed { media_id, error } => {
                    // The entry after it is announced instead, at the next
                    // position update.
                    if self.blame(media_id, error) {
                        self.pending_next = None;
                    }
                }
                oneamp_core::AudioEvent::Finished => {
                    // A track that ran to completion has no resume slot
                    // to keep — wipe the entry so the next listen starts
                    // fresh. `current_track` still is the one that just
                    // ended.
                    if let Some(path) = self.playing_path() {
                        self.resume.remove(&path);
                    }
                    self.advance();
                }
                // Spectrum + waveform are no longer routed through the
                // event channel — the audio thread publishes directly
                // into `AudioEngine`'s ArcSwap and UI consumers poll it
                // each frame. See O17 in AUDIO_OBJECTIVES.md.
                oneamp_core::AudioEvent::Position { position, duration } => {
                    self.sync_next();
                    let total = duration.map_or(0.0, |d| d.as_secs_f32());
                    self.maybe_persist_resume(position.as_secs_f32(), total);
                }
                oneamp_core::AudioEvent::TrackLoaded { track, .. } => {
                    let entry = self.entry_index(&track.id);
                    // The engine went on to the media announced as the next
                    // one, joining it gaplessly or in a crossfade: the
                    // playlist follows.
                    if self.pending_next.take().as_ref() == Some(&track.id) {
                        match entry {
                            Some(i) if self.playlist.peek_next_index() != Some(i) => {
                                self.playlist.set_current(i);
                            }
                            _ => {
                                self.playlist.next_entry();
                            }
                        }
                    }
                    // Fire a desktop toast for the newly-loaded track —
                    // opt-in via Options menu so a multi-hour playlist
                    // doesn't carpet-bomb the user's notification stack.
                    if self.config.track_notifications_enabled {
                        self.notifications.notify_track(track);
                    }
                    // EQ AUTO is resolved by the engine from the media id.
                    self.forget_song();
                    if let Some(i) = entry {
                        let entry = &mut self.playlist.entries_mut()[i];
                        entry.problem = None;
                        entry.complete(track);
                    }
                }
                oneamp_core::AudioEvent::IcyMetadata(title) => {
                    let song = (!title.is_empty()).then(|| title.clone());
                    if self.config.track_notifications_enabled && song.is_some() {
                        self.notifications.notify_icy(title);
                    }
                    let playing = self.state.current_track.as_ref();
                    if let Some(i) = playing.and_then(|t| self.entry_index(&t.id)) {
                        self.playlist.entries_mut()[i].now_playing = song;
                    }
                }
                oneamp_core::AudioEvent::Stopped => self.forget_song(),
                oneamp_core::AudioEvent::StreamReconnecting { attempt } => {
                    self.push_toast(
                        format!("Stream lost — reconnecting (try {})…", attempt),
                        std::time::Duration::from_millis(2000),
                    );
                }
                oneamp_core::AudioEvent::StreamReconnected => {
                    self.push_toast("Stream reconnected", std::time::Duration::from_millis(1800));
                }
                oneamp_core::AudioEvent::StreamReconnectFailed => {
                    self.push_toast(
                        "Stream lost — gave up",
                        std::time::Duration::from_millis(2400),
                    );
                }
                _ => {}
            }
            events.push(event);
        }
        events
    }

    /// Drain the background GitHub Releases check at most once per
    /// frame. On the first `Some(info)` from the channel we compare
    /// against `config.last_notified_update_version` — same version
    /// means the user has already seen this toast on a previous
    /// launch and we silently move on. New version means: fire a
    /// notification, persist the version (saving config so subsequent
    /// launches respect the dedup), and we're done forever for this
    /// session (the checker is consumed after one read).
    ///
    /// All errors are swallowed: a failed config.save just means the
    /// user gets a duplicate toast on next launch — minor papercut,
    /// not worth surfacing.
    pub(super) fn poll_update_checker(&mut self) {
        match self.update_checker.poll() {
            Some(info) => {
                if self.config.last_notified_update_version.as_deref()
                    == Some(info.latest_version.as_str())
                {
                    // Already announced this version on a previous launch.
                    // A manual click still deserves explicit feedback —
                    // the user just asked us to check.
                    if self.manual_update_check_pending.take().is_some() {
                        self.push_toast(
                            format!("Update {} is available", info.latest_version),
                            std::time::Duration::from_millis(2400),
                        );
                    }
                    return;
                }
                self.notifications
                    .notify_update(&info.latest_version, &info.release_url);
                // A manual click also gets the in-app toast so the user
                // doesn't have to wait for the OS notification to land
                // (some desktops batch them out by several seconds).
                if self.manual_update_check_pending.take().is_some() {
                    self.push_toast(
                        format!("Update {} is available", info.latest_version),
                        std::time::Duration::from_millis(2400),
                    );
                }
                self.config.last_notified_update_version = Some(info.latest_version);
                // Route through the canonical persist path so the save mirrors
                // live state (volume / EQ / balance / …) onto self.config first.
                // A direct `self.config.save()` here would race the audio echo —
                // any slider the user nudged in the first few seconds before the
                // GitHub check returns would get clobbered with the boot-time
                // value sitting in `self.config`.
                self.flush_config();
            }
            None => {
                // Check finished without a newer version. Stay silent on
                // the startup poll (boot is noisy enough), but if the
                // user explicitly asked via the menu, give them the "all
                // clear" signal so they know the check ran.
                if self.update_checker.is_done()
                    && self.manual_update_check_pending.take().is_some()
                {
                    self.push_toast(
                        "You're on the latest version",
                        std::time::Duration::from_millis(2200),
                    );
                }
            }
        }
    }

    /// Update the resume store with the current playhead position,
    /// throttled to once every `SAVE_INTERVAL_SECS`. Only writes for
    /// local files long enough to justify a resume slot; URLs and
    /// short tracks are skipped. Past `FINISH_THRESHOLD_RATIO` we
    /// remove the entry instead of updating — listening to the last
    /// 3 % of an audiobook should not pin the slot at 99 % forever.
    pub(super) fn maybe_persist_resume(&mut self, current: f32, total: f32) {
        if !self.config.resume_long_files {
            return;
        }
        if total < crate::resume_store::RESUME_MIN_DURATION_SECS {
            return;
        }
        // Throttle: skip the upsert until SAVE_INTERVAL_SECS have
        // elapsed since the last write.
        let now = std::time::Instant::now();
        if let Some(last) = self.last_resume_save_at
            && now.duration_since(last).as_secs() < crate::resume_store::SAVE_INTERVAL_SECS
        {
            return;
        }
        let Some(path) = self.playing_path() else {
            return;
        };
        if oneamp_core::is_stream_url(&path) {
            return;
        }
        let ratio = current / total;
        if ratio >= crate::resume_store::FINISH_THRESHOLD_RATIO {
            self.resume.remove(&path);
        } else {
            self.resume.upsert(&path, current);
        }
        self.last_resume_save_at = Some(now);
        // Write through on every throttled tick so a crash loses at most
        // SAVE_INTERVAL_SECS of progress (the file is a few hundred bytes).
        if let Some(path) = crate::resume_store::default_path()
            && let Err(e) = self.resume.save(&path)
        {
            eprintln!("Failed to save resume store: {}", e);
        }
    }

    /// Keep the engine's "next media" in step with the playlist. The
    /// engine prepares it ahead of time and joins it gaplessly (or
    /// crossfades) on its own; this only says *what* comes next. No next
    /// at the end with Repeat off — the engine then finishes and
    /// `Finished` decides.
    pub(super) fn sync_next(&mut self) {
        let media = if self.repeat_off_at_end() {
            None
        } else {
            self.playlist
                .peek_next_index()
                .and_then(|i| self.media_for(i))
        };
        let id = media.as_ref().map(|m| m.id.clone());
        if id != self.pending_next {
            self.audio.send_command(AudioCommand::SetNext(media));
            self.pending_next = id;
        }
    }
}
