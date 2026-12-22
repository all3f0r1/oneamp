//! Playlist management module
//!
//! This module provides comprehensive playlist functionality including:
//! - Playlist creation and manipulation
//! - Shuffle mode with reproducible seeds
//! - Playlist persistence (.m3u/.pls formats)
//! - Queue system for temporary playback
//! - Sorting and searching capabilities

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use crate::TrackInfo;

/// Why an entry can't be played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The file isn't there: drive unplugged, file moved.
    Missing,
    /// It couldn't be read or decoded; this says why.
    Unplayable(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("File not found"),
            Self::Unplayable(why) => f.write_str(why),
        }
    }
}

/// Represents a single entry in a playlist
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlaylistEntry {
    /// Path to the audio file
    pub path: PathBuf,
    /// Track title (from metadata or filename)
    pub title: Option<String>,
    /// Artist name
    pub artist: Option<String>,
    /// Album name
    pub album: Option<String>,
    /// Duration in seconds
    pub duration: Option<f32>,
    /// Track number as it appears in the file's metadata. Parsed best-
    /// effort: ID3v2 / Vorbis often write `"3/12"` (track 3 of 12); we
    /// keep only the leading integer. Old playlists deserialize with
    /// `None` thanks to `#[serde(default)]`.
    #[serde(default)]
    pub tracknumber: Option<u32>,
    /// Release year. Parsed from ID3v2 `TDRC` / Vorbis `DATE`. We strip
    /// down to the leading 4-digit year so a `"1994-07-15"` tag still
    /// surfaces `1994`. Old playlists deserialize with `None`.
    #[serde(default)]
    pub year: Option<u32>,
    /// Genre tag — taken verbatim from metadata. Old playlists
    /// deserialize with `None`.
    #[serde(default)]
    pub genre: Option<String>,
    /// Set by the host when the entry turned out not to be playable. It
    /// stays in the list, and "next" and "previous" pass over it.
    #[serde(skip)]
    pub problem: Option<Problem>,
}

impl PlaylistEntry {
    /// Create a new playlist entry from a path
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            title: None,
            artist: None,
            album: None,
            duration: None,
            tracknumber: None,
            year: None,
            genre: None,
            problem: None,
        }
    }

    /// Entry for `path` with its tags read from disk. Unreadable files
    /// still get an entry titled with the file name, and a stream's is
    /// titled with its URL until it says what it plays.
    pub fn from_file(path: PathBuf) -> Self {
        let mut entry = Self::new(path.clone());
        if crate::is_stream_url(&path) {
            entry.title = path.to_str().map(str::to_string);
            return entry;
        }
        match TrackInfo::from_file(&path) {
            Ok(info) => {
                // Title falls back to the filename so an untagged file still
                // shows *something*. Keep the metadata-derived title when
                // present — the template formatter prefers `{artist} -
                // {title}` and would otherwise drop into the filename
                // fallback for half the library.
                entry.title = info.title.or_else(|| {
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_string)
                });
                entry.artist = info.artist;
                entry.album = info.album;
                entry.tracknumber = info.tracknumber;
                entry.year = info.year;
                entry.duration = info.duration.map(|d| d.as_secs_f32());
                entry.genre = info.genre;
            }
            _ => {
                entry.title = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string);
            }
        }

        entry
    }

    /// Create a playlist entry with metadata
    pub fn with_metadata(
        path: PathBuf,
        title: Option<String>,
        artist: Option<String>,
        album: Option<String>,
        duration: Option<f32>,
    ) -> Self {
        Self {
            path,
            title,
            artist,
            album,
            duration,
            tracknumber: None,
            year: None,
            genre: None,
            problem: None,
        }
    }

    /// Filename stem (without extension), used as the last-resort
    /// display value when every metadata field is missing.
    pub fn filename_stem(&self) -> String {
        self.path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Unknown")
            .to_string()
    }

    /// Get display name (title or filename). Kept for callers that
    /// haven't been migrated to [`format_display`] yet — the result is
    /// equivalent to `format_display("{title}")`.
    pub fn display_name(&self) -> String {
        self.title.clone().unwrap_or_else(|| self.filename_stem())
    }

    /// Render the entry against a user-defined template.
    ///
    /// Supported placeholders:
    /// - `{artist}` / `{title}` / `{album}` / `{genre}`
    /// - `{tracknumber}` — two-digit zero-padded, e.g. `03`
    /// - `{year}` — 4-digit year
    /// - `{duration}` — `M:SS` (e.g. `4:07`)
    /// - `{filename}` — file stem without extension
    ///
    /// Missing fields become empty strings, then the result is cleaned
    /// up: runs of whitespace/separator characters that surround a now-
    /// empty token are collapsed, and dangling separators at either end
    /// are trimmed. If the formatted output ends up empty (the template
    /// referenced only missing fields), falls back to the filename stem
    /// — same safety net Winamp/foobar2000 apply, so a freshly-added
    /// untagged file never shows as a blank row.
    pub fn format_display(&self, template: &str) -> String {
        let raw = expand_template(template, self);
        let cleaned = collapse_empty_separators(&raw);
        if cleaned.is_empty() {
            self.filename_stem()
        } else {
            cleaned
        }
    }
}

/// Substitute `{token}` placeholders against `entry`. Unknown tokens
/// are left in place so the user can see the typo instead of having it
/// silently swallowed.
fn expand_template(template: &str, entry: &PlaylistEntry) -> String {
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{'
            && let Some(end) = template[i + 1..].find('}')
        {
            let token = &template[i + 1..i + 1 + end];
            out.push_str(&render_token(token, entry));
            i += end + 2;
            continue;
        }
        // Push the next char (preserve UTF-8 multi-byte sequences).
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn render_token(token: &str, entry: &PlaylistEntry) -> String {
    match token {
        "artist" => entry.artist.clone().unwrap_or_default(),
        "title" => entry.title.clone().unwrap_or_default(),
        "album" => entry.album.clone().unwrap_or_default(),
        "genre" => entry.genre.clone().unwrap_or_default(),
        "tracknumber" => entry
            .tracknumber
            .map(|n| format!("{:02}", n))
            .unwrap_or_default(),
        "year" => entry.year.map(|n| n.to_string()).unwrap_or_default(),
        "duration" => entry
            .duration
            .map(|d| {
                let total = d.max(0.0) as u32;
                format!("{}:{:02}", total / 60, total % 60)
            })
            .unwrap_or_default(),
        "filename" => entry.filename_stem(),
        // Unknown placeholder — echo it back so a user typo (`{titl}`)
        // is visible rather than silently swallowed. Keeps the
        // template-debug loop fast.
        other => format!("{{{}}}", other),
    }
}

/// Trim and merge runs of separator-only segments that bracket a
/// missing token. Without this, `"{artist} - {title}"` against an
/// entry with no artist renders as `" - Song"`; we want `"Song"`.
///
/// Heuristic: split on whitespace, drop empty segments, then collapse
/// segments that contain only separator characters (`-`, `–`, `—`, `/`,
/// `|`, `·`) when they sit at the start, the end, or next to another
/// separator segment.
fn collapse_empty_separators(s: &str) -> String {
    fn is_sep_only(seg: &str) -> bool {
        !seg.is_empty()
            && seg
                .chars()
                .all(|c| matches!(c, '-' | '–' | '—' | '/' | '|' | '·'))
    }
    let segments: Vec<&str> = s.split_whitespace().collect();
    let mut out: Vec<&str> = Vec::with_capacity(segments.len());
    for seg in segments {
        if is_sep_only(seg) {
            // Drop trailing separator (nothing follows) or back-to-back
            // separator (previous slot is already a separator).
            match out.last().copied() {
                None => continue,
                Some(prev) if is_sep_only(prev) => continue,
                _ => {}
            }
        }
        out.push(seg);
    }
    while out.last().is_some_and(|seg| is_sep_only(seg)) {
        out.pop();
    }
    out.join(" ")
}

/// Resolve a track path from an M3U line against the playlist file's
/// directory. Absolute paths (and anything when there's no base dir) are
/// returned verbatim; relative paths are joined onto `base_dir`. Windows
/// drive-absolute paths written with backslashes are treated as absolute.
fn resolve_track_path(raw: &str, base_dir: Option<&Path>) -> PathBuf {
    let candidate = PathBuf::from(raw);
    // A radio / podcast URL is never relative to the playlist's folder.
    let is_absolute = crate::is_stream_url(&candidate)
        || candidate.is_absolute()
        // Catch Windows-style `C:\...` even when parsed on Unix.
        || raw.as_bytes().get(1) == Some(&b':')
        || raw.starts_with('\\')
        // Catch Unix-rooted `/abs/...` on Windows, where `is_absolute()`
        // returns false for want of a drive letter. M3U lists routinely
        // use `/`-rooted paths regardless of host OS — honour them verbatim
        // rather than anchoring to the playlist dir.
        || raw.starts_with('/');
    match base_dir {
        Some(dir) if !is_absolute => dir.join(candidate),
        _ => candidate,
    }
}

/// Express `target` relative to `base_dir` when it lives underneath it,
/// otherwise return it unchanged (absolute). Kept deliberately simple — it
/// strips a shared prefix rather than computing `../` chains, which covers
/// the common "playlist sits at the library root" layout that Winamp
/// produces. No filesystem access, so it's safe for not-yet-existing paths.
fn relativize_path(target: &Path, base_dir: Option<&Path>) -> PathBuf {
    match base_dir {
        Some(dir) => target
            .strip_prefix(dir)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| target.to_path_buf()),
        None => target.to_path_buf(),
    }
}

/// Sort order for playlist entries
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    /// Sort by title
    Title,
    /// Sort by artist
    Artist,
    /// Sort by album
    Album,
    /// Sort by file path
    Path,
    /// Sort by duration
    Duration,
}

