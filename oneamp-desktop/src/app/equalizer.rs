//! The equalizer: what is asked for in its window and with its keys, and
//! the presets of the user.
//!
//! Some tracks have a curve of their own. The engine changes to it and back
//! (`oneamp_core::settings::EqAutoSettings`), as only it knows when one track
//! runs into the next. The sliders are those of the curve that is heard: they
//! never change the one for all tracks while that of a track plays.

use super::OneAmpApp;
use super::state::AppState;
use crate::config::EqualizerConfig;
use crate::windows::{EqSlider, EqualizerAction, EqualizerView};
use oneamp_core::{AudioCommand, EqBands, EqCurve, EqualizerPreset, MediaId, PresetManager, eqf};
use std::path::PathBuf;
use std::time::Duration;

const NOTICE: Duration = Duration::from_millis(2500);

/// The user's presets are next to the configuration.
fn presets_path() -> Option<PathBuf> {
    let config = crate::config::AppConfig::config_path().ok()?;
    Some(config.with_file_name("eq_presets.json"))
}

/// The presets the user saved. A file that can't be read is kept under
/// another name: the next preset that is saved starts a new one.
pub(super) fn load_presets() -> PresetManager {
    let Some(path) = presets_path() else {
        return Default::default();
    };
    PresetManager::load(&path).unwrap_or_else(|e| {
        eprintln!("{}: {e:#}", path.display());
        let _ = std::fs::rename(&path, path.with_extension("json.broken"));
        Default::default()
    })
}

/// What its window shows now.
pub(super) fn view<'a>(
    state: &AppState,
    config: &EqualizerConfig,
    presets: &'a PresetManager,
) -> EqualizerView<'a> {
    let track = state.current_track.as_ref();
    EqualizerView {
        enabled: state.equalizer.enabled,
        auto: config.auto,
        curve: state.equalizer.curve,
        presets,
        for_track: track.map(|track| config.auto_presets.contains_key(track.id.as_str())),
    }
}

impl OneAmpApp {
    fn playing_id(&self) -> Option<MediaId> {
        Some(self.state.current_track.as_ref()?.id.clone())
    }

    /// The track that plays with a curve of its own.
    fn on_its_own_curve(&self) -> Option<MediaId> {
        self.audio.snapshot()?.eq.auto_for.clone()
    }

    /// The curve for all tracks, even while that of a track plays.
    pub(super) fn global_eq(&self) -> EqCurve {
        match self.audio.snapshot() {
            Some(snap) if snap.eq.auto_for.is_some() => snap.eq.global,
            _ => self.state.equalizer.curve,
        }
    }

    /// Give the sliders other frequencies. Every curve moves with them, to
    /// sound as before.
    pub(super) fn set_eq_sliders(&mut self, bands: EqBands) {
        self.config = self.live_config();
        self.config.equalizer.sliders = bands;
        self.config.equalizer.curve = self.config.equalizer.on_sliders();
        self.audio
            .send_command(AudioCommand::ApplySettings(Box::new(
                self.config.audio_settings(),
            )));
        self.mark_dirty();
    }

    pub(super) fn equalizer(&mut self, action: EqualizerAction) {
        use EqualizerAction as E;
        let curve = self.state.equalizer.curve;
        match action {
            E::ToggleEnabled => self.enable_eq(!self.state.equalizer.enabled),
            E::ToggleAuto => self.set_eq_auto(!self.config.equalizer.auto),
            E::SetSlider(slider, db) => self.put_eq_slider(slider, db),
            E::StepSlider(slider, by) => {
                self.put_eq_slider(slider, super::input::next_multiple(slider.of(&curve), by));
            }
            E::ResetSlider(slider) => self.put_eq_slider(
                slider,
                match slider {
                    EqSlider::Band(_) => 0.0,
                    EqSlider::Preamp => curve.safe_preamp_db(),
                },
            ),
            E::SetAllBands(db) => self.set_eq_curve(curve.with_gains([db; 10])),
            // Asking for a preset is asking to hear it.
            E::Load(preset) => {
                self.set_eq_curve(preset.on(curve.bands));
                self.enable_eq(true);
            }
            E::LoadFile => self.load_eq_file(),
            E::SavePreset => {
                if self.preset_name_dialog.is_none() {
                    let names = self.presets.iter().map(|p| p.name.clone()).collect();
                    self.preset_name_dialog =
                        Some(crate::preset_name_dialog::PresetNameDialog::new(names));
                }
            }
            E::SaveFile => self.save_eq_file(),
            E::SaveForTrack => {
                if let Some(id) = self.playing_id() {
                    self.save_eq_for(id, curve);
                    self.set_eq_auto(true);
                    self.push_toast("This track has its own curve now", NOTICE);
                }
            }
            E::DeletePreset(name) => {
                self.presets.remove(&name);
                if self.save_presets() {
                    self.push_toast(format!("Preset deleted: {name}"), NOTICE);
                }
            }
            E::DeleteForTrack => {
                if let Some(id) = self.playing_id() {
                    self.config.equalizer.auto_presets.remove(id.as_str());
                    self.audio
                        .send_command(AudioCommand::SetEqAutoPreset(id, None));
                    self.mark_dirty();
                    self.push_toast("This track plays with the curve for all again", NOTICE);
                }
            }
        }
    }

