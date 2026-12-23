//! The menu of the PRESETS button: as Winamp's, but with the presets right
//! in it.

use super::{EqualizerAction as E, EqualizerView};
use crate::wsz_ui::components::MenuItem;
use crate::wsz_ui::main_window::MainWindowAction;
use oneamp_core::EqualizerPreset;

pub(super) fn items(view: &EqualizerView) -> Vec<MenuItem> {
    let action = |label: &str, action| MenuItem::action(label, MainWindowAction::Equalizer(action));
    let preset = |preset: &EqualizerPreset| {
        let load = MainWindowAction::Equalizer(E::Load(preset.curve));
        MenuItem::toggle(&preset.name, load, view.curve.is_like(&preset.curve))
    };

    let mut load: Vec<_> = EqualizerPreset::built_in().iter().map(preset).collect();
    let mut own = view.presets.iter().map(preset);
    load.extend(own.next().map(MenuItem::with_separator));
    load.extend(own);
    load.push(action("From a file…", E::LoadFile).with_separator());

    let mut save = vec![
        action("As a preset…", E::SavePreset),
        action("To a file…", E::SaveFile),
    ];
    // Not by a slip of the mouse.
    let delete_it = |label: &str, it| MenuItem::parent(label, vec![action("Delete it", it)]);
    let mut delete: Vec<_> = view
        .presets
        .iter()
        .map(|preset| delete_it(&preset.name, E::DeletePreset(preset.name.clone())))
        .collect();
    if view.for_track.is_some() {
        save.push(action("For this track only", E::SaveForTrack).with_separator());
    }
    if view.for_track == Some(true) {
        let own = delete_it("The curve of this track", E::DeleteForTrack);
        delete.push(own.with_separator());
    }

    let mut menu = vec![
        MenuItem::parent("Load", load),
        MenuItem::parent("Save", save),
    ];
    if !delete.is_empty() {
        menu.push(MenuItem::parent("Delete", delete));
    }
    menu
}
