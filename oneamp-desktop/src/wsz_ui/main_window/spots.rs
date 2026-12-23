//! What can be clicked in the main window, except the sliders: where it is,
//! in full and in mini mode, and how the skin draws it.

use crate::wsz_ui::renderer::Part;
use egui::{Pos2, Rect, Vec2};
use oneamp_core::wsz::skin::SkinComponent;

/// As in Winamp, a click counts when the button is let go, over what it was
/// pressed on: there is time to change one's mind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    // The title bar.
    Menu,
    Minimize,
    Mini,
    Close,
    // Letters of the strip on the left: O, A, D and V. The `I` between them
    // does nothing yet.
    Options,
    OnTop,
    DoubleSize,
    VisualizerMenu,
    Previous,
    Play,
    Pause,
    Stop,
    Next,
    Eject,
    Shuffle,
    Repeat,
    Equalizer,
    Playlist,
    Visualizer,
    Time,
    About,
}

use Spot::*;

impl Spot {
    const ALL: [Spot; 21] = [
        Menu,
        Minimize,
        Mini,
        Close,
        Options,
        OnTop,
        DoubleSize,
        VisualizerMenu,
        Previous,
        Play,
        Pause,
        Stop,
        Next,
        Eject,
        Shuffle,
        Repeat,
        Equalizer,
        Playlist,
        Visualizer,
        Time,
        About,
    ];

    /// Left, top, width and height, in skin pixels. The mini mode does
    /// without some.
    fn place(self, mini: bool) -> Option<Part> {
        Some(match self {
            Menu => (6, 3, 9, 9),
            Minimize => (244, 3, 9, 9),
            Mini => (254, 3, 9, 9),
            Close => (264, 3, 9, 9),
            // The signs of these buttons are a part of the strip.
            Previous if mini => (168, 2, 8, 10),
            Play if mini => (176, 2, 10, 10),
            Pause if mini => (186, 2, 9, 10),
            Stop if mini => (195, 2, 10, 10),
            Next if mini => (205, 2, 9, 10),
            Eject if mini => (214, 2, 11, 10),
            Visualizer if mini => (78, 3, 40, 9),
            Time if mini => (125, 3, 33, 9),
            _ if mini => return None,
            Options => (10, 25, 8, 8),
            OnTop => (10, 33, 8, 7),
            DoubleSize => (10, 47, 8, 8),
            VisualizerMenu => (10, 55, 8, 7),
            Previous => (16, 88, 23, 18),
            Play => (39, 88, 23, 18),
            Pause => (62, 88, 23, 18),
            Stop => (85, 88, 23, 18),
            Next => (108, 88, 22, 18),
            Eject => (136, 89, 22, 16),
            Shuffle => (164, 89, 47, 15),
            Repeat => (211, 89, 28, 15),
            Equalizer => (219, 58, 23, 12),
            Playlist => (242, 58, 23, 12),
            Visualizer => (24, 43, 76, 16),
            Time => (36, 26, 63, 13),
            About => (253, 91, 13, 15),
        })
    }

    /// What there is in this mode, and where, in skin pixels.
    pub fn shown(mini: bool) -> impl Iterator<Item = (Spot, Rect)> {
        Self::ALL.into_iter().filter_map(move |spot| {
            let (x, y, w, h) = spot.place(mini)?;
            let corner = Pos2::new(x as f32, y as f32);
            let rect = Rect::from_min_size(corner, Vec2::new(w as f32, h as f32));
            Some((spot, rect))
        })
    }

    /// Part of the title bar, which a window with borders of the system
    /// doesn't have.
    pub fn is_in_title_bar(self) -> bool {
        matches!(self, Menu | Minimize | Mini | Close)
    }

    pub fn opens_menu(self) -> bool {
        matches!(self, Menu | Options | VisualizerMenu)
    }

