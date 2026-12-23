//! The audio configuration as one versioned document. The host decides
//! where it lives (a file, a server profile, platform preferences); this
//! module only defines it, migrates it and validates it.

use crate::dsp::{DspParams, MultichannelMode, ReplayGainMode};
use crate::equalizer::{EQ_MAX_DB, EqBands, Equalizer};
use std::collections::BTreeMap;

/// Repeat mode. Only `One` is applied by the engine itself (the media
/// is prepared again as its own successor, gaplessly); `All` and `Off`
/// are queue policy, owned by whoever owns the queue
/// ([`crate::PlayQueue`] or the host).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum RepeatMode {
    #[default]
    Off,
    One,
    All,
}

/// Where the sliders of the equalizer are.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EqCurve {
    pub bands: EqBands,
    /// One gain per band, ±[`EQ_MAX_DB`].
    #[serde(alias = "gains")]
    pub gains_db: [f32; 10],
    pub preamp_db: f32,
}

impl EqCurve {
    /// With the preamp that keeps it from raising anything.
    pub fn new(bands: EqBands, gains_db: [f32; 10]) -> Self {
        let mut curve = Self {
            bands,
            gains_db,
            preamp_db: 0.0,
        }
        .sanitized();
        curve.preamp_db = curve.safe_preamp_db();
        curve
    }

    pub fn sanitized(mut self) -> Self {
        for db in self.gains_db.iter_mut().chain([&mut self.preamp_db]) {
            *db = if db.is_finite() {
                db.clamp(-EQ_MAX_DB, EQ_MAX_DB)
            } else {
                0.0
            };
        }
        self
    }

    /// The preamp at which the curve plays no frequency louder than it is in
    /// the media: 0 dB, or as much under it as the curve goes above.
    pub fn safe_preamp_db(&self) -> f32 {
        let mut eq = Equalizer::new(48_000.0, self.bands);
        eq.set(true, self.bands, &self.gains_db);
        0.0 - eq.peak_db().min(EQ_MAX_DB)
    }

    /// `change` the bands. A preamp that is the safe one follows them, so
    /// that the limiter isn't left to deal with a boost; one that was set by
    /// hand stays.
    fn change(mut self, change: impl FnOnce(&mut Self)) -> Self {
        let follows = (self.preamp_db - self.safe_preamp_db()).abs() < 0.05;
        change(&mut self);
        let mut curve = self.sanitized();
        if follows {
            curve.preamp_db = curve.safe_preamp_db();
        }
        curve
    }

    pub fn with_gains(self, gains_db: [f32; 10]) -> Self {
        self.change(|c| c.gains_db = gains_db)
    }

    /// With one slider moved.
    pub fn with_band(self, band: usize, db: f32) -> Self {
        let mut gains_db = self.gains_db;
        if let Some(gain) = gains_db.get_mut(band) {
            *gain = db;
        }
        self.with_gains(gains_db)
    }

    /// Whether the sliders are where `other` puts them. The preamp only makes
    /// it louder or softer.
    pub fn is_like(&self, other: &Self) -> bool {
        let wanted = other.on(self.bands).gains_db;
        let mut gains = self.gains_db.iter().zip(wanted);
        gains.all(|(is, wanted)| (is - wanted).abs() < 0.05)
    }

    /// The same curve, on the sliders of other bands.
    pub fn on(self, bands: EqBands) -> Self {
        if bands == self.bands {
            return self;
        }
        self.change(|c| {
            c.gains_db = c.bands.convert(&c.gains_db, bands);
            c.bands = bands;
        })
    }
}

/// Winamp's EQ AUTO: per-media presets, resolved by stable media id.
///
/// Contract: the *global* curve is the one set by hand and is what gets
/// saved. An auto preset plays while its media plays and never becomes
/// the global curve; editing the EQ while a preset plays makes the
/// edited curve global (and ends the preset for that media).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EqAutoSettings {
    pub enabled: bool,
    /// Keyed by [`crate::MediaId`] string.
    pub presets: BTreeMap<String, EqCurve>,
}