/// Playlist structure with advanced features
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playlist {
    /// Name of the playlist
    pub name: String,
    /// List of entries
    entries: Vec<PlaylistEntry>,
    /// Current playing index
    current_index: Option<usize>,
    /// Shuffle on/off. Not saved with the list: the host keeps the setting
    /// and applies it with [`Playlist::set_shuffle`].
    #[serde(skip)]
    shuffle_enabled: bool,
    /// The current shuffle pass: every entry once, in playing order. Empty
    /// while shuffle is off.
    #[serde(skip)]
    shuffle_order: Vec<usize>,
    #[serde(skip, default = "random_seed")]
    shuffle_seed: u64,
    /// Entries left behind in the current shuffle pass, however they came
    /// to play (in order, queued, picked by hand). Never holds the current
    /// one.
    #[serde(skip)]
    played: BTreeSet<usize>,
    /// Where playback goes on when the current entry was removed from the
    /// list: the index of the one that took its place.
    #[serde(skip)]
    resume_at: usize,
    /// Explicit "play next" queue (Winamp's jump-to-file queue), in the
    /// order the user asked. Goes before sequential and shuffle order.
    /// Entries are referenced by index, like every field here, and follow
    /// the same track through edits (see [`Playlist::remap`]).
    #[serde(skip)]
    queue: Vec<usize>,
    /// Entries left behind, most recent last: what "previous" goes back to
    /// in shuffle. Capped to [`Playlist::HISTORY_CAP`].
    #[serde(skip)]
    history: Vec<usize>,
    /// UI selection (multi-select). Skipped from serialization — selection
    /// is transient view state, not a property of the playlist.
    #[serde(skip)]
    selected: BTreeSet<usize>,
    /// Anchor for shift+click range selection. Skipped from serialization
    /// for the same reason as `selected`.
    #[serde(skip)]
    last_clicked: Option<usize>,
}

impl Default for Playlist {
    fn default() -> Self {
        Self::new(String::new())
    }
}

impl Playlist {
    /// Create a new empty playlist
    pub fn new(name: String) -> Self {
        Self {
            name,
            entries: Vec::new(),
            current_index: None,
            shuffle_enabled: false,
            shuffle_order: Vec::new(),
            shuffle_seed: random_seed(),
            played: BTreeSet::new(),
            resume_at: 0,
            queue: Vec::new(),
            history: Vec::new(),
            selected: BTreeSet::new(),
            last_clicked: None,
        }
    }

    /// Bounds the memory "previous" takes on very long listening sessions.
    const HISTORY_CAP: usize = 1000;

    /// Add a file path as a new entry, dedup'd on path. Auto-loads metadata
    /// via `TrackInfo::from_file`; on failure the entry still gets added with
    /// just the filename. Sets `current_index` to 0 when the list was empty
    /// so a fresh playlist is immediately playable.
    pub fn add_track(&mut self, path: PathBuf) {
        if self.entries.iter().any(|e| e.path == path) {
            return;
        }

        let entry = PlaylistEntry::from_file(path);
        self.entries.push(entry);
        if self.entries.len() == 1 {
            self.current_index = Some(0);
        }
        if self.shuffle_enabled {
            self.regenerate_shuffle();
        }
    }

