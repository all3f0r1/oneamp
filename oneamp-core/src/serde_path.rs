//! `#[serde(with = "oneamp_core::serde_path")]` for a `PathBuf`.
//!
//! serde refuses a path that isn't Unicode, and one such file name in a
//! playlist would keep the whole session from being saved. It is written as
//! a list of bytes instead; any other path is a plain string.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::path::{Path, PathBuf};

pub fn serialize<S: Serializer>(path: &Path, s: S) -> Result<S::Ok, S::Error> {
    Out(path).serialize(s)
}

pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<PathBuf, D::Error> {
    In::deserialize(d).map(PathBuf::from)
}

/// The same for an `Option<PathBuf>`.
pub mod option {
    use super::*;

    pub fn serialize<S: Serializer>(path: &Option<PathBuf>, s: S) -> Result<S::Ok, S::Error> {
        path.as_deref().map(Out).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<PathBuf>, D::Error> {
        Ok(Option::<In>::deserialize(d)?.map(PathBuf::from))
    }
}

/// The file name as the system knows it.
pub(crate) fn path_bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().as_encoded_bytes().to_vec()
}

#[cfg(unix)]
pub(crate) fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(bytes).into()
}

#[cfg(not(unix))]
pub(crate) fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(&*crate::text::decode(bytes))
}

struct Out<'a>(&'a Path);

impl Serialize for Out<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0.to_str() {
            Some(text) => s.serialize_str(text),
            None => path_bytes(self.0).serialize(s),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum In {
    Text(PathBuf),
    Bytes(Vec<u8>),
}

impl From<In> for PathBuf {
    fn from(path: In) -> Self {
        match path {
            In::Text(path) => path,
            In::Bytes(bytes) => path_from_bytes(&bytes),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[derive(Serialize, Deserialize, PartialEq, Debug)]
    struct Paths {
        #[serde(with = "super")]
        a: PathBuf,
        #[serde(with = "super::option", default)]
        b: Option<PathBuf>,
    }

    #[test]
    fn a_path_that_is_not_unicode_survives() {
        for (path, json) in [
            (&b"/m/\xc3\xa9.mp3"[..], r#"{"a":"/m/é.mp3","b":null}"#),
            (b"/\xe9", r#"{"a":[47,233],"b":null}"#),
        ] {
            let mut p = Paths {
                a: path_from_bytes(path),
                b: None,
            };
            assert_eq!(serde_json::to_string(&p).unwrap(), json);
            p.b = Some(p.a.clone());
            let json = serde_json::to_string(&p).unwrap();
            assert_eq!(serde_json::from_str::<Paths>(&json).unwrap(), p);
        }
        let without: Paths = serde_json::from_str(r#"{"a":"x"}"#).unwrap();
        assert_eq!(without.b, None);
    }
}
