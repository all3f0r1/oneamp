//! Text in the letters of the skin (`text.bmp`), as Winamp draws it.
//!
//! The sheet only has the capitals and signs of [`SHEET`]. Accents are
//! dropped, and text in another alphabet is drawn in egui's font instead.

use super::super::renderer::WszRenderer;
use egui::{Color32, FontId, Galley, Mesh, Pos2, Rect, Ui, Vec2, pos2, vec2};
use oneamp_core::wsz::bitmap::BitmapAtlas;
use oneamp_core::wsz::skin::SkinComponent;
use std::sync::Arc;

/// Skin pixels.
const GLYPH_W: u32 = 5;
pub const GLYPH_H: u32 = 6;

/// What the cells of the sheet hold, row by row.
const SHEET: [&str; 3] = [
    "ABCDEFGHIJKLMNOPQRSTUVWXYZ\"@",
    "0123456789….:()-'!_+\\/[]^&%,=$#",
    "ÅÖÄ?*",
];

/// Drawn as others, for want of a cell of their own.
const ALIKE: [(&str, &str); 31] = [
    ("A", "ÀÁÂÃĀĂĄ"),
    ("AE", "Æ"),
    ("C", "ÇĆĈĊČ"),
    ("D", "ÐĎĐ"),
    ("E", "ÈÉÊËĒĔĖĘĚ"),
    ("G", "ĜĞĠĢ"),
    ("H", "ĤĦ"),
    ("I", "ÌÍÎÏĨĪĬĮİ"),
    ("J", "Ĵ"),
    ("K", "Ķ"),
    ("L", "ĹĻĽĿŁ"),
    ("N", "ÑŃŅŇ"),
    ("O", "ÒÓÔÕØŌŎŐ"),
    ("OE", "Œ"),
    ("R", "ŔŖŘ"),
    ("S", "ŚŜŞŠȘ"),
    ("SS", "ẞ"),
    ("T", "ŢŤŦȚ"),
    ("TH", "Þ"),
    ("U", "ÙÚÛÜŨŪŬŮŰŲ"),
    ("W", "Ŵ"),
    ("Y", "ÝŶŸ"),
    ("Z", "ŹŻŽ"),
    ("'", "‘’‚´`"),
    ("\"", "“”„«»"),
    ("-", "–—‐‑−~|"),
    ("[", "<{"),
    ("]", ">}"),
    (":", ";"),
    (".", "·•"),
    ("!", "¡"),
];

/// Column and row on the sheet; `None` leaves a blank.
type Cell = Option<(u32, u32)>;

/// `None` when the sheet lacks some of the letters.
fn cells(text: &str) -> Option<Vec<Cell>> {
    let cell = |c: char| {
        SHEET.iter().zip(0..).find_map(|(letters, row)| {
            let (_, col) = letters.chars().zip(0..).find(|(l, _)| *l == c)?;
            Some((col, row))
        })
    };
    let mut cells = Vec::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_uppercase) {
        // An accent of its own, after the letter that has it.
        if matches!(c, '\u{300}'..='\u{36f}') {
            continue;
        }
        if c.is_whitespace() {
            cells.push(None);
            continue;
        }
        match ALIKE.iter().find(|(_, letters)| letters.contains(c)) {
            Some((alike, _)) => cells.extend(alike.chars().map(cell)),
            None => cells.push(Some(cell(c)?)),
        }
    }
    Some(cells)
}

/// The colour of the letters, for the text that isn't drawn with them.
fn ink(sheet: &BitmapAtlas) -> Color32 {
    let pixel = |x: u32, y: u32| {
        let at = ((y * sheet.width + x) * 4) as usize;
        let rgb = sheet.data.get(at..at + 3).unwrap_or(&[0, 0, 0]);
        [rgb[0], rgb[1], rgb[2]]
    };
    // Nothing is drawn past the `@`.
    let paper = pixel(29 * GLYPH_W, 0);
    let distance = |c: &[u8; 3]| -> u32 {
        let pairs = c.iter().zip(paper);
        pairs.map(|(a, b)| u32::from(a.abs_diff(b))).sum()
    };
    let letter = (0..GLYPH_H).flat_map(|y| (0..GLYPH_W).map(move |x| (x, y)));
    let [r, g, b] = letter
        .map(|(x, y)| pixel(x, y))
        .max_by_key(distance)
        .unwrap_or_default();
    Color32::from_rgb(r, g, b)
}

