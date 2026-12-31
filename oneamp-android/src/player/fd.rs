//! Media from a file descriptor the host owns (Android content URIs:
//! `ContentResolver.openFileDescriptor(uri, "r").detachFd()`).

use oneamp_core::{CancelToken, PlayerError, SourceFactory};

#[derive(Debug)]
pub struct FdFactory {
    #[cfg(unix)]
    fd: std::os::fd::OwnedFd,
}

impl FdFactory {
    /// Take ownership of `fd`; it is closed with the factory.
    #[cfg(unix)]
    pub fn adopt(fd: i32) -> Result<Self, PlayerError> {
        use std::os::fd::{FromRawFd, OwnedFd};
        if fd < 0 {
            return Err(PlayerError::invalid("negative file descriptor"));
        }
        // SAFETY: the host detached this descriptor for us; we are now
        // its only owner.
        Ok(Self {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    #[cfg(not(unix))]
    pub fn adopt(_fd: i32) -> Result<Self, PlayerError> {
        Err(PlayerError::unsupported(
            "file descriptors need a unix host",
        ))
    }
}

impl SourceFactory for FdFactory {
    fn is_local(&self) -> bool {
        true
    }

    #[cfg(unix)]
    fn open(
        &self,
        _cancel: &CancelToken,
    ) -> Result<Box<dyn oneamp_core::symphonia_player::MediaSource>, PlayerError> {
        use std::os::fd::AsRawFd;
        // Each reader (current media, its repeat, a resume) needs its own
        // file offset: reopen the descriptor through /proc (Linux and
        // Android) instead of dup(), whose copies share one offset.
        let path = format!("/proc/self/fd/{}", self.fd.as_raw_fd());
        if let Ok(file) = std::fs::File::open(&path) {
            return Ok(Box::new(file));
        }
        // The system may let us read a file that it does not let us open.
        let dup = self.fd.try_clone().map_err(|e| PlayerError::from_io(&e))?;
        let file = SharedFile::new(dup.into()).map_err(|e| PlayerError::from_io(&e))?;
        Ok(Box::new(file))
    }

    #[cfg(not(unix))]
    fn open(
        &self,
        _cancel: &CancelToken,
    ) -> Result<Box<dyn oneamp_core::symphonia_player::MediaSource>, PlayerError> {
        Err(PlayerError::unsupported(
            "file descriptors need a unix host",
        ))
    }
}

/// A reader with a place of its own in a file that others read too.
#[cfg(unix)]
struct SharedFile {
    file: std::fs::File,
    at: u64,
}

#[cfg(unix)]
impl SharedFile {
    /// Refuses what has no places at all, such as a pipe.
    fn new(mut file: std::fs::File) -> std::io::Result<Self> {
        std::io::Seek::stream_position(&mut file)?;
        Ok(Self { file, at: 0 })
    }
}

#[cfg(unix)]
impl std::io::Read for SharedFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = std::os::unix::fs::FileExt::read_at(&self.file, buf, self.at)?;
        self.at += n as u64;
        Ok(n)
    }
}

#[cfg(unix)]
impl std::io::Seek for SharedFile {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        use std::io::SeekFrom;
        let (from, by) = match to {
            SeekFrom::Start(at) => (at, 0),
            SeekFrom::Current(by) => (self.at, by),
            SeekFrom::End(by) => (self.file.metadata()?.len(), by),
        };
        self.at = from
            .checked_add_signed(by)
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

#[cfg(unix)]
impl oneamp_core::symphonia_player::MediaSource for SharedFile {
    fn is_seekable(&self) -> bool {
        self.file.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        self.file.byte_len()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::SharedFile;
    use std::io::{Read, Seek, SeekFrom, Write};

    #[test]
    fn two_readers_of_one_descriptor_keep_their_places() {
        let path = std::env::temp_dir().join(format!("oneamp-fd-{}", std::process::id()));
        std::fs::File::create(&path)
            .and_then(|mut f| f.write_all(b"0123456789"))
            .unwrap();
        let file = std::fs::File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let mut first = SharedFile::new(file.try_clone().unwrap()).unwrap();
        let mut two = [0; 2];
        first.read_exact(&mut two).unwrap();
        let mut second = SharedFile::new(file).unwrap();
        assert_eq!(second.seek(SeekFrom::End(-2)).unwrap(), 8);
        second.read_exact(&mut two).unwrap();
        assert_eq!(&two, b"89");
        first.read_exact(&mut two).unwrap();
        assert_eq!(&two, b"23");
        assert!(first.seek(SeekFrom::Current(-5)).is_err());
    }

    #[test]
    fn a_descriptor_without_places_is_refused_at_once() {
        let (socket, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        let file = std::fs::File::from(std::os::fd::OwnedFd::from(socket));
        assert!(SharedFile::new(file).is_err());
    }
}
