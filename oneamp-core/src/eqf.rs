//! Winamp's equalizer files: `.eqf` with one preset, and libraries of them
//! (`.q1`, or `.eqf` too).
//!
//! 31 bytes of header, then for each preset 257 bytes of name, padded with
//! zeros, and 11 bytes of sliders: the ten bands, then the preamp. A slider
//! has 64 places, from 0 at the top (+12 dB) to 63 at the bottom (-12 dB);
//! its middle, 0 dB, is 31.

use crate::equalizer::{EQ_MAX_DB, EqBands};
use crate::equalizer_presets::EqualizerPreset;
use crate::settings::EqCurve;
use anyhow::{Context, Result, ensure};
use std::io::{Read, Write};

const HEADER: &[u8; 31] = b"Winamp EQ library file v1.1\x1a!--";
const NAME_LEN: usize = 257;
const PRESET_LEN: usize = NAME_LEN + 11;
/// Winamp's own library has 17.
const MAX_PRESETS: u64 = 10_000;

/// 0 dB is 31 and 32 both, which is how Winamp's sliders do it.
fn to_db(place: u8) -> f32 {
    let steps = match place.min(63) {
        up @ 0..=31 => 31.0 - f32::from(up),
        down => 32.0 - f32::from(down),
    };
    steps / 31.0 * EQ_MAX_DB
}

fn to_place(db: f32) -> u8 {
    let steps = (db.clamp(-EQ_MAX_DB, EQ_MAX_DB) / EQ_MAX_DB * 31.0).round();
    if steps < 0.0 {
        (32.0 - steps) as u8
    } else {
        (31.0 - steps) as u8
    }
}

pub fn write(w: &mut impl Write, preset: &EqualizerPreset) -> Result<()> {
    let mut bytes = [0; PRESET_LEN];
    // A zero has to follow the name.
    let mut ends = (0..NAME_LEN).rev();
    let end = ends.find(|&at| preset.name.is_char_boundary(at));
    let name = &preset.name[..end.unwrap_or(0)];
    bytes[..name.len()].copy_from_slice(name.as_bytes());
    let curve = preset.curve.on(EqBands::Winamp);
    let sliders = curve.gains_db.iter().chain([&curve.preamp_db]);
    for (byte, db) in bytes[NAME_LEN..].iter_mut().zip(sliders) {
        *byte = to_place(*db);
    }
    w.write_all(HEADER)?;
    w.write_all(&bytes)?;
    Ok(())
}

/// Every preset of the file; there is at least one.
pub fn read(r: &mut impl Read) -> Result<Vec<EqualizerPreset>> {
    let mut header = [0; HEADER.len()];
    r.read_exact(&mut header).context("not a Winamp EQ file")?;
    ensure!(&header == HEADER, "not a Winamp EQ file");
    let mut bytes = Vec::new();
    r.take(MAX_PRESETS * PRESET_LEN as u64)
        .read_to_end(&mut bytes)?;
    let presets: Vec<_> = bytes
        .as_chunks::<PRESET_LEN>()
        .0
        .iter()
        .map(|preset| {
            let (name, sliders) = preset.split_at(NAME_LEN);
            let end = name.iter().position(|b| *b == 0).unwrap_or(NAME_LEN);
            EqualizerPreset {
                name: crate::text::decode(&name[..end]).into_owned(),
                curve: EqCurve {
                    bands: EqBands::Winamp,
                    gains_db: std::array::from_fn(|i| to_db(sliders[i])),
                    preamp_db: to_db(sliders[10]),
                },
            }
        })
        .collect();
    ensure!(!presets.is_empty(), "the EQ file is cut short");
    Ok(presets)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset(name: &str, gains_db: [f32; 10], preamp_db: f32) -> EqualizerPreset {
        EqualizerPreset {
            name: name.to_owned(),
            curve: EqCurve {
                bands: EqBands::Winamp,
                gains_db,
                preamp_db,
            },
        }
    }

    /// What Winamp writes: `Entry1` as a name, then the eleven sliders.
    fn winamps(sliders: [u8; 11]) -> Vec<u8> {
        let mut file = HEADER.to_vec();
        file.extend(b"Entry1");
        file.resize(HEADER.len() + NAME_LEN, 0);
        file.extend(sliders);
        file
    }

    #[test]
    fn sliders_are_where_winamp_had_them() {
        let up = [EQ_MAX_DB; 10];
        for (sliders, want) in [
            ([31; 11], preset("Entry1", [0.0; 10], 0.0)),
            (
                [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 31],
                preset("Entry1", up, 0.0),
            ),
            (
                [63, 63, 63, 63, 63, 63, 63, 63, 63, 63, 0],
                preset("Entry1", up.map(|db| -db), EQ_MAX_DB),
            ),
        ] {
            let file = winamps(sliders);
            let mut written = Vec::new();
            write(&mut written, &want).unwrap();
            assert_eq!(written, file);
            assert_eq!(read(&mut &file[..]).unwrap(), [want]);
        }
    }

    #[test]
    fn every_place_of_a_slider_is_kept() {
        for place in 0..64 {
            let back = to_place(to_db(place));
            assert!(back == place || (place, back) == (32, 31), "{place} {back}");
        }
        assert_eq!(to_db(255), -EQ_MAX_DB);
    }

    #[test]
    fn a_library_has_several_presets() {
        let mut file = Vec::new();
        write(&mut file, &preset("one", [3.0; 10], 0.0)).unwrap();
        let mut second = Vec::new();
        write(&mut second, &preset("two", [-3.0; 10], 0.0)).unwrap();
        file.extend(&second[HEADER.len()..]);
        let names: Vec<_> = read(&mut &file[..])
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, ["one", "two"]);
    }

    #[test]
    fn a_curve_on_other_bands_is_written_on_winamps() {
        let mut file = Vec::new();
        let iso = EqualizerPreset {
            name: "bass".into(),
            curve: EqCurve::new(
                EqBands::Iso,
                [12.0, 12.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            ),
        };
        write(&mut file, &iso).unwrap();
        let back = &read(&mut &file[..]).unwrap()[0].curve;
        assert_eq!(back.bands, EqBands::Winamp);
        assert_eq!((back.gains_db[0], back.gains_db[1]), (12.0, 0.0));
    }

    #[test]
    fn a_long_name_is_cut_between_letters() {
        let mut file = Vec::new();
        write(&mut file, &preset(&"é".repeat(130), [0.0; 10], 0.0)).unwrap();
        assert_eq!(read(&mut &file[..]).unwrap()[0].name, "é".repeat(128));
    }

    #[test]
    fn other_files_are_refused() {
        assert!(read(&mut &b"junk"[..]).is_err());
        assert!(read(&mut &[0; 400][..]).is_err());
        let file = winamps([31; 11]);
        assert!(read(&mut &file[..file.len() - 1]).is_err());
    }
}
