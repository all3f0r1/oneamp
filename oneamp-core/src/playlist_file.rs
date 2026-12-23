//! Playlist files: M3U, M3U8 and PLS, whatever wrote them.

use crate::text;
use std::collections::BTreeMap;

/// A track as a playlist file lists it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Listed {
    /// A path or URL, in the encoding of the file.
    pub location: Vec<u8>,
    pub title: Option<String>,
    pub secs: Option<f32>,
}

/// What the content of a playlist file lists.
pub(crate) fn parse(content: &[u8]) -> Vec<Listed> {
    let utf16 = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks().0.iter().map(|&b| unit(b)).collect();
        String::from_utf16_lossy(&units).into_bytes()
    };
    let converted;
    let content = match content {
        [0xef, 0xbb, 0xbf, utf8 @ ..] => utf8,
        [0xff, 0xfe, rest @ ..] => {
            converted = utf16(rest, u16::from_le_bytes);
            &converted
        }
        [0xfe, 0xff, rest @ ..] => {
            converted = utf16(rest, u16::from_be_bytes);
            &converted
        }
        _ => content,
    };
    let lines = || {
        let trimmed = content.split(|&b| b == b'\n').map(<[u8]>::trim_ascii);
        trimmed.filter(|line| !line.is_empty())
    };
    match lines().next() {
        Some(first) if first.eq_ignore_ascii_case(b"[playlist]") => pls(lines()),
        _ => m3u(lines()),
    }
}

fn m3u<'a>(lines: impl Iterator<Item = &'a [u8]>) -> Vec<Listed> {
    let mut all = Vec::new();
    let mut next = Listed::default();
    for line in lines {
        if let Some(info) = line.strip_prefix(b"#EXTINF:") {
            // `<seconds>[ attributes],<title>`
            let info = text::decode(info);
            let (head, title) = info.split_once(',').unwrap_or((&info, ""));
            next.secs = seconds(head.split_whitespace().next());
            next.title = some_text(title);
        } else if !line.starts_with(b"#") {
            next.location = line.to_vec();
            all.push(std::mem::take(&mut next));
        }
    }
    all
}

fn pls<'a>(lines: impl Iterator<Item = &'a [u8]>) -> Vec<Listed> {
    // `File3=…`, `Title3=…`, `Length3=…`, in any order.
    let mut all = BTreeMap::<u32, Listed>::new();
    for line in lines {
        let Some(eq) = line.iter().position(|&b| b == b'=') else {
            continue;
        };
        let (key, value) = (text::decode(&line[..eq]), line[eq + 1..].trim_ascii());
        let key = key.trim_end();
        let name = key.trim_end_matches(|c: char| c.is_ascii_digit());
        let Ok(number) = key[name.len()..].parse() else {
            continue;
        };
        let entry = all.entry(number).or_default();
        match name.to_ascii_lowercase().as_str() {
            "file" => entry.location = value.to_vec(),
            "title" => entry.title = some_text(&text::decode(value)),
            "length" => entry.secs = seconds(Some(&text::decode(value))),
            _ => {}
        }
    }
    all.into_values()
        .filter(|entry| !entry.location.is_empty())
        .collect()
}

