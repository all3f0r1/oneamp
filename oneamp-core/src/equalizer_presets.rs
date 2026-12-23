//! Equalizer curves with a name: the ones that come with OneAmp and the ones
//! the user saves.

use crate::equalizer::EqBands;
use crate::settings::EqCurve;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EqualizerPreset {
    pub name: String,
    #[serde(flatten)]
    pub curve: EqCurve,
}

/// Name and gains, at 31.5, 63, 125, 250, 500, 1000, 2000, 4000, 8000 and
/// 16000 Hz.
const BUILT_IN: [(&str, [f32; 10]); 16] = [
    ("Flat", [0.0; 10]),
    // Punch and presence, without hollowing out the mids.
    (
        "Rock",
        [4.0, 3.0, 1.0, -1.0, -2.0, -1.0, 1.0, 3.0, 4.0, 3.0],
    ),
    ("Pop", [2.0, 1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 3.0, 2.0, 1.0]),
    ("Jazz", [3.0, 2.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 2.0]),
    (
        "Classical",
        [2.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0],
    ),
    (
        "Electronic",
        [6.0, 5.0, 3.0, 1.0, -1.0, 0.0, 2.0, 4.0, 5.0, 5.0],
    ),
    // Less at 8 kHz, where "s" sounds are.
    (
        "Hip-Hop",
        [7.0, 6.0, 4.0, 1.0, 0.0, -1.0, 1.0, 3.0, 2.0, 1.0],
    ),
    // The dip separates distorted guitars from drums.
    (
        "Metal",
        [5.0, 5.0, 3.0, 0.0, -3.0, -2.0, 1.0, 3.0, 5.0, 4.0],
    ),
    (
        "Acoustic",
        [3.0, 2.0, 1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 3.0, 2.0],
    ),
    (
        "Bass Boost",
        [8.0, 7.0, 5.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    ),
    (
        "Treble Boost",
        [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 3.0, 5.0, 7.0, 7.0],
    ),
    // Speech is understood by what is between 1 and 4 kHz; a boost at 250 Hz
    // would only make it muddy.
    (
        "Vocal Boost",
        [-1.0, -1.0, 0.0, 1.0, 2.0, 4.0, 5.0, 4.0, 1.0, 0.0],
    ),
    // Small drivers lack bass, and their box rings between 1 and 3 kHz.
    (
        "Laptop Speakers",
        [6.0, 6.0, 4.0, 2.0, 0.0, -1.0, -1.0, 1.0, 3.0, 3.0],
    ),
    (
        "Headphones",
        [3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 2.0],
    ),
    (
        "Large Hall",
        [5.0, 4.0, 2.0, 1.0, 0.0, 0.0, -1.0, 0.0, 2.0, 3.0],
    ),
    ("Club", [6.0, 5.0, 3.0, 1.0, 0.0, 0.0, 2.0, 4.0, 5.0, 4.0]),
];

impl EqualizerPreset {
    /// The ones that come with OneAmp. None of them plays anything louder
    /// than it is: their preamp makes up for what they raise.
    pub fn built_in() -> &'static [Self] {
        static PRESETS: LazyLock<Vec<EqualizerPreset>> = LazyLock::new(|| {
            BUILT_IN
                .iter()
                .map(|(name, gains)| EqualizerPreset {
                    name: (*name).to_owned(),
                    curve: EqCurve::new(EqBands::Iso, *gains),
                })
                .collect()
        });
        &PRESETS
    }
}

/// The user's own presets, by name.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PresetManager {
    custom_presets: BTreeMap<String, EqualizerPreset>,
}