/// A line of text ready to be drawn.
pub enum Line {
    Sheet(Vec<Cell>),
    Font(Arc<Galley>),
}

impl Line {
    pub fn new(renderer: &WszRenderer, ui: &Ui, text: &str) -> Self {
        let sheet = renderer.get_skin().get_bitmap(&SkinComponent::Text);
        let sheet = sheet.filter(|s| s.width >= 31 * GLYPH_W && s.height >= 2 * GLYPH_H);
        if sheet.is_some()
            && let Some(cells) = cells(text)
        {
            return Line::Sheet(cells);
        }
        let color = sheet.map_or(Color32::from_rgb(0, 255, 0), ink);
        let font = FontId::proportional(8.5 * renderer.get_scale());
        crate::fonts::need(ui.ctx(), &font, text);
        Line::Font(ui.painter().layout_no_wrap(text.to_string(), font, color))
    }

    /// In skin pixels.
    pub fn width(&self, scale: f32) -> f32 {
        match self {
            Line::Sheet(cells) => (cells.len() as u32 * GLYPH_W) as f32,
            Line::Font(galley) => galley.size().x / scale,
        }
    }

    /// Draw it with the upper left corner of its first letter at `pos`.
    pub fn draw(&self, renderer: &mut WszRenderer, ui: &Ui, pos: Pos2) {
        let scale = renderer.get_scale();
        match self {
            Line::Sheet(cells) => {
                let Some((texture, size)) = renderer.sheet(ui.ctx(), &SkinComponent::Text) else {
                    return;
                };
                let glyph = vec2(GLYPH_W as f32, GLYPH_H as f32);
                let mut mesh = Mesh::with_texture(texture);
                for (i, cell) in cells.iter().enumerate() {
                    // A sheet without the third row misses its letters.
                    let Some((col, row)) =
                        cell.filter(|(_, row)| ((row + 1) * GLYPH_H) as f32 <= size.y)
                    else {
                        continue;
                    };
                    let at = pos + vec2((i as u32 * GLYPH_W) as f32 * scale, 0.0);
                    // A hair inside the cell, not to catch the next one's edge.
                    let on_sheet = pos2((col * GLYPH_W) as f32, (row * GLYPH_H) as f32);
                    let uv = Rect::from_min_size(on_sheet, glyph).shrink(0.01);
                    let uv = Rect::from_min_max(
                        (uv.min.to_vec2() / size).to_pos2(),
                        (uv.max.to_vec2() / size).to_pos2(),
                    );
                    mesh.add_rect_with_uv(
                        Rect::from_min_size(at, glyph * scale),
                        uv,
                        Color32::WHITE,
                    );
                }
                ui.painter().add(mesh);
            }
            Line::Font(galley) => {
                // Centred on where the skin's letters would be.
                let below = (GLYPH_H as f32 * scale - galley.size().y) / 2.0;
                let at = pos + Vec2::new(0.0, below);
                ui.painter().galley(at, galley.clone(), Color32::WHITE);
            }
        }
    }
}

/// Draw `text` from `pos` on.
pub fn draw(renderer: &mut WszRenderer, ui: &Ui, text: &str, pos: Pos2) {
    Line::new(renderer, ui, text).draw(renderer, ui, pos);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_where_the_sheet_has_them() {
        let one = |text| cells(text).unwrap()[..].to_vec();
        assert_eq!(one("aZ"), [Some((0, 0)), Some((25, 0))]);
        assert_eq!(one("09…."), [(0, 1), (9, 1), (10, 1), (11, 1)].map(Some));
        assert_eq!(one("# "), [Some((30, 1)), None]);
        assert_eq!(one("ä?*"), [(2, 2), (3, 2), (4, 2)].map(Some));
    }

    #[test]
    fn accents_are_dropped_and_other_alphabets_refused() {
        assert_eq!(cells("Été"), cells("ETE"));
        assert_eq!(cells("e\u{301}"), cells("E"));
        assert_eq!(cells("Straße, cœur"), cells("STRASSE, COEUR"));
        assert_eq!(cells("Привет"), None);
        // Every replacement is on the sheet.
        for (alike, letters) in ALIKE {
            assert!(!cells(letters).unwrap().contains(&None), "{alike}");
        }
    }
}
