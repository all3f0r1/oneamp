//! The sliders of the main window: a thumb of the skin on its rail.

use egui::{Pos2, Rect, Vec2};

/// Volume left as it is, in percent: the one that keeps the sound exact.
const UNTOUCHED: f32 = 100.0;
/// Highest volume, in percent.
const LOUDEST: f32 = oneamp_core::MAX_VOLUME * 100.0;

pub struct Slider {
    /// Upper left corner and size of the rail, in skin pixels.
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Width of the thumb.
    thumb: u32,
    /// Where the thumb is, from 0 at the left end to 1 at the right one.
    value: f32,
    /// Where a dragged thumb may be put.
    snap: fn(f32) -> f32,
    /// While the mouse holds the thumb: where on it, in skin pixels, and
    /// the value it was taken at.
    held: Option<(f32, f32)>,
}

impl Slider {
    const fn new(at: (u32, u32), size: (u32, u32), thumb: u32, snap: fn(f32) -> f32) -> Self {
        Self {
            x: at.0,
            y: at.1,
            width: size.0,
            height: size.1,
            thumb,
            value: 0.0,
            snap,
            held: None,
        }
    }

    /// The seek bar.
    pub fn position() -> Self {
        Self::new((16, 72), (248, 10), 29, |value| value)
    }

    /// The one of the mini mode.
    pub fn mini_position() -> Self {
        Self::new((226, 4), (17, 7), 3, |value| value)
    }

    pub fn volume() -> Self {
        Self::new((107, 57), (68, 13), 14, |value| {
            let percent = (value * LOUDEST).round();
            let near = (percent - UNTOUCHED).abs() <= 2.0;
            (if near { UNTOUCHED } else { percent }) / LOUDEST
        })
    }

    pub fn balance() -> Self {
        Self::new((177, 57), (38, 13), 14, |value| {
            let percent = (value * 200.0 - 100.0).round();
            let near = percent.abs() < 10.0;
            ((if near { 0.0 } else { percent }) + 100.0) / 200.0
        })
    }

    pub fn value(&self) -> f32 {
        self.value
    }

    pub fn is_held(&self) -> bool {
        self.held.is_some()
    }

    /// Follow what the thumb stands for. It stays where the mouse has it
    /// while it is held.
    pub fn follow(&mut self, value: f32) {
        if self.held.is_none() {
            self.value = value.clamp(0.0, 1.0);
        }
    }

    fn travel(&self) -> f32 {
        (self.width - self.thumb) as f32
    }

    /// Left edge of the thumb, in skin pixels.
    pub fn thumb_x(&self) -> u32 {
        self.x + (self.value * self.travel()).round() as u32
    }

    /// The rail, in skin pixels.
    pub fn rect(&self) -> Rect {
        Rect::from_min_size(
            Pos2::new(self.x as f32, self.y as f32),
            Vec2::new(self.width as f32, self.height as f32),
        )
    }

    /// Whether the rail is at this place of the window, in skin pixels.
    pub fn contains(&self, at: Pos2) -> bool {
        self.rect().contains(at)
    }

    /// Take the thumb, if the mouse is on the slider: as it lies under the
    /// mouse, or by its middle when the mouse is next to it.
    pub fn take(&mut self, at: Pos2) {
        if !self.contains(at) {
            return;
        }
        let on_thumb = at.x - self.thumb_x() as f32;
        let grip = if (0.0..=self.thumb as f32).contains(&on_thumb) {
            at.x - self.x as f32 - self.value * self.travel()
        } else {
            self.thumb as f32 / 2.0
        };
        self.held = Some((grip, self.value));
    }

    /// Follow the mouse; the new value when the held thumb moves.
    pub fn drag(&mut self, at: Pos2) -> Option<f32> {
        let (grip, _) = self.held?;
        let along = (at.x - self.x as f32 - grip) / self.travel();
        let value = (self.snap)(along.clamp(0.0, 1.0));
        // Closer than any skin pixel: the rounding of the line above.
        if (value - self.value).abs() < 1e-4 {
            return None;
        }
        self.value = value;
        Some(value)
    }

    /// Let go of the thumb; its value when it isn't where it was taken.
    pub fn release(&mut self) -> Option<f32> {
        let (_, before) = self.held.take()?;
        (self.value != before).then_some(self.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(slider: &Slider, x: f32) -> Pos2 {
        Pos2::new(slider.x as f32 + x, slider.y as f32 + 2.0)
    }

    #[test]
    fn a_click_on_the_thumb_moves_nothing() {
        for x in [0.0, 5.0, 28.0] {
            let mut s = Slider::position();
            s.follow(0.3333);
            let thumb = (s.thumb_x() - s.x) as f32;
            s.take(at(&s, thumb + x));
            assert!(s.is_held());
            assert_eq!(s.drag(at(&s, thumb + x)), None);
            // What is playing doesn't pull the thumb away.
            s.follow(0.9);
            assert_eq!(s.release(), None);
            assert_eq!(s.value(), 0.3333);
        }
    }

    #[test]
    fn the_thumb_stays_under_the_mouse() {
        let mut s = Slider::position();
        s.take(at(&s, 10.0));
        // 219 pixels to travel; taken 10 pixels in.
        assert_eq!(s.drag(at(&s, 10.0 + 109.5)), Some(0.5));
        assert_eq!(s.drag(at(&s, 1000.0)), Some(1.0));
        assert_eq!(s.release(), Some(1.0));

        // Next to the thumb, its middle comes to the mouse.
        s.take(at(&s, 14.5));
        assert_eq!(s.drag(at(&s, 14.5)), Some(0.0));
        assert_eq!(s.release(), Some(0.0));

        // Out of the rail, nothing happens.
        s.take(at(&s, -2.0));
        assert!(!s.is_held());
    }

    #[test]
    fn the_untouched_volume_and_the_centre_are_easy_to_hit() {
        let mut s = Slider::volume();
        s.take(at(&s, 7.0));
        let mut levels = Vec::new();
        for x in 0..=108 {
            s.drag(at(&s, 7.0 + x as f32 / 2.0));
            levels.push(s.value() * oneamp_core::MAX_VOLUME);
        }
        assert_eq!((levels[0], levels[108]), (0.0, 1.5));
        // Exactly 1.0, not nearly: it is what leaves the sound alone.
        assert_eq!(levels.iter().filter(|level| **level == 1.0).count(), 3);

        let mut s = Slider::balance();
        s.follow(0.5);
        s.take(at(&s, 19.0));
        let mut balance = |x: f32| {
            s.drag(at(&s, x));
            s.value() * 2.0 - 1.0
        };
        assert_eq!(
            [balance(20.0), balance(22.0), balance(0.0)],
            [0.0, 0.25, -1.0]
        );
    }
}