    /// Re-read tags from disk for the entry at `index` and overwrite
    /// the cached metadata. Called by the tag editor after a successful
    /// write so the playlist row picks up the user's edits without a
    /// restart. Out-of-range indices and unreadable files are no-ops.
    pub fn refresh_entry_metadata(&mut self, index: usize) {
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        let path = entry.path.clone();
        if let Ok(info) = TrackInfo::from_file(&path) {
            entry.title = info.title.or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            });
            entry.artist = info.artist;
            entry.album = info.album;
            entry.tracknumber = info.tracknumber;
            entry.year = info.year;
            entry.duration = info.duration.map(|d| d.as_secs_f32());
            entry.genre = info.genre;
        }
    }

    /// Remove the entry at `index`. When it is the current one, nothing is
    /// current any more and playback goes on with the entry that took its
    /// place. Out-of-range indices are no-ops.
    pub fn remove_track(&mut self, index: usize) {
        if index >= self.entries.len() {
            return;
        }
        self.entries.remove(index);
        if self.current_index == Some(index) {
            self.resume_at = index;
        } else if self.resume_at > index {
            self.resume_at -= 1;
        }
        self.remap(|i| match i.cmp(&index) {
            std::cmp::Ordering::Less => Some(i),
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some(i - 1),
        });
    }

    /// Move the entry at `from` to position `to`, sliding the entries in
    /// between over by one. Backs playlist drag-reorder. Out-of-range
    /// indices and `from == to` are no-ops.
    pub fn move_entry(&mut self, from: usize, to: usize) {
        let len = self.entries.len();
        if from >= len || to >= len || from == to {
            return;
        }
        let entry = self.entries.remove(from);
        self.entries.insert(to, entry);
        self.remap(|i| {
            Some(if i == from {
                to
            } else if from < i && i <= to {
                i - 1
            } else if to <= i && i < from {
                i + 1
            } else {
                i
            })
        });
    }

    /// Make every reference to an entry follow it after an edit. `f` maps
    /// an old index to the new one, or to `None` when the entry is gone.
    fn remap(&mut self, f: impl Fn(usize) -> Option<usize>) {
        self.current_index = self.current_index.and_then(&f);
        self.last_clicked = self.last_clicked.and_then(&f);
        for list in [&mut self.queue, &mut self.history, &mut self.shuffle_order] {
            *list = list.iter().filter_map(|&i| f(i)).collect();
        }
        for set in [&mut self.selected, &mut self.played] {
            *set = set.iter().filter_map(|&i| f(i)).collect();
        }
    }

    /// The current entry is being left for another one.
    fn leave_current(&mut self) {
        let Some(current) = self.current_index else {
            return;
        };
        self.played.insert(current);
        if self.history.last() != Some(&current) {
            if self.history.len() == Self::HISTORY_CAP {
                self.history.remove(0);
            }
            self.history.push(current);
        }
    }

    /// Advance to the next track and return it. `None` when no entry can
    /// be played. In order of priority: the "play next" queue, the shuffle
    /// pass, the list order. Past the last one it starts over; ask
    /// [`Playlist::at_end`] first to stop there instead.
    pub fn next_entry(&mut self) -> Option<&PlaylistEntry> {
        let step = self.next_step()?;
        self.leave_current();
        let next = match step {
            Step::Queued { position, index } => {
                self.queue.drain(..=position);
                index
            }
            Step::Go(i) | Step::StartOver(i) => i,
            Step::NewPass { seed, first } => {
                self.start_pass(seed);
                first
            }
        };
        self.played.remove(&next);
        self.current_index = Some(next);
        self.entries.get(next)
    }

    /// What [`Playlist::next_entry`] would do. The one place that decides
    /// what comes next: gapless playback prepares the track ahead of time,
    /// so the answer must not change when the time comes.
    fn next_step(&self) -> Option<Step> {
        let playable = |&i: &usize| self.playable(i);
        if let Some(position) = self.queue.iter().position(playable) {
            let index = self.queue[position];
            return Some(Step::Queued { position, index });
        }
        let len = self.entries.len();
        if !self.shuffle_enabled {
            let from = self.current_index.map_or(self.resume_at, |c| c + 1);
            return (from..len)
                .find(playable)
                .map(Step::Go)
                .or_else(|| (0..from).find(playable).map(Step::StartOver));
        }
        if let Some(i) = self.unplayed_in_pass() {
            return Some(Step::Go(i));
        }
        // A new pass must not open with the track that closes this one,
        // unless it is the only one.
        let seed = next_seed(self.shuffle_seed);
        let first = shuffled(len, seed)
            .into_iter()
            .filter(|i| Some(*i) != self.current_index)
            .chain(self.current_index)
            .find(playable)?;
        Some(Step::NewPass { seed, first })
    }

    /// Whether the entry at `index` can be played, as far as is known.
    fn playable(&self, index: usize) -> bool {
        self.entries.get(index).is_some_and(|e| e.problem.is_none())
    }

    /// Next entry of the shuffle pass that hasn't played yet: onwards from
    /// the current one, then what was jumped over.
    fn unplayed_in_pass(&self) -> Option<usize> {
        let order = &self.shuffle_order;
        let start = self
            .current_index
            .and_then(|c| order.iter().position(|&i| i == c))
            .map_or(0, |p| p + 1);
        order[start..]
            .iter()
            .chain(&order[..start])
            .copied()
            .find(|&i| {
                Some(i) != self.current_index && !self.played.contains(&i) && self.playable(i)
            })
    }

    /// True when [`Playlist::next_entry`] would start over instead of
    /// moving on: nothing queued, and the current track is the last of the
    /// list or of the shuffle pass (or nothing can be played at all). With
    /// Repeat off this is where playback stops.
    pub fn at_end(&self) -> bool {
        matches!(
            self.next_step(),
            None | Some(Step::StartOver(_) | Step::NewPass { .. })
        )
    }

    /// Index [`Playlist::next_entry`] would advance to.
    pub fn peek_next_index(&self) -> Option<usize> {
        self.next_step().map(|step| match step {
            Step::Queued { index: i, .. }
            | Step::Go(i)
            | Step::StartOver(i)
            | Step::NewPass { first: i, .. } => i,
        })
    }

    /// How the entry at `index` is being listened to, for ReplayGain
    /// [`crate::ReplayGainMode::Auto`]: [`ListeningContext::Album`] when
    /// it sits next to another track of the same album (same album tag,
    /// and same folder or same artist) and plays in order, so album gain
    /// keeps the album's own dynamics; [`ListeningContext::Mixed`] under
    /// shuffle or among unrelated tracks.
    pub fn listening_context(&self, index: usize) -> crate::ListeningContext {
        use crate::ListeningContext::{Album, Mixed};
        let Some(entry) = self.entries.get(index) else {
            return Mixed;
        };
        if self.shuffle_enabled {
            return Mixed;
        }
        let neighbours = [index.checked_sub(1), index.checked_add(1)];
        let together = neighbours
            .into_iter()
            .flatten()
            .filter_map(|i| self.entries.get(i))
            .any(|other| same_album(entry, other));
        if together { Album } else { Mixed }
    }

    /// Go back to the previous track. In shuffle that is the one heard
    /// before, as in Winamp, and [`Playlist::next_entry`] then returns to
    /// the track this one leaves. In list order it is the one above, the
    /// last one when at the top.
    pub fn previous_entry(&mut self) -> Option<&PlaylistEntry> {
        let current = self.current_index;
        let len = self.entries.len();
        // Upwards from `at`, then from the bottom.
        let up = |at: usize| (0..at).rev().chain((at..len).rev());
        let prev = if self.shuffle_enabled {
            std::iter::from_fn(|| self.history.pop())
                .find(|&i| Some(i) != current && self.entries[i].problem.is_none())
                .or_else(|| {
                    let order = &self.shuffle_order;
                    let at = current.and_then(|c| order.iter().position(|&i| i == c));
                    up(at.unwrap_or(0))
                        .map(|p| order[p])
                        .find(|&i| self.playable(i))
                })?
        } else {
            let prev = up(current.unwrap_or(self.resume_at)).find(|&i| self.playable(i))?;
            self.leave_current();
            prev
        };
        self.played.remove(&prev);
        self.current_index = Some(prev);
        self.entries.get(prev)
    }

    // ---- Play queue ("play next") ------------------------------------
    //
    // The queue is an explicit, ordered list of entries the user wants
    // played next, independent of sequential/shuffle order. `next_entry`
    // drains the FRONT of the queue.

    /// Append the entry at `index` to the play queue. Out-of-bounds indices
    /// are ignored; an already-queued entry is left untouched (no dups).
    pub fn queue_track(&mut self, index: usize) {
        if index >= self.entries.len() || self.queue.contains(&index) {
            return;
        }
        self.queue.push(index);
    }

    /// Remove the entry at `index` from the queue if present.
    pub fn unqueue_track(&mut self, index: usize) {
        self.queue.retain(|&i| i != index);
    }

    /// Queue `index` if it isn't queued, otherwise un-queue it.
    pub fn toggle_queued(&mut self, index: usize) {
        if self.is_queued(index) {
            self.unqueue_track(index);
        } else {
            self.queue_track(index);
        }
    }

    /// Empty the play queue.
    pub fn clear_queue(&mut self) {
        self.queue.clear();
    }

    /// Whether the entry at `index` is currently in the queue.
    pub fn is_queued(&self, index: usize) -> bool {
        self.queue.contains(&index)
    }

    /// 1-based position of `index` within the queue (for UI badges), or
    /// `None` if it isn't queued.
    pub fn queued_position(&self, index: usize) -> Option<usize> {
        self.queue.iter().position(|&i| i == index).map(|p| p + 1)
    }

    /// Queued entry indices, next-to-play first.
    pub fn queue(&self) -> &[usize] {
        &self.queue
    }

    /// Number of entries currently queued.
    pub fn queue_len(&self) -> usize {
        self.queue.len()
    }

    /// Replace the selection with this single index — what a plain click
    /// does. Out-of-range indices clear the selection.
    pub fn set_selected(&mut self, index: usize) {
        self.selected.clear();
        if index < self.entries.len() {
            self.selected.insert(index);
            self.last_clicked = Some(index);
        } else {
            self.last_clicked = None;
        }
    }

    /// Ctrl+click semantics: flip whether `index` is selected. Updates the
    /// shift-anchor so future shift-click ranges originate here.
    pub fn toggle_selected(&mut self, index: usize) {
        if index >= self.entries.len() {
            return;
        }
        if !self.selected.insert(index) {
            self.selected.remove(&index);
        }
        self.last_clicked = Some(index);
    }

    /// Shift+click semantics: extend the selection from `last_clicked`
    /// (or 0 if none) to `index` inclusive. Doesn't clear existing
    /// selection — matches Winamp.
    pub fn extend_selected_to(&mut self, index: usize) {
        if index >= self.entries.len() {
            return;
        }
        let anchor = self.last_clicked.unwrap_or(0).min(self.entries.len() - 1);
        let (lo, hi) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        for i in lo..=hi {
            self.selected.insert(i);
        }
    }

    /// SEL → ALL.
    pub fn select_all(&mut self) {
        self.selected.clear();
        self.selected.extend(0..self.entries.len());
    }

    /// SEL → NONE.
    pub fn clear_selection(&mut self) {
        self.selected.clear();
    }

    /// SEL → INV.
    pub fn invert_selection(&mut self) {
        let total = self.entries.len();
        let mut next = BTreeSet::new();
        for i in 0..total {
            if !self.selected.contains(&i) {
                next.insert(i);
            }
        }
        self.selected = next;
    }

    pub fn is_selected(&self, index: usize) -> bool {
        self.selected.contains(&index)
    }

    pub fn selected_indices(&self) -> &BTreeSet<usize> {
        &self.selected
    }

    /// "Primary" selected index for legacy single-select callers — returns
    /// the most recently clicked entry, falling back to the first in the
    /// set. None when the selection is empty.
    pub fn selected_index(&self) -> Option<usize> {
        self.last_clicked
            .filter(|i| self.selected.contains(i))
            .or_else(|| self.selected.iter().next().copied())
    }

    /// Set the currently playing track by index. Out-of-range indices are
    /// silently ignored.
    pub fn set_current(&mut self, index: usize) {
        if index >= self.entries.len() || self.current_index == Some(index) {
            return;
        }
        self.leave_current();
        self.played.remove(&index);
        self.current_index = Some(index);
    }

    /// The entry Play starts: the current one, else what comes next (the
    /// current one was removed, or nothing was ever played). It becomes
    /// current.
    pub fn start_entry(&mut self) -> Option<&PlaylistEntry> {
        if self.current_index.is_none() {
            return self.next_entry();
        }
        self.current_entry()
    }

    /// Add an entry to the playlist
    pub fn add_entry(&mut self, entry: PlaylistEntry) {
        self.entries.push(entry);
        if self.shuffle_enabled {
            self.regenerate_shuffle();
        }
    }

    /// Add multiple entries
    pub fn add_entries(&mut self, entries: Vec<PlaylistEntry>) {
        self.entries.extend(entries);
        if self.shuffle_enabled {
            self.regenerate_shuffle();
        }
    }

    /// Clear all entries
    pub fn clear(&mut self) {
        self.entries.clear();
        self.current_index = None;
        self.resume_at = 0;
        self.shuffle_order.clear();
        self.played.clear();
        self.queue.clear();
        self.history.clear();
        self.selected.clear();
        self.last_clicked = None;
    }

    /// Get entry at index
    pub fn get_entry(&self, index: usize) -> Option<&PlaylistEntry> {
        self.entries.get(index)
    }

    /// Get all entries
    pub fn entries(&self) -> &[PlaylistEntry] {
        &self.entries
    }

    /// Mutable access to the entry slice. Used by ICY metadata
    /// handling so the live-radio "now playing" title overwrites the
    /// playlist row's cached title without rebuilding the playlist
    /// (and losing selection / current-index state).
    pub fn entries_mut(&mut self) -> &mut [PlaylistEntry] {
        &mut self.entries
    }

    /// Get number of entries
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Check if playlist is empty
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Get current index
    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    /// Get current entry
    pub fn current_entry(&self) -> Option<&PlaylistEntry> {
        self.current_index.and_then(|idx| self.entries.get(idx))
    }

    /// Enable or disable shuffle. Turning it on starts a new pass, in an
    /// order of its own, from the current track.
    pub fn set_shuffle(&mut self, enabled: bool) {
        if enabled == self.shuffle_enabled {
            return;
        }
        self.shuffle_enabled = enabled;
        self.start_pass(next_seed(self.shuffle_seed));
    }

    /// Check if shuffle is enabled
    pub fn is_shuffle_enabled(&self) -> bool {
        self.shuffle_enabled
    }

    /// Start a shuffle pass in the order `seed` gives, for a reproducible
    /// one. Every playlist otherwise begins with a random seed.
    pub fn set_shuffle_seed(&mut self, seed: u64) {
        self.start_pass(seed);
    }

    fn start_pass(&mut self, seed: u64) {
        self.shuffle_seed = seed;
        self.played.clear();
        self.regenerate_shuffle();
    }

    /// Deal the order again, for a list that has just grown. What was
    /// already played in this pass stays played.
    fn regenerate_shuffle(&mut self) {
        self.shuffle_order = if self.shuffle_enabled {
            shuffled(self.entries.len(), self.shuffle_seed)
        } else {
            Vec::new()
        };
    }

    /// Sort the entries. The current track, the queue, the history and the
    /// selection stay on the same tracks.
    pub fn sort_by(&mut self, order: SortOrder) {
        let lower = |s: &Option<String>| s.as_deref().unwrap_or_default().to_lowercase();
        let e = &self.entries;
        let path = |i: usize| e[i].path.clone();
        // New position → old index.
        let mut from: Vec<usize> = (0..e.len()).collect();
        match order {
            SortOrder::Title => {
                from.sort_by_cached_key(|&i| (e[i].display_name().to_lowercase(), path(i)));
            }
            SortOrder::Artist => from.sort_by_cached_key(|&i| (lower(&e[i].artist), path(i))),
            SortOrder::Album => from.sort_by_cached_key(|&i| (lower(&e[i].album), path(i))),
            SortOrder::Path => from.sort_by(|&a, &b| e[a].path.cmp(&e[b].path)),
            SortOrder::Duration => from.sort_by(|&a, &b| {
                let secs = |i: usize| e[i].duration.unwrap_or(0.0);
                secs(a)
                    .total_cmp(&secs(b))
                    .then_with(|| e[a].path.cmp(&e[b].path))
            }),
        }
        // Old index → new position.
        let mut to = vec![0; from.len()];
        for (new, &old) in from.iter().enumerate() {
            to[old] = new;
        }
        let mut sorted: Vec<(usize, PlaylistEntry)> =
            to.iter().copied().zip(self.entries.drain(..)).collect();
        sorted.sort_by_key(|&(new, _)| new);
        self.entries = sorted.into_iter().map(|(_, entry)| entry).collect();
        self.remap(|i| Some(to[i]));
    }

    /// Search entries by query (searches title, artist, album)
    pub fn search(&self, query: &str) -> Vec<usize> {
        let query_lower = query.to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.display_name().to_lowercase().contains(&query_lower)
                    || entry
                        .artist
                        .as_ref()
                        .map(|a| a.to_lowercase().contains(&query_lower))
                        .unwrap_or(false)
                    || entry
                        .album
                        .as_ref()
                        .map(|a| a.to_lowercase().contains(&query_lower))
                        .unwrap_or(false)
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Save playlist to .m3u file with absolute track paths.
    pub fn save_m3u<P: AsRef<Path>>(&self, path: P) -> Result<()> {
        self.write_m3u(path.as_ref(), false)
    }

    /// The one M3U writer. `relative` writes track paths relative to the
    /// playlist's directory where possible. Each track gets an
    /// `#EXTINF:<secs>,<label>` line — `-1` secs when the duration is
    /// unknown (the M3U convention), label `Artist - Title` when both are
    /// known, else the entry's display name. Written atomically.
    fn write_m3u(&self, path: &Path, relative: bool) -> Result<()> {
        use std::fmt::Write as _;
        let base_dir = if relative { path.parent() } else { None };
        let mut out = String::from("#EXTM3U\n");
        for entry in &self.entries {
            let secs = entry.duration.map_or(-1, |d| d.round() as i64);
            let label = match (&entry.artist, &entry.title) {
                (Some(artist), Some(title)) if !artist.is_empty() => {
                    format!("{artist} - {title}")
                }
                _ => entry.display_name(),
            };
            let track = if relative {
                relativize_path(&entry.path, base_dir)
            } else {
                entry.path.clone()
            };
            let _ = writeln!(out, "#EXTINF:{secs},{label}\n{}", track.display());
        }
        crate::write_atomic(path, out.as_bytes()).context("Failed to write .m3u file")
    }

    /// Load playlist from .m3u file.
    ///
    /// Relative track paths are resolved against the playlist file's parent
    /// directory, so M3U files exported by Winamp (or any tool that writes
    /// paths relative to the playlist location) load correctly. Absolute
    /// paths are kept verbatim. `#EXTM3U` / `#EXTINF` metadata is honoured.
    pub fn load_m3u<P: AsRef<Path>>(path: P) -> Result<Self> {
        let file = File::open(path.as_ref()).context("Failed to open .m3u file")?;
        let reader = BufReader::new(file);

        let base_dir = path.as_ref().parent().map(Path::to_path_buf);
        let name = path
            .as_ref()
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Playlist")
            .to_string();

        let mut playlist = Playlist::new(name);
        let mut current_duration: Option<f32> = None;
        let mut current_title: Option<String> = None;

        for line in reader.lines() {
            let line = line?;
            let line = line.trim();

            if line.is_empty() || line.starts_with("#EXTM3U") {
                continue;
            }

            if let Some(extinf) = line.strip_prefix("#EXTINF:") {
                // Parse EXTINF line: #EXTINF:duration,artist - title
                let parts: Vec<&str> = extinf.splitn(2, ',').collect();
                if parts.len() == 2 {
                    // `-1` is the M3U spelling of "unknown duration".
                    if let Ok(dur) = parts[0].trim().parse::<f32>()
                        && dur >= 0.0
                    {
                        current_duration = Some(dur);
                    }
                    current_title = Some(parts[1].trim().to_string());
                }
            } else if !line.starts_with('#') {
                // This is a file path — resolve relative paths against the
                // playlist file's directory so portable M3Us load right.
                let track_path = resolve_track_path(line, base_dir.as_deref());
                let entry = PlaylistEntry::with_metadata(
                    track_path,
                    current_title.take(),
                    None,
                    None,
                    current_duration.take(),
                );
                playlist.add_entry(entry);
            }
        }

        Ok(playlist)
    }

    /// Save playlist to a .m3u file, writing each track path *relative* to
    /// the playlist file's directory when possible. This produces portable
    /// M3Us (the Winamp "relative paths" save option) that survive being
    /// moved alongside their audio files. Tracks that can't be expressed
    /// relative to `path` (e.g. on a different drive/root) fall back to
    /// their absolute path. Mirror of [`save_m3u`] otherwise.
    pub fn save_m3u_relative<P: AsRef<Path>>(&self, path: P) -> Result<()> {
        self.write_m3u(path.as_ref(), true)
    }

    /// Save playlist to .pls file. Written atomically, like M3U.
    pub fn save_pls<P: AsRef<Path>>(&self, path: P) -> Result<()> {
        use std::fmt::Write as _;
        let mut out = format!("[playlist]\nNumberOfEntries={}\n", self.entries.len());
        for (i, entry) in self.entries.iter().enumerate() {
            let num = i + 1;
            let _ = writeln!(out, "File{}={}", num, entry.path.display());
            if let Some(ref title) = entry.title {
                let _ = writeln!(out, "Title{}={}", num, title);
            }
            if let Some(duration) = entry.duration {
                let _ = writeln!(out, "Length{}={}", num, duration.round() as i32);
            }
        }
        out.push_str("Version=2\n");
        crate::write_atomic(path.as_ref(), out.as_bytes()).context("Failed to write .pls file")
    }

    /// Load playlist from .pls file
    pub fn load_pls<P: AsRef<Path>>(path: P) -> Result<Self> {
        let file = File::open(path.as_ref()).context("Failed to open .pls file")?;
        let reader = BufReader::new(file);

        let name = path
            .as_ref()
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Playlist")
            .to_string();

        let mut playlist = Playlist::new(name);
        let mut entries_map: std::collections::HashMap<usize, PlaylistEntry> =
            std::collections::HashMap::new();

        for line in reader.lines() {
            let line = line?;
            let line = line.trim();

            if line.is_empty() || line.starts_with('[') {
                continue;
            }

            if let Some(eq_pos) = line.find('=') {
                let key = &line[..eq_pos];
                let value = &line[eq_pos + 1..];

                if let Some(num_str) = key.strip_prefix("File") {
                    if let Ok(num) = num_str.parse::<usize>() {
                        let entry = entries_map
                            .entry(num)
                            .or_insert_with(|| PlaylistEntry::new(PathBuf::from(value)));
                        entry.path = PathBuf::from(value);
                    }
                } else if let Some(num_str) = key.strip_prefix("Title") {
                    if let Ok(num) = num_str.parse::<usize>() {
                        let entry = entries_map
                            .entry(num)
                            .or_insert_with(|| PlaylistEntry::new(PathBuf::new()));
                        entry.title = Some(value.to_string());
                    }
                } else if let Some(num_str) = key.strip_prefix("Length")
                    && let Ok(num) = num_str.parse::<usize>()
                    && let Ok(dur) = value.parse::<f32>()
                {
                    let entry = entries_map
                        .entry(num)
                        .or_insert_with(|| PlaylistEntry::new(PathBuf::new()));
                    entry.duration = Some(dur);
                }
            }
        }

        // Sort by index and add to playlist
        let mut indices: Vec<usize> = entries_map.keys().copied().collect();
        indices.sort();

        for idx in indices {
            if let Some(entry) = entries_map.remove(&idx) {
                playlist.add_entry(entry);
            }
        }

        Ok(playlist)
    }
}

