//! Asks for the name under which a curve of the equalizer is kept: PRESETS,
//! Save, As a preset.

use crate::dialog_util::{ConfirmChoice, DialogOutcome, DialogView, confirm_buttons};
use egui::Key;

pub type Outcome = DialogOutcome<String>;

pub struct PresetNameDialog {
    name: String,
    /// Those of the presets there are already.
    taken: Vec<String>,
    last_size_sent: Option<egui::Vec2>,
}

impl PresetNameDialog {
    pub fn new(taken: Vec<String>) -> Self {
        Self {
            name: String::new(),
            taken,
            last_size_sent: None,
        }
    }
}

impl DialogView for PresetNameDialog {
    type Payload = String;

    fn viewport_hash(&self) -> &'static str {
        "oneamp_preset_name_dialog"
    }

    fn title(&self) -> String {
        "OneAmp — Save EQ preset".to_string()
    }

    fn target_width(&self) -> f32 {
        420.0
    }

    fn initial_height(&self) -> f32 {
        140.0
    }

    fn last_size_sent(&mut self) -> &mut Option<egui::Vec2> {
        &mut self.last_size_sent
    }

    fn render_body(&mut self, ui: &mut egui::Ui, outcome: &mut Outcome) {
        ui.label("Preset name:");
        let avail = ui.available_width();
        let edit = ui.add(
            egui::TextEdit::singleline(&mut self.name)
                .desired_width(avail)
                .hint_text("e.g. Bedroom Bass"),
        );
        let enter = edit.lost_focus() && ui.ctx().input(|i| i.key_pressed(Key::Enter));
        let name = self.name.trim();
        let taken = self.taken.iter().any(|other| other == name);

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            // One slip of the finger more to lose the one of that name.
            let choice = confirm_buttons(ui, if taken { "Replace" } else { "Save" });
            if choice == ConfirmChoice::Cancel {
                *outcome = DialogOutcome::Cancelled;
            } else if !name.is_empty() && (choice == ConfirmChoice::Accept || enter && !taken) {
                *outcome = DialogOutcome::Accepted(name.to_owned());
            }
        });
    }
}
