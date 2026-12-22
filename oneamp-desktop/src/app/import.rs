//! Adding files, folders, streams and playlist files (M3U, M3U8, PLS)
//! without freezing the player: a worker thread walks folders and reads tags,
//! sending entries back in batches. The toast shows progress; Escape
//! cancels.

use super::playlist_ops::{collect_audio_recursive, is_audio_path};
use super::{OneAmpApp, PlaybackState};
use crossbeam_channel::{Receiver, Sender, TryRecvError, unbounded};
use eframe::egui;
use oneamp_core::PlaylistEntry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Entries sent at a time.
const BATCH: usize = 25;

enum Msg {
    /// Number of tracks there will be, for the progress readout.
    Found(usize),
    Entries(Vec<PlaylistEntry>),
    /// A playlist file that couldn't be read.
    Failed(String),
    /// No more entries.
    Added,
    /// Entries sent before, now with their tags.
    Tags(Vec<PlaylistEntry>),
}

pub(super) struct Import {
    paths: Vec<PathBuf>,
    /// Play the first new entry even if something is already playing.
    force_play: bool,
    /// `None` until its turn comes. Dropped, it stops the worker.
    rx: Option<Receiver<Msg>>,
    found: usize,
    added: usize,
    complete: bool,
    was_playing: bool,
    started_playback: bool,
    known: HashSet<PathBuf>,
    last_toast: Instant,
}

pub(super) fn is_playlist_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_lowercase().as_str(), "m3u" | "m3u8" | "pls"))
}

/// Ends as soon as nobody listens any more.
fn worker(paths: &[PathBuf], tx: &Sender<Msg>) -> Result<(), crossbeam_channel::SendError<Msg>> {
    enum Source {
        Files(Vec<PathBuf>),
        List(Vec<PlaylistEntry>),
    }
    let mut sources = Vec::new();
    for path in paths {
        let mut files = Vec::new();
        if oneamp_core::is_stream_url(path) {
            sources.push(Source::List(vec![PlaylistEntry::new(path.clone())]));
        } else if path.is_dir() {
            collect_audio_recursive(path, &mut files, 0);
        } else if is_playlist_file(path) {
            match oneamp_core::playlist_file::load(path) {
                Ok(entries) => sources.push(Source::List(entries)),
                Err(e) => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    tx.send(Msg::Failed(format!("{name}: {e}")))?;
                }
            }
        } else if is_audio_path(path) {
            files.push(path.clone());
        }
        match sources.last_mut() {
            Some(Source::Files(last)) => last.append(&mut files),
            _ => sources.push(Source::Files(files)),
        }
    }
    let count = |source: &Source| match source {
        Source::Files(files) => files.len(),
        Source::List(entries) => entries.len(),
    };
    tx.send(Msg::Found(sources.iter().map(count).sum()))?;

    // A playlist shows at once, as it names its tracks; the tags follow.
    let mut untagged = Vec::new();
    for source in sources {
        match source {
            Source::Files(files) => {
                for batch in files.chunks(BATCH) {
                    let read = |f: &PathBuf| PlaylistEntry::from_file(f.clone());
                    tx.send(Msg::Entries(batch.iter().map(read).collect()))?;
                }
            }
            Source::List(entries) => {
                untagged.extend_from_slice(&entries);
                tx.send(Msg::Entries(entries))?;
            }
        }
    }
    tx.send(Msg::Added)?;
    for batch in untagged.chunks_mut(BATCH) {
        let read = batch
            .iter_mut()
            .filter_map(|e| e.read_tags().then(|| e.clone()));
        tx.send(Msg::Tags(read.collect()))?;
    }
    Ok(())
}

impl OneAmpApp {
    /// Add files, folders and playlist files in the background. The first
    /// new track starts if nothing was playing, or always with
    /// `force_play` (the user asked to play these, e.g. "Open with").
    pub(super) fn start_import(&mut self, paths: Vec<PathBuf>, force_play: bool) {
        if paths.is_empty() {
            return;
        }
        self.imports.push_back(Import {
            paths,
            force_play,
            rx: None,
            found: 0,
            added: 0,
            complete: false,
            was_playing: false,
            started_playback: false,
            known: HashSet::new(),
            last_toast: Instant::now(),
        });
        // One after the other, for the tracks to be added in the order they
        // were given. What the user wants to hear doesn't wait.
        if force_play || self.imports.len() == 1 {
            self.begin_import(self.imports.len() - 1);
        }
    }