/// What advancing to the next track does.
enum Step {
    /// Take the "play next" queue up to `position`, the first entry of it
    /// that can be played.
    Queued {
        position: usize,
        index: usize,
    },
    Go(usize),
    /// Past the end of the list, back to its beginning.
    StartOver(usize),
    /// The shuffle pass is over: deal a new one and start with `first`.
    NewPass {
        seed: u64,
        first: usize,
    },
}

/// Every index below `len` once, in the order `seed` gives (Fisher-Yates
/// with the SplitMix64 generator).
fn shuffled(len: usize, mut seed: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    for i in (1..len).rev() {
        seed = next_seed(seed);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        order.swap(i, (z % (i as u64 + 1)) as usize);
    }
    order
}

/// SplitMix64's step from one state to the next.
fn next_seed(seed: u64) -> u64 {
    seed.wrapping_add(0x9E37_79B9_7F4A_7C15)
}

/// A seed no other run has: std's hasher keys come from the system.
fn random_seed() -> u64 {
    use std::hash::BuildHasher;
    std::hash::RandomState::new().hash_one(())
}

/// Two entries of one album: same album tag (trimmed, case-insensitive)
/// and either the same folder or the same artist.
fn same_album(a: &PlaylistEntry, b: &PlaylistEntry) -> bool {
    let norm = |s: &Option<String>| {
        s.as_deref()
            .map(|v| v.trim().to_lowercase())
            .filter(|v| !v.is_empty())
    };
    let (Some(x), Some(y)) = (norm(&a.album), norm(&b.album)) else {
        return false;
    };
    x == y
        && (a.path.parent() == b.path.parent()
            || norm(&a.artist).is_some_and(|ar| norm(&b.artist) == Some(ar)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listening_context_follows_album_neighbours_and_shuffle() {
        use crate::ListeningContext::{Album, Mixed};
        let e = |path: &str, artist: &str, album: Option<&str>| {
            PlaylistEntry::with_metadata(
                PathBuf::from(path),
                None,
                Some(artist.to_string()),
                album.map(str::to_string),
                None,
            )
        };
        let mut pl = Playlist::new("t".into());
        pl.entries = vec![
            e("/m/a/1.flac", "A", Some("Live")),
            e("/m/a/2.flac", "A", Some(" live ")),
            e("/m/b/1.flac", "B", Some("Live")),
            e("/m/c/1.flac", "C", None),
        ];
        assert_eq!(pl.listening_context(0), Album);
        assert_eq!(pl.listening_context(1), Album);
        // Same album title, other folder and artist: unrelated record.
        assert_eq!(pl.listening_context(2), Mixed);
        assert_eq!(pl.listening_context(3), Mixed);
        assert_eq!(pl.listening_context(9), Mixed);
        pl.set_shuffle(true);
        assert_eq!(pl.listening_context(0), Mixed);
    }

    /// Build a playlist entry inline so test cases can read like fixture
    /// definitions instead of stacking constructor boilerplate.
    fn entry(path: &str, title: Option<&str>, artist: Option<&str>) -> PlaylistEntry {
        PlaylistEntry {
            path: PathBuf::from(path),
            title: title.map(String::from),
            artist: artist.map(String::from),
            album: None,
            duration: None,
            tracknumber: None,
            year: None,
            genre: None,
            problem: None,
        }
    }

    #[test]
    fn format_display_substitutes_tokens() {
        let e = entry("/m/x.mp3", Some("Song"), Some("Band"));
        assert_eq!(e.format_display("{artist} - {title}"), "Band - Song");
    }

    #[test]
    fn format_display_collapses_missing_artist() {
        let e = entry("/m/x.mp3", Some("Song"), None);
        // No artist → leading " - " must not survive.
        assert_eq!(e.format_display("{artist} - {title}"), "Song");
    }

    #[test]
    fn format_display_collapses_missing_title() {
        let e = entry("/m/x.mp3", None, Some("Band"));
        // No title → trailing " - " must not survive.
        assert_eq!(e.format_display("{artist} - {title}"), "Band");
    }

    #[test]
    fn format_display_falls_back_to_filename_when_everything_missing() {
        let e = entry("/m/secret-track.mp3", None, None);
        assert_eq!(e.format_display("{artist} - {title}"), "secret-track");
    }

    #[test]
    fn format_display_handles_tracknumber_padding_and_duration() {
        let mut e = entry("/m/x.mp3", Some("Song"), Some("Band"));
        e.tracknumber = Some(3);
        e.duration = Some(247.5);
        assert_eq!(
            e.format_display("{tracknumber}. {artist} - {title} [{duration}]"),
            "03. Band - Song [4:07]"
        );
    }

    #[test]
    fn format_display_echoes_unknown_token() {
        let e = entry("/m/x.mp3", Some("Song"), None);
        // Typos surface as visible `{titl}` rather than disappearing —
        // saves a round trip to figure out why the template is broken.
        assert_eq!(e.format_display("{titl}"), "{titl}");
    }

    #[test]
    fn test_playlist_creation() {
        let playlist = Playlist::new("Test Playlist".to_string());
        assert_eq!(playlist.name, "Test Playlist");
        assert_eq!(playlist.len(), 0);
        assert!(playlist.is_empty());
    }

    #[test]
    fn test_add_entries() {
        let mut playlist = Playlist::new("Test".to_string());

        let entry1 = PlaylistEntry::new(PathBuf::from("/path/to/song1.mp3"));
        let entry2 = PlaylistEntry::new(PathBuf::from("/path/to/song2.mp3"));

        playlist.add_entry(entry1);
        playlist.add_entry(entry2);

        assert_eq!(playlist.len(), 2);
        assert!(!playlist.is_empty());
    }

    #[test]
    fn test_shuffle_mode() {
        let mut playlist = Playlist::new("Test".to_string());

        for i in 0..10 {
            playlist.add_entry(PlaylistEntry::new(PathBuf::from(format!("song{}.mp3", i))));
        }

        playlist.set_shuffle(true);
        assert!(playlist.is_shuffle_enabled());

        // With same seed, shuffle order should be reproducible
        playlist.set_shuffle_seed(12345);
        let order1 = playlist.shuffle_order.clone();

        playlist.set_shuffle_seed(12345);
        let order2 = playlist.shuffle_order.clone();

        assert_eq!(order1, order2);
    }

    #[test]
    fn next_and_previous_follow_the_list_and_wrap() {
        let mut p = playlist_of(3);
        let mut go = |forward: bool| {
            let e = if forward {
                p.next_entry()
            } else {
                p.previous_entry()
            };
            e.unwrap().path.clone().into_os_string()
        };
        // Nothing played yet: the list starts at its first entry.
        for want in ["0.mp3", "1.mp3", "2.mp3", "0.mp3"] {
            assert_eq!(go(true), want);
        }
        for want in ["2.mp3", "1.mp3", "0.mp3"] {
            assert_eq!(go(false), want);
        }
    }

    #[test]
    fn at_end_marks_the_last_track_of_a_pass() {
        let mut playlist = Playlist::new("Test".to_string());
        assert!(playlist.at_end(), "nothing follows in an empty list");
        for i in 0..3 {
            playlist.add_entry(PlaylistEntry::new(PathBuf::from(format!("song{}.mp3", i))));
        }
        playlist.set_current(1);
        assert!(!playlist.at_end());
        playlist.set_current(2);
        assert!(playlist.at_end());
        // A queued track still has to play.
        playlist.queue_track(0);
        assert!(!playlist.at_end());
        playlist.next_entry();
        assert_eq!(playlist.current_index, Some(0));

        // Shuffle: the end is the third distinct track, wherever it sits.
        let mut playlist = Playlist::new("Test".to_string());
        for i in 0..3 {
            playlist.add_entry(PlaylistEntry::new(PathBuf::from(format!("song{}.mp3", i))));
        }
        playlist.set_shuffle(true);
        playlist.set_current(0);
        let mut played = vec![0];
        while !playlist.at_end() {
            playlist.next_entry();
            played.push(playlist.current_index.unwrap());
            assert!(played.len() <= 3, "shuffle pass never ended: {played:?}");
        }
        played.sort_unstable();
        assert_eq!(played, vec![0, 1, 2]);
    }

    #[test]
    fn peek_next_index_matches_next_entry_sequential() {
        let mut playlist = Playlist::new("Test".to_string());
        for i in 0..5 {
            playlist.add_entry(PlaylistEntry::new(PathBuf::from(format!("song{}.mp3", i))));
        }
        playlist.set_current(1);

        let peeked = playlist.peek_next_index();
        playlist.next_entry();
        let advanced = playlist.current_index;
        assert_eq!(peeked, advanced);
        assert_eq!(peeked, Some(2));
    }

    #[test]
    fn peek_next_index_honors_play_next_queue() {
        let mut playlist = Playlist::new("Test".to_string());
        for i in 0..5 {
            playlist.add_entry(PlaylistEntry::new(PathBuf::from(format!("song{}.mp3", i))));
        }
        playlist.set_current(0);
        // Queue index 4 to play next — sequential order would say 1.
        playlist.queue_track(4);

        let peeked = playlist.peek_next_index();
        assert_eq!(peeked, Some(4));

        playlist.next_entry();
        let advanced = playlist.current_index;
        assert_eq!(peeked, advanced, "gapless preload must match next_entry");
    }

    /// Gapless playback prepares the peeked track, so the peek must hold
    /// through whole passes and across the join between two of them.
    #[test]
    fn shuffle_plays_every_track_once_per_pass_and_the_peek_is_right() {
        for (len, passes) in [(1, 3), (2, 5), (8, 5), (1500, 1)] {
            let mut p = playlist_of(len);
            p.set_shuffle(true);
            p.set_current(0);
            let mut orders = Vec::new();
            for _ in 0..passes {
                let mut pass = vec![p.current_index().unwrap()];
                while !p.at_end() {
                    let peeked = p.peek_next_index();
                    p.next_entry();
                    assert_eq!(p.current_index(), peeked);
                    pass.push(peeked.unwrap());
                    assert!(pass.len() <= len, "the pass of {len} never ends");
                }
                let last = p.current_index();
                let peeked = p.peek_next_index();
                p.next_entry();
                assert_eq!(p.current_index(), peeked);
                assert!(len == 1 || p.current_index() != last, "same track twice");
                orders.push(pass.clone());
                pass.sort_unstable();
                assert!(pass.into_iter().eq(0..len), "every track, once");
            }
            if len == 8 {
                orders.dedup();
                assert_eq!(orders.len(), passes, "each pass has its own order");
            }
        }
    }

    #[test]
    fn shuffle_order_differs_from_one_time_to_the_next() {
        let order = |p: &mut Playlist| {
            p.set_shuffle(false);
            p.set_shuffle(true);
            p.shuffle_order.clone()
        };
        let mut p = playlist_of(20);
        let first = order(&mut p);
        assert_ne!(first, order(&mut p), "turned off and on again");
        assert_ne!(first, order(&mut playlist_of(20)), "another launch");
        assert_ne!(first, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn next_after_previous_returns_to_the_same_track_in_shuffle() {
        let mut p = playlist_of(10);
        p.set_shuffle(true);
        p.set_current(3);
        p.next_entry();
        p.next_entry();
        let (left, upcoming) = (p.current_index(), p.peek_next_index());
        p.previous_entry();
        p.previous_entry();
        assert_eq!(p.current_index(), Some(3));
        p.next_entry();
        p.next_entry();
        assert_eq!((p.current_index(), p.peek_next_index()), (left, upcoming));
        // A track picked by hand is one to go back from too.
        let picked = (left.unwrap() + 1) % 10;
        p.set_current(picked);
        p.previous_entry();
        assert_eq!(p.current_index(), left);
        // So are the ones heard before shuffle was turned on.
        p.set_shuffle(false);
        p.set_current(6);
        p.previous_entry();
        assert_eq!(p.current_index(), Some(5));
        p.set_shuffle(true);
        p.previous_entry();
        assert_eq!(p.current_index(), Some(6));
    }

    #[test]
    fn editing_the_list_does_not_change_what_shuffle_plays_next() {
        let mut p = playlist_of(10);
        p.set_shuffle(true);
        p.set_current(4);
        let upcoming = |p: &Playlist| p.entries[p.peek_next_index().unwrap()].path.clone();
        let next = upcoming(&p);
        p.move_entry(0, 9);
        p.move_entry(7, 2);
        assert_eq!(upcoming(&p), next);
        p.sort_by(SortOrder::Path);
        assert_eq!(upcoming(&p), next);
        let other = (0..10)
            .find(|&i| Some(i) != p.current_index && p.entries[i].path != next)
            .unwrap();
        p.remove_track(other);
        assert_eq!(upcoming(&p), next);
    }

    /// The playing track goes on after its row is removed; what follows is
    /// the track that took its place, not the one after it.
    #[test]
    fn removing_the_current_track_does_not_skip_the_next_one() {
        let mut p = playlist_of(5);
        p.set_current(1);
        p.remove_track(1);
        assert_eq!(p.current_index(), None);
        assert_eq!(
            p.entries[p.peek_next_index().unwrap()].path,
            Path::new("2.mp3")
        );
        p.remove_track(0);
        assert_eq!(p.next_entry().unwrap().path, Path::new("2.mp3"));

        // The last one: the list ends there.
        p.set_current(2);
        p.remove_track(2);
        assert!(p.at_end());
        assert_eq!(p.start_entry().unwrap().path, Path::new("2.mp3"));
        assert_eq!(p.start_entry().unwrap().path, Path::new("2.mp3"));
    }

    #[test]
    fn test_search() {
        let mut playlist = Playlist::new("Test".to_string());

        playlist.add_entry(PlaylistEntry::with_metadata(
            PathBuf::from("song1.mp3"),
            Some("Hello World".to_string()),
            Some("Artist A".to_string()),
            None,
            None,
        ));

        playlist.add_entry(PlaylistEntry::with_metadata(
            PathBuf::from("song2.mp3"),
            Some("Goodbye Moon".to_string()),
            Some("Artist B".to_string()),
            None,
            None,
        ));

        let results = playlist.search("hello");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], 0);

        let results = playlist.search("artist");
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn test_sort() {
        let mut playlist = Playlist::new("Test".to_string());

        playlist.add_entry(PlaylistEntry::with_metadata(
            PathBuf::from("c.mp3"),
            Some("Charlie".to_string()),
            None,
            None,
            None,
        ));

        playlist.add_entry(PlaylistEntry::with_metadata(
            PathBuf::from("a.mp3"),
            Some("Alpha".to_string()),
            None,
            None,
            None,
        ));

        playlist.add_entry(PlaylistEntry::with_metadata(
            PathBuf::from("b.mp3"),
            Some("Bravo".to_string()),
            None,
            None,
            None,
        ));

        playlist.sort_by(SortOrder::Title);

        assert_eq!(playlist.entries[0].title, Some("Alpha".to_string()));
        assert_eq!(playlist.entries[1].title, Some("Bravo".to_string()));
        assert_eq!(playlist.entries[2].title, Some("Charlie".to_string()));
    }

    #[test]
    fn sort_preserves_index_backed_state_by_track_identity() {
        let mut playlist = Playlist::new("Test".to_string());

        playlist.add_entry(PlaylistEntry::with_metadata(
            PathBuf::from("c.mp3"),
            Some("Charlie".to_string()),
            Some("Artist C".to_string()),
            None,
            Some(30.0),
        ));
        playlist.add_entry(PlaylistEntry::with_metadata(
            PathBuf::from("a.mp3"),
            Some("Alpha".to_string()),
            Some("Artist A".to_string()),
            None,
            Some(10.0),
        ));
        playlist.add_entry(PlaylistEntry::with_metadata(
            PathBuf::from("b.mp3"),
            Some("Bravo".to_string()),
            Some("Artist B".to_string()),
            None,
            Some(20.0),
        ));

        playlist.set_current(2);
        playlist.queue_track(0);
        playlist.set_selected(2);

        playlist.sort_by(SortOrder::Title);

        assert_eq!(
            playlist.current_entry().unwrap().path,
            PathBuf::from("b.mp3")
        );
        assert_eq!(playlist.queue, vec![2]);
        assert_eq!(playlist.selected_index(), Some(1));
    }

    /// The history and the shift-click anchor, which the test above
    /// doesn't touch, follow their tracks too.
    #[test]
    fn sort_preserves_history_and_anchor() {
        let mut playlist = Playlist::new("Test".to_string());

        // Pre-sort indices: 0=charlie, 1=alpha, 2=bravo, 3=delta.
        for (path, title) in [
            ("charlie.mp3", "Charlie"),
            ("alpha.mp3", "Alpha"),
            ("bravo.mp3", "Bravo"),
            ("delta.mp3", "Delta"),
        ] {
            playlist.add_entry(PlaylistEntry::with_metadata(
                PathBuf::from(path),
                Some(title.to_string()),
                None,
                None,
                None,
            ));
        }

        playlist.set_current(2); // bravo
        playlist.queue_track(3); // delta
        playlist.history.push(0); // charlie
        playlist.set_selected(1); // alpha
        playlist.toggle_selected(3); // + delta; last_clicked = delta
        assert_eq!(playlist.selected, BTreeSet::from([1, 3]));
        assert_eq!(playlist.last_clicked, Some(3));

        playlist.sort_by(SortOrder::Title);

        // Post-sort order: alpha, bravo, charlie, delta.
        assert_eq!(playlist.entries[0].path, PathBuf::from("alpha.mp3"));
        assert_eq!(playlist.entries[3].path, PathBuf::from("delta.mp3"));

        assert_eq!(playlist.current_index, Some(1), "bravo stays current");
        assert_eq!(playlist.queue, vec![3], "delta stays queued");
        assert_eq!(playlist.history, vec![2], "charlie stays in history");
        assert_eq!(
            playlist.selected,
            BTreeSet::from([0, 3]),
            "selection (alpha, delta) survives — not cleared"
        );
        assert_eq!(
            playlist.last_clicked,
            Some(3),
            "shift-click anchor (delta) survives — not reset"
        );
    }

    /// Build a playlist of N synthetic tracks (`0.mp3`..`{n}.mp3`).
    fn playlist_of(n: usize) -> Playlist {
        let mut p = Playlist::new("Test".to_string());
        for i in 0..n {
            p.add_entry(PlaylistEntry::new(PathBuf::from(format!("{}.mp3", i))));
        }
        p
    }

    #[test]
    fn queue_basic_dedup_and_position() {
        let mut p = playlist_of(5);
        p.queue_track(3);
        p.queue_track(1);
        p.queue_track(3); // duplicate ignored
        p.queue_track(99); // out of bounds ignored

        assert_eq!(p.queue_len(), 2);
        assert!(p.is_queued(3));
        assert!(p.is_queued(1));
        assert_eq!(p.queued_position(3), Some(1));
        assert_eq!(p.queued_position(1), Some(2));
        assert_eq!(p.queued_position(0), None);

        p.toggle_queued(3); // un-queues
        assert!(!p.is_queued(3));
        assert_eq!(p.queued_position(1), Some(1));
        p.toggle_queued(4); // queues
        assert!(p.is_queued(4));

        p.clear_queue();
        assert_eq!(p.queue_len(), 0);
    }

    #[test]
    fn queue_takes_priority_over_sequential() {
        let mut p = playlist_of(5);
        p.set_current(0);
        p.queue_track(4);
        p.queue_track(2);

        // FRONT of the queue plays next, bypassing sequential order.
        assert_eq!(
            p.next_entry().map(|e| e.path.clone()),
            Some(PathBuf::from("4.mp3"))
        );
        assert_eq!(
            p.next_entry().map(|e| e.path.clone()),
            Some(PathBuf::from("2.mp3"))
        );
        assert_eq!(p.queue_len(), 0);
        // Queue drained — resumes sequential from the last-played index (2).
        assert_eq!(
            p.next_entry().map(|e| e.path.clone()),
            Some(PathBuf::from("3.mp3"))
        );
    }

    #[test]
    fn queue_survives_removal_remap() {
        let mut p = playlist_of(5);
        p.queue_track(3); // "3.mp3"
        p.queue_track(4); // "4.mp3"

        // Remove index 1 ("1.mp3"): queued entries above shift down by one
        // but still point at the same files.
        p.remove_track(1);
        assert!(p.is_queued(2)); // was 3 → "3.mp3"
        assert!(p.is_queued(3)); // was 4 → "4.mp3"
        assert_eq!(
            p.get_entry(2).map(|e| e.path.clone()),
            Some(PathBuf::from("3.mp3"))
        );

        // Removing a queued entry drops it from the queue.
        p.remove_track(2); // removes "3.mp3"
        assert_eq!(p.queue_len(), 1);
        assert_eq!(
            p.get_entry(p.queue[0]).map(|e| e.path.clone()),
            Some(PathBuf::from("4.mp3"))
        );
    }

    #[test]
    fn shuffle_previous_walks_back_through_history() {
        let mut p = playlist_of(8);
        p.set_shuffle_seed(42);
        p.set_shuffle(true);
        p.set_current(0);

        // Advance a few times and capture the actual play order.
        let mut played = vec![p.current_index().unwrap()];
        for _ in 0..4 {
            assert!(p.next_entry().is_some());
            played.push(p.current_index().unwrap());
        }

        // Going back must retrace the history in reverse, not jump randomly.
        for expected in played.iter().rev().skip(1) {
            assert!(p.previous_entry().is_some());
            let got = p.current_index().unwrap();
            assert_eq!(got, *expected);
        }
    }

    #[test]
    fn shuffle_next_avoids_recent_repeats() {
        let mut p = playlist_of(6);
        p.set_shuffle_seed(7);
        p.set_shuffle(true);
        p.set_current(0);

        // Walk one full cycle; within a single pass no track should repeat.
        let mut seen = std::collections::HashSet::new();
        seen.insert(p.current_index().unwrap());
        for _ in 0..(p.len() - 1) {
            p.next_entry();
            let idx = p.current_index().unwrap();
            assert!(
                seen.insert(idx),
                "track {} repeated within one shuffle pass",
                idx
            );
        }
    }

    #[test]
    fn load_m3u_resolves_relative_paths() {
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("oneamp_m3u_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m3u = dir.join("list.m3u");
        {
            let mut f = File::create(&m3u).unwrap();
            // Mix of relative and absolute paths.
            writeln!(f, "#EXTM3U").unwrap();
            writeln!(f, "#EXTINF:120,Band - Song").unwrap();
            writeln!(f, "music/track1.mp3").unwrap();
            writeln!(f, "/abs/track2.mp3").unwrap();
            writeln!(f, "http://radio.example/stream").unwrap();
        }

        let pl = Playlist::load_m3u(&m3u).unwrap();
        assert_eq!(pl.len(), 3);
        // A stream URL is kept verbatim, not anchored to the folder.
        assert_eq!(
            pl.get_entry(2).unwrap().path,
            PathBuf::from("http://radio.example/stream")
        );
        // Relative path is anchored to the playlist's directory.
        assert_eq!(pl.get_entry(0).unwrap().path, dir.join("music/track1.mp3"));
        // Absolute path is left verbatim.
        assert_eq!(
            pl.get_entry(1).unwrap().path,
            PathBuf::from("/abs/track2.mp3")
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn save_m3u_relative_strips_base_dir() {
        use std::io::Read as _;
        let dir = std::env::temp_dir().join(format!("oneamp_m3u_save_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m3u = dir.join("list.m3u");

        let mut pl = Playlist::new("Test".to_string());
        pl.add_entry(PlaylistEntry::new(dir.join("a/song.mp3")));
        pl.add_entry(PlaylistEntry::new(PathBuf::from("/elsewhere/other.mp3")));
        pl.save_m3u_relative(&m3u).unwrap();

        let mut content = String::new();
        File::open(&m3u)
            .unwrap()
            .read_to_string(&mut content)
            .unwrap();
        // Under the base dir → relative; outside → absolute fallback.
        assert!(content.contains("a/song.mp3"));
        assert!(content.contains("/elsewhere/other.mp3"));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn save_m3u_extinf_format_and_round_trip() {
        let dir = std::env::temp_dir().join(format!("oneamp_m3u_fmt_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let m3u = dir.join("list.m3u");

        let mut pl = Playlist::new("Test".to_string());
        pl.add_entry(PlaylistEntry::with_metadata(
            PathBuf::from("/m/a.mp3"),
            Some("Title".into()),
            Some("Artist".into()),
            None,
            Some(180.2),
        ));
        pl.add_entry(PlaylistEntry::with_metadata(
            PathBuf::from("/m/b.mp3"),
            Some("Solo".into()),
            None,
            None,
            None,
        ));
        pl.save_m3u(&m3u).unwrap();

        let content = std::fs::read_to_string(&m3u).unwrap();
        assert_eq!(
            content,
            "#EXTM3U\n#EXTINF:180,Artist - Title\n/m/a.mp3\n#EXTINF:-1,Solo\n/m/b.mp3\n"
        );
        let loaded = Playlist::load_m3u(&m3u).unwrap();
        assert_eq!(loaded.entries()[0].duration, Some(180.0));
        assert_eq!(loaded.entries()[1].duration, None);

        std::fs::remove_dir_all(&dir).ok();
    }

    fn numbered(n: usize) -> Playlist {
        let mut pl = Playlist::default();
        pl.add_entries(
            (0..n)
                .map(|i| entry(&format!("/m/{i}.mp3"), None, None))
                .collect(),
        );
        pl
    }

    #[test]
    fn entries_with_a_problem_are_passed_over() {
        let mut pl = numbered(5);
        for i in [1, 3, 4] {
            pl.entries_mut()[i].problem = Some(Problem::Missing);
        }
        pl.set_current(0);
        assert_eq!(pl.peek_next_index(), Some(2));
        pl.next_entry();
        assert_eq!(pl.current_index(), Some(2));
        assert!(pl.at_end(), "nothing below can be played");
        pl.previous_entry();
        assert_eq!(pl.current_index(), Some(0));
        pl.previous_entry();
        assert_eq!(pl.current_index(), Some(2), "from the bottom");

        // A queued one is dropped for the next that works.
        pl.queue_track(1);
        pl.queue_track(0);
        assert_eq!(pl.peek_next_index(), Some(0));
        pl.next_entry();
        assert_eq!((pl.current_index(), pl.queue_len()), (Some(0), 0));
    }

    #[test]
    fn shuffle_passes_over_entries_with_a_problem() {
        let mut pl = numbered(6);
        pl.entries_mut()[2].problem = Some(Problem::Unplayable("no".into()));
        pl.set_shuffle(true);
        let mut heard = Vec::new();
        loop {
            heard.push(pl.next_entry().unwrap().path.clone());
            if pl.at_end() {
                break;
            }
        }
        heard.sort();
        let playable: Vec<PathBuf> = [0, 1, 3, 4, 5].map(|i| format!("/m/{i}.mp3").into()).into();
        assert_eq!(heard, playable);
        for _ in 0..12 {
            assert_ne!(pl.next_entry().unwrap().path, Path::new("/m/2.mp3"));
        }
        for _ in 0..12 {
            assert_ne!(pl.previous_entry().unwrap().path, Path::new("/m/2.mp3"));
        }
    }

    #[test]
    fn nothing_follows_when_no_entry_can_be_played() {
        for shuffle in [false, true] {
            let mut pl = numbered(3);
            pl.set_shuffle(shuffle);
            pl.set_current(1);
            for e in pl.entries_mut() {
                e.problem = Some(Problem::Missing);
            }
            assert!(pl.at_end());
            assert_eq!(pl.peek_next_index(), None);
            assert!(pl.next_entry().is_none() && pl.previous_entry().is_none());
            assert_eq!(pl.current_index(), Some(1));
            // One left: it follows itself.
            pl.entries_mut()[1].problem = None;
            assert_eq!(pl.peek_next_index(), Some(1));
            assert!(pl.at_end());
        }
    }
}