    /// How the skin draws it, pressed or not and with what it switches on or
    /// off; `None` when the background shows it already.
    pub fn sprite(self, mini: bool, pressed: bool, on: bool) -> Option<(SkinComponent, Part)> {
        use SkinComponent::{CButtons, Shufrep, TitleBar};
        let (_, y, w, h) = self.place(mini)?;
        let down = |by: u32| if pressed { by } else { 0 };
        // Four rows: off, off and pressed, on, on and pressed.
        let row = if on { 30 } else { 0 } + down(15);
        let (sheet, x, y) = match self {
            Menu => (TitleBar, 0, down(9)),
            Minimize => (TitleBar, 9, down(9)),
            Close => (TitleBar, 18, down(9)),
            Mini => (TitleBar, down(9), if mini { 27 } else { 18 }),
            _ if mini => return None,
            // A strip for each letter, in which it is lit.
            Options | OnTop | DoubleSize | VisualizerMenu if !(pressed || on) => return None,
            Options => (TitleBar, 304, y + 22),
            OnTop => (TitleBar, 312, y + 22),
            DoubleSize => (TitleBar, 328, y + 22),
            VisualizerMenu => (TitleBar, 336, y + 22),
            Previous => (CButtons, 0, down(18)),
            Play => (CButtons, 23, down(18)),
            Pause => (CButtons, 46, down(18)),
            Stop => (CButtons, 69, down(18)),
            Next => (CButtons, 92, down(18)),
            Eject => (CButtons, 114, down(16)),
            Repeat => (Shufrep, 0, row),
            Shuffle => (Shufrep, 28, row),
            Equalizer => (Shufrep, down(46), if on { 73 } else { 61 }),
            Playlist => (Shufrep, 23 + down(46), if on { 73 } else { 61 }),
            Visualizer | Time | About => return None,
        };
        Some((sheet, (x, y, w, h)))
    }

    /// Hover hint (see `wsz_ui::tip`).
    pub fn tip(self, mini: bool) -> &'static str {
        match self {
            Menu | Options => "Main menu",
            Minimize => "Minimize",
            Mini if mini => "Leave the mini mode",
            Mini => "Mini mode",
            Close => "Close",
            OnTop => "Always on top",
            DoubleSize => "Double size",
            VisualizerMenu => "Visualizer",
            Previous => "Previous track",
            Play => "Play",
            Pause => "Pause",
            Stop => "Stop",
            Next => "Next track",
            Eject => "Open files (replaces the playlist)",
            Shuffle => "Shuffle",
            Repeat => "Repeat: off / all / one",
            Equalizer => "Show / hide the equalizer",
            Playlist => "Show / hide the playlist",
            Visualizer => {
                "Click: change visualization\nShift+click: open the equalizer at this frequency"
            }
            Time => "Click: elapsed / remaining time",
            About => "About OneAmp",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spots_have_a_place_of_their_own() {
        for (mini, height) in [(false, 116.0), (true, 14.0)] {
            let window = Rect::from_min_size(Pos2::ZERO, Vec2::new(275.0, height));
            let shown: Vec<_> = Spot::shown(mini).collect();
            for (i, (a, place)) in shown.iter().enumerate() {
                assert!(window.contains_rect(*place), "{a:?}");
                for (b, other) in &shown[i + 1..] {
                    assert!(!place.intersect(*other).is_positive(), "{a:?} and {b:?}");
                }
            }
        }
    }

    /// `titlebar.bmp` is 344 pixels wide and 87 high, `cbuttons.bmp` 136 by
    /// 36, `shufrep.bmp` 92 by 85.
    #[test]
    fn sprites_are_on_their_sheets() {
        for spot in Spot::ALL {
            for bits in 0..8 {
                let sprite = spot.sprite(bits & 1 > 0, bits & 2 > 0, bits & 4 > 0);
                let Some((sheet, (x, y, w, h))) = sprite else {
                    continue;
                };
                let (width, height) = match sheet {
                    SkinComponent::TitleBar => (344, 87),
                    SkinComponent::CButtons => (136, 36),
                    _ => (92, 85),
                };
                assert!(x + w <= width && y + h <= height, "{spot:?}");
            }
        }
    }
}
