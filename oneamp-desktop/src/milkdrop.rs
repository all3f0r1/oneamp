//! MilkDrop visualizer: OneDrop in its own process, fed by the player.
//!
//! A separate process keeps its GPU stack (and its crashes) away from
//! playback. `onedrop-gui --audio-stdin` reads frames on standard input: a tag
//! byte, the payload length as `u32` little-endian, the payload. `A` carries
//! interleaved stereo `f32`, `T` a title. Closing the stream makes it quit.

use crossbeam_channel::{Receiver, Sender, select};
use oneamp_core::AudiblePcm;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PROGRAM: &str = "onedrop-gui";
/// Time OneDrop gets to quit by itself once its stream is closed.
const QUIT_GRACE: Duration = Duration::from_secs(2);

/// A running visualizer. Dropping it closes the window.
pub struct Milkdrop {
    child: Option<Child>,
    titles: Sender<String>,
}

impl Milkdrop {
    /// Start OneDrop and feed it `pcm`. `NotFound` means it is not installed.
    pub fn open(pcm: Receiver<AudiblePcm>) -> io::Result<Self> {
        Self::launch(Command::new(program()).arg("--audio-stdin"), pcm)
    }

    fn launch(command: &mut Command, pcm: Receiver<AudiblePcm>) -> io::Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take().expect("piped");
        let (titles, title_rx) = crossbeam_channel::unbounded();
        // Owns the pipe: a visualizer that stops reading blocks this thread
        // only, and the engine drops the blocks it cannot queue.
        let feeder = std::thread::Builder::new()
            .name("oneamp-milkdrop".into())
            .spawn(move || {
                // An error means the window was closed.
                let _ = feed(stdin, &pcm, &title_rx);
            });
        let this = Self {
            child: Some(child),
            titles,
        };
        feeder.map(|_| this)
    }

    /// False once the window was closed.
    pub fn is_open(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    pub fn show_title(&self, title: String) {
        let _ = self.titles.send(title);
    }
}

impl Drop for Milkdrop {
    fn drop(&mut self) {
        // Dropping the last title sender ends the feeder, which closes the
        // pipe. Reap off-thread so the player never waits.
        self.titles = crossbeam_channel::bounded(0).0;
        let Some(mut child) = self.child.take() else {
            return;
        };
        std::thread::spawn(move || {
            let deadline = Instant::now() + QUIT_GRACE;
            while matches!(child.try_wait(), Ok(None)) {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
    }
}

/// Next to OneAmp when packaged together, else from `PATH`.
fn program() -> PathBuf {
    let name = format!("{PROGRAM}{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name(&name))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| name.into())
}

fn feed(
    mut out: impl Write,
    pcm: &Receiver<AudiblePcm>,
    titles: &Receiver<String>,
) -> io::Result<()> {
    loop {
        select! {
            recv(pcm) -> block => {
                let Ok(block) = block else { return Ok(()) };
                let bytes: Vec<u8> = block.samples.iter().flat_map(|s| s.to_le_bytes()).collect();
                write_frame(&mut out, b'A', &bytes)?;
            }
            recv(titles) -> title => {
                let Ok(title) = title else { return Ok(()) };
                write_frame(&mut out, b'T', title.as_bytes())?;
            }
        }
    }
}

fn write_frame(out: &mut impl Write, tag: u8, payload: &[u8]) -> io::Result<()> {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(tag);
    frame.extend((payload.len() as u32).to_le_bytes());
    frame.extend(payload);
    out.write_all(&frame)
}

/// "Artist - Title", or the file name of an untagged track.
pub fn title_of(title: Option<&str>, artist: Option<&str>, path: &Path) -> String {
    let title = match title {
        Some(t) => t.to_string(),
        None => path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    match artist {
        Some(artist) => format!("{artist} - {title}"),
        None => title,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_titles_and_audio() {
        let (pcm_tx, pcm) = crossbeam_channel::unbounded();
        let (title_tx, titles) = crossbeam_channel::unbounded();
        pcm_tx
            .send(AudiblePcm {
                samples: vec![0.5, -0.5],
                rate: 48000,
            })
            .unwrap();
        drop(pcm_tx);
        let mut out = Vec::new();
        feed(&mut out, &pcm, &titles).unwrap();
        let mut expect = vec![b'A', 8, 0, 0, 0];
        expect.extend(0.5f32.to_le_bytes());
        expect.extend((-0.5f32).to_le_bytes());
        assert_eq!(out, expect);

        out.clear();
        write_frame(&mut out, b'T', "é".as_bytes()).unwrap();
        assert_eq!(out, [b'T', 2, 0, 0, 0, 0xc3, 0xa9]);
        drop(title_tx);
    }

    #[cfg(unix)]
    #[test]
    fn closing_ends_the_process_and_releases_the_listener() {
        // `cat` quits when its input closes, like OneDrop.
        let (pcm_tx, pcm) = crossbeam_channel::bounded(1);
        let mut m = Milkdrop::launch(&mut Command::new("cat"), pcm).unwrap();
        assert!(m.is_open());
        m.show_title("x".into());
        drop(m);
        let deadline = Instant::now() + Duration::from_secs(5);
        let block = || AudiblePcm {
            samples: vec![0.0; 2],
            rate: 48000,
        };
        while !matches!(
            pcm_tx.try_send(block()),
            Err(crossbeam_channel::TrySendError::Disconnected(_))
        ) {
            assert!(Instant::now() < deadline, "listener kept alive");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