impl EqAutoSettings {
    /// The preset for `media_id`, when AUTO is on and one exists.
    pub fn resolve(&self, media_id: &str) -> Option<EqCurve> {
        self.enabled
            .then(|| self.presets.get(media_id).copied())
            .flatten()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CrossfadeSettings {
    pub enabled: bool,
    /// Fade length, 0.5..=30 s.
    pub seconds: f32,
}

impl Default for CrossfadeSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            seconds: 3.0,
        }
    }
}

/// Everything the user can set about audio, as one document.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    /// Format version; see [`AudioSettings::VERSION`].
    pub version: u32,
    /// 0..=[`crate::MAX_VOLUME`].
    pub volume: f32,
    pub muted: bool,
    pub balance: f32,
    pub eq_enabled: bool,
    /// The global (hand-set) curve.
    pub eq: EqCurve,
    pub eq_auto: EqAutoSettings,
    pub replaygain: ReplayGainMode,
    /// Raise a media no further than its peak allows, rather than have
    /// the limiter work on it.
    pub replaygain_prevent_clipping: bool,
    pub loudness: bool,
    pub mono: bool,
    pub multichannel: MultichannelMode,
    pub crossfade: CrossfadeSettings,
    pub repeat: RepeatMode,
    /// Output device name; `None` = default.
    pub output_device: Option<String>,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            version: Self::VERSION,
            volume: 1.0,
            muted: false,
            balance: 0.0,
            eq_enabled: false,
            eq: EqCurve::default(),
            eq_auto: EqAutoSettings::default(),
            replaygain: ReplayGainMode::Off,
            replaygain_prevent_clipping: true,
            loudness: false,
            mono: false,
            multichannel: MultichannelMode::FoldToStereo,
            crossfade: CrossfadeSettings::default(),
            repeat: RepeatMode::Off,
            output_device: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SettingsError {
    Parse(String),
    /// Written by a newer version of the library.
    UnsupportedVersion(u32),
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SettingsError::Parse(e) => write!(f, "invalid audio settings: {e}"),
            SettingsError::UnsupportedVersion(v) => write!(
                f,
                "audio settings version {v} is newer than supported ({})",
                AudioSettings::VERSION
            ),
        }
    }
}

impl std::error::Error for SettingsError {}