    fn begin_import(&mut self, index: usize) {
        let import = &mut self.imports[index];
        let (tx, rx) = unbounded();
        let paths = std::mem::take(&mut import.paths);
        std::thread::spawn(move || worker(&paths, &tx));
        import.rx = Some(rx);
        import.was_playing = self.state.playback != PlaybackState::Stopped;
        let entries = self.playlist.entries().iter();
        import.known = entries.map(|e| e.path.clone()).collect();
    }

    /// Drain the workers' batches into the playlist. Called every frame.
    pub(super) fn poll_imports(&mut self, ctx: &egui::Context) {
        for mut import in std::mem::take(&mut self.imports) {
            if self.poll_import(&mut import, ctx) {
                self.imports.push_back(import);
            }
        }
        if self.imports.front().is_some_and(|i| i.rx.is_none()) {
            self.begin_import(0);
        }
    }

    /// `false` when it is over.
    fn poll_import(&mut self, imp: &mut Import, ctx: &egui::Context) -> bool {
        let Some(rx) = imp.rx.clone() else {
            return true;
        };
        // First entry to play: a new one, or with `force_play` one already
        // in the list (double-clicking a file that's queued plays it).
        let mut first_hit: Option<usize> = None;
        let running = loop {
            match rx.try_recv() {
                Ok(Msg::Found(n)) => imp.found = n,
                Ok(Msg::Entries(entries)) => {
                    for e in entries {
                        if imp.known.insert(e.path.clone()) {
                            first_hit.get_or_insert(self.playlist.len());
                            self.playlist.add_entry(e);
                            imp.added += 1;
                        } else if imp.force_play && first_hit.is_none() {
                            let entries = self.playlist.entries();
                            first_hit = entries.iter().position(|x| x.path == e.path);
                        }
                    }
                }
                Ok(Msg::Failed(what)) => {
                    self.push_toast(format!("Couldn't read {what}"), Duration::from_secs(4));
                }
                Ok(Msg::Added) => {
                    imp.complete = true;
                    let msg = match (imp.added, imp.found) {
                        (0, 0) => "No audio files found".to_string(),
                        (0, _) if !imp.force_play => "Already in the playlist".to_string(),
                        // The song starting is the feedback.
                        (0 | 1, _) if imp.force_play => String::new(),
                        (1, _) => "1 track added".to_string(),
                        (n, _) => format!("{n} tracks added"),
                    };
                    if !msg.is_empty() {
                        self.push_toast(msg, Duration::from_millis(1800));
                    }
                }
                Ok(Msg::Tags(entries)) => {
                    let mut tagged: HashMap<PathBuf, PlaylistEntry> =
                        entries.into_iter().map(|e| (e.path.clone(), e)).collect();
                    for entry in self.playlist.entries_mut() {
                        if let Some(tagged) = tagged.remove(&entry.path) {
                            let problem = entry.problem.take();
                            *entry = PlaylistEntry { problem, ..tagged };
                        }
                    }
                }
                Err(TryRecvError::Empty) => break true,
                Err(TryRecvError::Disconnected) => break false,
            }
        };
        if let Some(idx) = first_hit
            && !imp.started_playback
        {
            imp.started_playback = true;
            if !imp.was_playing || imp.force_play {
                self.handle_playlist_action(crate::windows::PlaylistAction::PlayTrack(idx));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if running && !imp.complete && imp.found > 50 && imp.last_toast.elapsed().as_millis() > 250
        {
            imp.last_toast = Instant::now();
            self.push_toast(
                format!("Adding {} / {} — Esc to cancel", imp.added, imp.found),
                Duration::from_millis(1000),
            );
        }
        running
    }

    /// Stop adding tracks; what was added so far stays. `false` when none
    /// were being added.
    pub(super) fn cancel_imports(&mut self) -> bool {
        let before = self.imports.len();
        self.imports.retain(|i| i.complete);
        self.imports.len() < before
    }
}