    fn enable_eq(&mut self, on: bool) {
        self.state.equalizer.enabled = on;
        self.audio
            .send_command(AudioCommand::SetEqualizerEnabled(on));
    }

    fn set_eq_auto(&mut self, on: bool) {
        self.config.equalizer.auto = on;
        self.audio.send_command(AudioCommand::SetEqAuto(on));
        self.mark_dirty();
    }

    fn set_eq_curve(&mut self, curve: EqCurve) {
        self.state.equalizer.curve = curve;
        match self.on_its_own_curve() {
            Some(id) => self.save_eq_for(id, curve),
            None => self
                .audio
                .send_command(AudioCommand::SetEqualizerCurve(curve)),
        }
    }

    fn save_eq_for(&mut self, id: MediaId, curve: EqCurve) {
        let own = &mut self.config.equalizer.auto_presets;
        own.insert(id.as_str().to_owned(), curve);
        self.audio
            .send_command(AudioCommand::SetEqAutoPreset(id, Some(curve)));
        self.mark_dirty();
    }

    /// Move a slider, and say where it is, as Winamp does.
    fn put_eq_slider(&mut self, slider: EqSlider, db: f32) {
        self.set_eq_curve(slider.put(self.state.equalizer.curve, db));
        let curve = self.state.equalizer.curve;
        let (name, db) = (slider.name(curve.bands), slider.of(&curve));
        let whose = if self.on_its_own_curve().is_some() {
            " (this track)"
        } else {
            ""
        };
        self.windows.main_window_mut().show_message(
            format!("EQ: {name} {db:+.1} dB{whose}"),
            format!("{db:+.1}dB"),
        );
    }

    /// One preset is for now; several are for later.
    fn load_eq_file(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Winamp equalizer", &["eqf", "q1", "EQF", "Q1"])
            .pick_file()
        else {
            return;
        };
        let presets = std::fs::File::open(&path)
            .map_err(Into::into)
            .and_then(|file| eqf::read(&mut std::io::BufReader::new(file)));
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        match presets.as_deref() {
            Err(e) => self.push_toast(format!("{file}: {e:#}"), Duration::from_secs(4)),
            Ok([preset]) => self.equalizer(EqualizerAction::Load(preset.curve)),
            Ok(presets) => {
                for preset in presets {
                    self.presets.add_beside(preset.clone());
                }
                if self.save_presets() {
                    self.push_toast(
                        format!("{} presets of {file} are under Load now", presets.len()),
                        Duration::from_secs(4),
                    );
                }
            }
        }
    }

    fn save_eq_file(&mut self) {
        let curve = self.state.equalizer.curve;
        let playing = self
            .presets
            .iter()
            .chain(EqualizerPreset::built_in())
            .find(|preset| curve.is_like(&preset.curve));
        // A name may be `AC/DC`.
        let name = playing.map_or("Equalizer".to_owned(), |preset| {
            preset.name.replace(['/', '\\'], "-")
        });
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Winamp equalizer", &["eqf"])
            .set_file_name(format!("{name}.eqf"))
            .save_file()
        else {
            return;
        };
        let preset = EqualizerPreset {
            name: path
                .file_stem()
                .map_or(name, |stem| stem.to_string_lossy().into_owned()),
            curve,
        };
        let mut bytes = Vec::new();
        let saved = eqf::write(&mut bytes, &preset)
            .and_then(|()| oneamp_core::write_atomic(&path, &bytes).map_err(Into::into));
        if let Err(e) = saved {
            crate::dialog_util::show_error(&format!("The curve is not saved: {e}"));
        }
    }

    /// Keep the curve under this name, in place of the one that had it.
    pub(super) fn save_preset(&mut self, name: String) {
        self.presets.add(EqualizerPreset {
            name: name.clone(),
            curve: self.state.equalizer.curve,
        });
        if self.save_presets() {
            self.push_toast(format!("Preset saved: {name}"), NOTICE);
        }
    }

    /// Whether it worked; if not, the user has been told.
    pub(super) fn save_presets(&mut self) -> bool {
        let saved = presets_path().map_or(Ok(()), |path| self.presets.save(&path));
        if let Err(e) = &saved {
            self.push_toast(
                format!("The presets are not saved: {e:#}"),
                Duration::from_secs(4),
            );
        }
        saved.is_ok()
    }

    pub(super) fn rename_preset(&mut self, old: &str, new: &str) {
        if new.is_empty() || new == old {
            return;
        }
        if self.presets.contains(new) {
            self.push_toast(format!("There is a preset {new} already"), NOTICE);
        } else if let Some(mut preset) = self.presets.remove(old) {
            preset.name = new.to_owned();
            self.presets.add(preset);
            self.save_presets();
        }
    }
}