impl AudioSettings {
    pub const VERSION: u32 = 1;

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("settings serialise")
    }

    /// Parse, migrate and sanitize. Unknown fields are ignored and
    /// missing ones take their defaults, so older documents import.
    pub fn from_json(json: &str) -> Result<Self, SettingsError> {
        let value: serde_json::Value =
            serde_json::from_str(json).map_err(|e| SettingsError::Parse(e.to_string()))?;
        let version = value
            .get("version")
            .and_then(|v| v.as_u64())
            .unwrap_or(Self::VERSION as u64) as u32;
        if version > Self::VERSION {
            return Err(SettingsError::UnsupportedVersion(version));
        }
        // Version 1 is the first; later versions migrate `value` here.
        let mut s: Self =
            serde_json::from_value(value).map_err(|e| SettingsError::Parse(e.to_string()))?;
        s.version = Self::VERSION;
        Ok(s.sanitized())
    }

    pub fn sanitized(mut self) -> Self {
        let f = |v: f32, d: f32| if v.is_finite() { v } else { d };
        self.volume = f(self.volume, 1.0).clamp(0.0, crate::dsp::MAX_VOLUME);
        self.balance = f(self.balance, 0.0).clamp(-1.0, 1.0);
        self.eq = self.eq.sanitized();
        for c in self.eq_auto.presets.values_mut() {
            *c = c.sanitized();
        }
        self.crossfade.seconds = f(self.crossfade.seconds, 3.0).clamp(0.5, 30.0);
        self
    }

    /// Chain parameters for a media, applying `curve` (an auto preset or
    /// the global curve). Volume follows the player's split: the part
    /// above unity in the chain, the rest left to the output.
    pub fn dsp_params(&self, curve: &EqCurve) -> DspParams {
        let audible = if self.muted { 0.0 } else { self.volume };
        DspParams {
            eq_enabled: self.eq_enabled,
            eq_bands: curve.bands,
            eq_gains_db: curve.gains_db,
            // It belongs to the equalizer, and goes off with it.
            preamp_db: if self.eq_enabled {
                curve.preamp_db
            } else {
                0.0
            },
            replaygain: self.replaygain,
            replaygain_prevent_clipping: self.replaygain_prevent_clipping,
            volume: if self.muted {
                1.0
            } else {
                self.volume.max(1.0)
            },
            balance: self.balance,
            mono: self.mono,
            loudness: self.loudness,
            loudness_volume: audible.min(1.0),
            multichannel: self.multichannel,
        }
    }

    /// Attenuation left to the output (0..=1).
    pub fn device_volume(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.volume.min(1.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_sanitizes() {
        let mut s = AudioSettings {
            volume: 1.2,
            eq_enabled: true,
            ..Default::default()
        };
        s.eq.gains_db[3] = 4.5;
        s.eq_auto.enabled = true;
        s.eq_auto
            .presets
            .insert("item-1".into(), EqCurve::new(EqBands::Winamp, [1.0; 10]));
        let back = AudioSettings::from_json(&s.to_json()).unwrap();
        assert_eq!(back, s);

        let wild = r#"{"version":1,"volume":99,"balance":-5,"eq":{"gains_db":[50,0,0,0,0,0,0,0,0,0],"preamp_db":0},"future_field":true}"#;
        let s = AudioSettings::from_json(wild).unwrap();
        assert_eq!(s.volume, crate::dsp::MAX_VOLUME);
        assert_eq!(s.balance, -1.0);
        assert_eq!(s.eq.gains_db[0], EQ_MAX_DB);
    }

    #[test]
    fn rejects_newer_versions_and_imports_older_partial_documents() {
        assert_eq!(
            AudioSettings::from_json(r#"{"version":7}"#),
            Err(SettingsError::UnsupportedVersion(7))
        );
        let s = AudioSettings::from_json(r#"{"mono":true}"#).unwrap();
        assert!(s.mono);
        assert_eq!(s.version, AudioSettings::VERSION);
    }

    #[test]
    fn one_preset_is_heard_until_a_slider_is_moved() {
        use crate::EqualizerPreset;
        for bands in [EqBands::Iso, EqBands::Winamp] {
            for preset in EqualizerPreset::built_in() {
                let mut curve = preset.curve.on(bands);
                curve.preamp_db = 1.0;
                let like: Vec<_> = EqualizerPreset::built_in()
                    .iter()
                    .filter(|other| curve.is_like(&other.curve))
                    .collect();
                assert_eq!(like, [preset]);
                let moved = curve.with_band(3, curve.gains_db[3] + 0.1);
                assert!(!moved.is_like(&preset.curve));
            }
        }
    }

    #[test]
    fn eq_auto_resolves_only_when_enabled() {
        let mut a = EqAutoSettings::default();
        a.presets
            .insert("x".into(), EqCurve::default().with_band(0, 3.0));
        assert_eq!(a.resolve("x"), None);
        a.enabled = true;
        assert_eq!(a.resolve("x").unwrap().gains_db[0], 3.0);
        assert_eq!(a.resolve("y"), None);
    }

    #[test]
    fn volume_above_unity_goes_through_the_chain() {
        let s = AudioSettings {
            volume: 1.4,
            ..Default::default()
        };
        assert_eq!(s.dsp_params(&s.eq).volume, 1.4);
        assert_eq!(s.device_volume(), 1.0);
    }

    #[test]
    fn nothing_touches_the_sound_until_it_is_asked_for() {
        let s = AudioSettings::from_json("{}").unwrap();
        let p = s.dsp_params(&s.eq);
        assert_eq!(p.replaygain, ReplayGainMode::Off);
        assert!(!p.eq_enabled && !p.loudness && !p.mono);
        assert_eq!((p.volume, p.balance, p.preamp_db), (1.0, 0.0, 0.0));
    }
}