/// A duration; `-1` stands for an unknown one.
fn seconds(field: Option<&str>) -> Option<f32> {
    let secs: f32 = field?.parse().ok()?;
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

fn some_text(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

#[cfg(feature = "desktop")]
pub use files::{load, save};

#[cfg(feature = "desktop")]
mod files {
    use super::*;
    use crate::PlaylistEntry;
    use crate::serde_path::{path_bytes, path_from_bytes};
    use std::io;
    use std::path::{Path, PathBuf};

    /// Read the entries that the playlist file at `path` lists.
    pub fn load(path: &Path) -> io::Result<Vec<PlaylistEntry>> {
        let dir = path.parent().unwrap_or(Path::new(""));
        let listed = parse(&std::fs::read(path)?).into_iter();
        Ok(listed
            .map(|l| PlaylistEntry {
                title: l.title,
                duration: l.secs,
                ..PlaylistEntry::new(resolve(&l.location, dir))
            })
            .collect())
    }

    /// Write `entries` to `path`, as PLS or M3U after its extension. Tracks
    /// below the playlist's folder are listed relative to it, so that the
    /// folder can be moved.
    pub fn save(path: &Path, entries: &[PlaylistEntry]) -> io::Result<()> {
        let pls = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pls"));
        let mut out = if pls {
            format!("[playlist]\nNumberOfEntries={}\n", entries.len())
        } else {
            "#EXTM3U\n".to_string()
        }
        .into_bytes();
        for (i, entry) in entries.iter().enumerate() {
            let mut track = path_bytes(relative(&entry.path, path.parent()));
            if !pls && track.starts_with(b"#") {
                track.splice(..0, *b"./");
            }
            let secs = entry.duration.map_or(-1, |d| d.round() as i64);
            let label = match (&entry.artist, &entry.title) {
                (Some(artist), Some(title)) if !artist.is_empty() => format!("{artist} - {title}"),
                _ => entry.display_name(),
            };
            let label = label.replace(['\r', '\n'], " ");
            let (before, after) = if pls {
                let n = i + 1;
                (
                    format!("File{n}="),
                    format!("\nTitle{n}={label}\nLength{n}={secs}\n"),
                )
            } else {
                (format!("#EXTINF:{secs},{label}\n"), "\n".to_string())
            };
            out.extend_from_slice(before.as_bytes());
            out.append(&mut track);
            out.extend_from_slice(after.as_bytes());
        }
        if pls {
            out.extend_from_slice(b"Version=2\n");
        }
        crate::write_atomic(path, &out)
    }

    fn relative<'a>(track: &'a Path, dir: Option<&Path>) -> &'a Path {
        let below = dir.filter(|d| !d.as_os_str().is_empty());
        below
            .and_then(|d| track.strip_prefix(d).ok())
            .unwrap_or(track)
    }

    /// The track a playlist in the folder `dir` names.
    fn resolve(location: &[u8], dir: &Path) -> PathBuf {
        let text = text::decode(location);
        let written = PathBuf::from(&*text);
        if crate::is_stream_url(&written) {
            return written;
        }
        if let Some((scheme, rest)) = text.split_once("://")
            && scheme.eq_ignore_ascii_case("file")
        {
            return file_url(rest);
        }
        let slashed = text.replace('\\', "/");
        let drive = matches!(slashed.as_bytes(), [d, b':', ..] if d.is_ascii_alphabetic());
        // Kept as they are: a path from the root, even on Windows, where it
        // lacks a drive, and one on a Windows drive, even elsewhere.
        let exact = if text.starts_with('/') || drive {
            path_from_bytes(location)
        } else {
            dir.join(path_from_bytes(location))
        };
        if cfg!(windows) || exact.exists() {
            return exact;
        }
        // Written on Windows, or with names in an old encoding.
        let converted = if drive {
            written
        } else {
            dir.join(slashed.trim_start_matches('/'))
        };
        let from_root = if drive { &slashed[2..] } else { &slashed };
        let from_root = from_root
            .strip_prefix('/')
            .filter(|_| !text.starts_with('/'));
        // `C:\Music\a.mp3`, `\Music\a.mp3`: what was the drive may be
        // mounted here, the playlist somewhere on it.
        let moved = from_root
            .into_iter()
            .flat_map(|track| dir.ancestors().map(move |d| d.join(track)));
        let mut candidates = std::iter::once(converted.clone())
            .chain(std::iter::once(dir.join(&*text)))
            .chain(moved);
        match candidates.find(|p| p.exists()) {
            Some(found) => found,
            None if text.contains('\\') => converted,
            None => exact,
        }
    }

    /// The path of a `file:` URL, from what follows `file://`.
    fn file_url(rest: &str) -> PathBuf {
        let path = &rest[rest.find('/').unwrap_or(0)..];
        let mut bytes = Vec::with_capacity(path.len());
        let mut left = path.as_bytes();
        while let [first, tail @ ..] = left {
            let code = tail
                .get(..2)
                .filter(|_| *first == b'%')
                .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
            bytes.push(code.unwrap_or(*first));
            left = if code.is_some() { &tail[2..] } else { tail };
        }
        // `/C:/Music`
        if let [b'/', drive, b':', ..] = bytes[..]
            && drive.is_ascii_alphabetic()
        {
            bytes.remove(0);
        }
        path_from_bytes(&bytes)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A folder of its own for one test, gone with it.
        struct Dir(PathBuf);

        impl Dir {
            fn new(name: &str) -> Self {
                let dir = format!("oneamp-playlist-{}-{name}", std::process::id());
                let dir = std::env::temp_dir().join(dir);
                std::fs::create_dir_all(&dir).unwrap();
                Self(dir)
            }

            fn file(&self, path: impl AsRef<Path>, content: &[u8]) -> PathBuf {
                let path = self.0.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, content).unwrap();
                path
            }

            fn paths(&self, list: &[u8]) -> Vec<PathBuf> {
                let list = self.file("lists/a.m3u", list);
                load(&list).unwrap().into_iter().map(|e| e.path).collect()
            }
        }

        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn entry(
            path: &str,
            artist: Option<&str>,
            title: &str,
            secs: Option<f32>,
        ) -> PlaylistEntry {
            PlaylistEntry {
                artist: artist.map(str::to_string),
                title: Some(title.to_string()),
                duration: secs,
                ..PlaylistEntry::new(PathBuf::from(path))
            }
        }

        #[test]
        fn relative_absolute_and_remote_tracks() {
            let dir = Dir::new("kinds");
            let paths = dir.paths(
                b"music/1.mp3\n/abs/2.mp3\nhttp://radio.example/live\nfile:///m/a%20b%c3%a9.mp3\n",
            );
            let expected = [
                dir.0.join("lists/music/1.mp3"),
                "/abs/2.mp3".into(),
                "http://radio.example/live".into(),
                "/m/a bé.mp3".into(),
            ];
            assert_eq!(paths, expected);
        }

        #[test]
        fn save_writes_relative_paths_and_labels() {
            let dir = Dir::new("save");
            let list = dir.0.join("list.m3u");
            let below = dir.0.join("a").join("#1.mp3");
            let entries = [
                entry("/m/a.mp3", Some("Artist"), "Title", Some(180.2)),
                entry("/m/b.mp3", None, "Two\nlines", None),
                entry(below.to_str().unwrap(), None, "Below", None),
                entry(dir.0.join("#2.mp3").to_str().unwrap(), None, "Hash", None),
            ];
            save(&list, &entries).unwrap();
            let content = std::fs::read_to_string(&list).unwrap();
            let sep = std::path::MAIN_SEPARATOR;
            assert_eq!(
                content,
                format!(
                    "#EXTM3U\n#EXTINF:180,Artist - Title\n/m/a.mp3\n\
                     #EXTINF:-1,Two lines\n/m/b.mp3\n\
                     #EXTINF:-1,Below\na{sep}#1.mp3\n\
                     #EXTINF:-1,Hash\n./#2.mp3\n"
                )
            );
            for name in ["list.m3u", "list.PLS"] {
                let list = dir.0.join(name);
                save(&list, &entries).unwrap();
                let back = load(&list).unwrap();
                let paths: Vec<_> = back.iter().map(|e| &e.path).collect();
                let written: Vec<_> = entries.iter().map(|e| &e.path).collect();
                assert_eq!(paths, written, "{name}");
                assert_eq!(back[0].title.as_deref(), Some("Artist - Title"));
                assert_eq!(back[0].duration, Some(180.0));
                assert_eq!(back[1].duration, None);
            }
        }

        #[cfg(unix)]
        #[test]
        fn playlists_from_windows_find_their_tracks() {
            let dir = Dir::new("windows");
            let song = dir.file("Music/Été/1.mp3", b"");
            let beside = dir.file("lists/Été/2.mp3", b"");
            // Windows-1252, backslashes, from the drive's root or not.
            let paths = dir.paths(
                b"\xc9t\xe9\\2.mp3\r\n..\\Music\\\xc9t\xe9\\1.mp3\r\n\
                  \\Music\\\xc9t\xe9\\1.mp3\r\nD:\\Music\\\xc9t\xe9\\1.mp3\r\nD:\\gone.mp3\r\n",
            );
            assert_eq!(paths[0], beside);
            assert_eq!(
                paths[1].canonicalize().unwrap(),
                song.canonicalize().unwrap()
            );
            assert_eq!(paths[2..4], [song.clone(), song]);
            assert_eq!(paths[4], PathBuf::from("D:\\gone.mp3"));
        }

        // The file systems of macOS don't take such names.
        #[cfg(target_os = "linux")]
        #[test]
        fn a_name_that_is_not_unicode_is_kept() {
            let dir = Dir::new("bytes");
            let song = dir.file(path_from_bytes(b"lists/\xe9.mp3"), b"");
            assert_eq!(dir.paths(b"\xe9.mp3\n"), std::slice::from_ref(&song));
            let list = dir.0.join("lists/b.m3u");
            save(&list, &[PlaylistEntry::new(song.clone())]).unwrap();
            assert_eq!(load(&list).unwrap()[0].path, song);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(location: &str, title: Option<&str>, secs: Option<f32>) -> Listed {
        Listed {
            location: location.as_bytes().to_vec(),
            title: title.map(str::to_string),
            secs,
        }
    }

    #[test]
    fn m3u_in_any_encoding() {
        let expected = [
            listed("a.mp3", Some("Été, live"), Some(12.5)),
            listed("b.mp3", None, None),
            listed("c.mp3", Some("Radio"), None),
        ];
        let text = "#EXTM3U\r\n#EXTINF:12.5,Été, live\r\na.mp3\r\n\r\nb.mp3\r\n\
                    # a comment\r\n#EXTINF:-1 tvg-id=\"x\",Radio\r\nc.mp3";
        assert_eq!(parse(text.as_bytes()), expected);
        assert_eq!(parse(format!("\u{feff}{text}").as_bytes()), expected);
        let latin: Vec<u8> = text.chars().map(|c| c as u8).collect();
        assert_eq!(parse(&latin), expected);
        let utf16 = format!("\u{feff}{text}");
        let le: Vec<u8> = utf16.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<u8> = utf16.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(parse(&le), expected);
        assert_eq!(parse(&be), expected);
        assert_eq!(parse(b""), []);
    }

    #[test]
    fn pls_in_any_order_and_case() {
        let pls = b"[Playlist]\nnumberofentries=2\nTitle2=Two\nfile2=http://h/2\nFile1=1.mp3\n\
                    Length1=61\nLength2=-1\nTitle3=no file\nVersion=2\n";
        assert_eq!(
            parse(pls),
            [
                listed("1.mp3", None, Some(61.0)),
                listed("http://h/2", Some("Two"), None),
            ]
        );
    }
}