impl PresetManager {
    /// Those saved at `path`; none when there is no such file.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(json) => serde_json::from_slice(&json).context("not a preset file"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).context("cannot read the presets"),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_vec_pretty(self).context("cannot write the presets")?;
        crate::write_atomic(path, &json).context("cannot write the presets")
    }

    /// Whether the user has a preset of that name.
    pub fn contains(&self, name: &str) -> bool {
        self.custom_presets.contains_key(name)
    }

    /// Replaces the one of that name.
    pub fn add(&mut self, preset: EqualizerPreset) {
        self.custom_presets.insert(preset.name.clone(), preset);
    }

    /// Next to one of the same name, as `Rock (2)`, unless that has the same
    /// curve.
    pub fn add_beside(&mut self, mut preset: EqualizerPreset) {
        let name = match preset.name.trim() {
            "" => "Preset",
            name => name,
        }
        .to_owned();
        preset.name = name.clone();
        let mut number = 1;
        while let Some(other) = self.custom_presets.get(&preset.name) {
            if other.curve == preset.curve {
                return;
            }
            number += 1;
            preset.name = format!("{name} ({number})");
        }
        self.add(preset);
    }

    pub fn remove(&mut self, name: &str) -> Option<EqualizerPreset> {
        self.custom_presets.remove(name)
    }

    /// In the order of their names.
    pub fn iter(&self) -> impl Iterator<Item = &EqualizerPreset> {
        self.custom_presets.values()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_boost_comes_with_the_preamp_that_makes_up_for_it() {
        for EqualizerPreset { name, curve } in EqualizerPreset::built_in() {
            let highest = curve.gains_db.iter().fold(0.0, |a: f32, b| a.max(*b));
            let left = highest + curve.preamp_db;
            assert!((-0.5..=0.0).contains(&left), "{name}: {left} dB");
        }
    }

    #[test]
    fn the_users_presets_come_back() {
        let dir = std::env::temp_dir().join(format!("oneamp-presets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("presets.json");
        assert_eq!(
            PresetManager::load(&path).unwrap(),
            PresetManager::default()
        );

        let mut presets = PresetManager::default();
        for name in ["b", "a"] {
            presets.add(EqualizerPreset {
                name: name.into(),
                curve: EqCurve::new(EqBands::Winamp, [3.0; 10]),
            });
        }
        presets.save(&path).unwrap();
        let mut back = PresetManager::load(&path).unwrap();
        assert_eq!(back, presets);
        let names: Vec<_> = back.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        assert!(back.contains("a") && !back.contains("c"));
        assert_eq!(back.remove("a").unwrap().name, "a");
        assert!(!back.contains("a"));

        std::fs::write(&path, "{").unwrap();
        assert!(PresetManager::load(&path).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_preset_of_the_same_name_is_kept_beside() {
        let preset = |name: &str, db| EqualizerPreset {
            name: name.into(),
            curve: EqCurve::new(EqBands::Winamp, [db; 10]),
        };
        let mut presets = PresetManager::default();
        for (name, db) in [
            ("Rock", 1.0),
            ("Rock", 2.0),
            ("Rock", 2.0),
            (" Rock ", 3.0),
            ("Rock", 1.0),
            ("", 1.0),
            ("", 1.0),
        ] {
            presets.add_beside(preset(name, db));
        }
        let all: Vec<_> = presets
            .iter()
            .map(|p| (p.name.as_str(), p.curve.gains_db[0]))
            .collect();
        let wanted = [
            ("Preset", 1.0),
            ("Rock", 1.0),
            ("Rock (2)", 2.0),
            ("Rock (3)", 3.0),
        ];
        assert_eq!(all, wanted);
    }

    /// OneAmp 1.4 didn't say which bands: there was one kind.
    #[test]
    fn presets_of_older_versions_are_read() {
        let json = r#"{"custom_presets":{"Mine":{"name":"Mine",
            "gains":[1,2,3,4,5,6,7,8,9,10],"description":null,"preamp_db":-3.5}}}"#;
        let presets: PresetManager = serde_json::from_str(json).unwrap();
        let mine = presets.iter().next().unwrap();
        assert_eq!(mine.curve.bands, EqBands::Iso);
        assert_eq!(mine.curve.gains_db[9], 10.0);
        assert_eq!(mine.curve.preamp_db, -3.5);
    }
}
