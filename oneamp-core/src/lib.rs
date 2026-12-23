//! OneAmp's audio core, embeddable.
//!
//! Two ways in:
//!
//! * **Full player** ([`AudioEngine`], feature `player`): give it
//!   [`MediaDescriptor`]s — local files, on-demand or live HTTP with an
//!   injectable [`access::AccessProvider`], or a byte source of your own —
//!   and it decodes, buffers, processes, joins tracks gaplessly or
//!   crossfades, and writes to an output you choose (cpal, a host pull
//!   ring, memory for tests). No UI anywhere.
//! * **PCM processor** ([`dsp::Processor`], always available): the same
//!   EQ / preamp / ReplayGain / loudness / balance / mono / limiter
//!   chain over blocks a platform player hands you. No thread, no
//!   device, no network; builds for `wasm32-unknown-unknown`.
//!
//! See `docs/embedding/` in the repository for the responsibilities
//! split, the capability matrix and the Tesserafin integration guide.

pub mod atomic_write;
#[cfg(feature = "player")]
mod demux;
pub mod dsp;
pub mod eqf;
pub mod equalizer;
pub mod equalizer_presets;
pub mod error;
#[cfg(feature = "desktop")]
pub mod playlist;
#[cfg(feature = "http")]
pub mod playlist_file;
pub mod queue;
#[cfg(feature = "desktop")]
pub mod recent_files;
#[cfg(feature = "desktop")]
pub mod serde_path;
pub mod settings;
mod text;

#[cfg(feature = "http")]
pub mod access;
#[cfg(feature = "player")]
pub mod engine;
#[cfg(feature = "http")]
mod http_client;
#[cfg(feature = "http")]
pub mod http_range;
#[cfg(feature = "http")]
pub mod http_stream;
#[cfg(feature = "player")]
pub mod loudness_scan;
#[cfg(feature = "player")]
pub mod media;
#[cfg(feature = "player")]
pub mod output;
#[cfg(feature = "player")]
pub mod resample;
#[cfg(feature = "player")]
mod source;
#[cfg(feature = "player")]
pub mod symphonia_player;
#[cfg(feature = "tags")]
pub mod tag_editor;
#[cfg(feature = "player")]
pub mod track;
#[cfg(feature = "player")]
pub mod visualization;
#[cfg(feature = "player")]
mod worker;
#[cfg(feature = "skins")]
pub mod wsz;

pub use atomic_write::write_atomic;
pub use dsp::{ListeningContext, MAX_VOLUME, MediaGain, ReplayGainMode};
pub use equalizer::{EQ_MAX_DB, Equalizer};
pub use equalizer_presets::{
    BuiltinPresets, EQ_FREQUENCIES, EqualizerPreset, PresetManager, follow_preamp_db,
    preamp_db_for_gains,
};
pub use error::{ErrorCategory, PlayerError};
#[cfg(feature = "desktop")]
pub use playlist::{Playlist, PlaylistEntry, Problem, SortOrder};
pub use queue::PlayQueue;
#[cfg(feature = "desktop")]
pub use recent_files::{RecentFile, RecentFiles};
pub use settings::{AudioSettings, EqCurve, RepeatMode};

#[cfg(feature = "http")]
pub use access::{Access, AccessProvider, RenewReason, StaticAccess};
#[cfg(feature = "player")]
pub use engine::{
    AudioCommand, AudioEngine, AudioEvent, CommandId, EngineConfig, OutputPolicy, PlaybackInstance,
    PlaybackSnapshot, PlayerState, SendError,
};
#[cfg(feature = "http")]
pub use http_client::HttpConfig;
#[cfg(feature = "http")]
pub use http_stream::is_stream_url;
#[cfg(feature = "player")]
pub use media::{
    AUDIO_EXTENSIONS, CancelToken, Delivery, MediaDescriptor, MediaId, MediaLocation,
    MediaMetadata, SourceFactory,
};
#[cfg(feature = "system-output")]
pub use output::cpal::list_output_devices;
#[cfg(feature = "player")]
pub use track::TrackInfo;
#[cfg(feature = "player")]
pub use visualization::Visuals;

/// First 4-digit run in a date-ish tag (`"1994-07-15"`, `"(1994)"`).
#[cfg(any(feature = "player", feature = "tags"))]
pub(crate) fn parse_year(raw: &str) -> Option<u32> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4].iter().all(|b| b.is_ascii_digit()) {
            return std::str::from_utf8(&bytes[i..i + 4]).ok()?.parse().ok();
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(feature = "player", feature = "tags"))]
    #[test]
    fn parse_year_finds_four_digits() {
        assert_eq!(parse_year("1994-07-15"), Some(1994));
        assert_eq!(parse_year("(1994)"), Some(1994));
        assert_eq!(parse_year("94"), None);
    }
}
