//! The fonts text is written with: the skin's, egui's own, and those of the
//! system for the letters neither has (Japanese, Thai, Hebrew…).

use egui::{Context, FontData, FontDefinitions, FontFamily, FontId, Id};
use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, OnceLock};
use ttf_parser::Face;

/// More would be a list of titles from all over the world.
const MAX_FOUND: usize = 4;

/// The font that came with the skin, for the playlist and the menus.
/// egui's, when the skin has none.
pub fn skin_font(size: f32) -> FontId {
    FontId::new(size, skin_family())
}

fn skin_family() -> FontFamily {
    static NAME: OnceLock<Arc<str>> = OnceLock::new();
    FontFamily::Name(NAME.get_or_init(|| "skin".into()).clone())
}

/// Letters that no font has, until [`Fonts::refresh`] takes them.
#[derive(Clone, Default)]
struct Missing(BTreeSet<char>);

/// Look for a font of the system that has the letters `font` lacks to write
/// `text`. They show as squares until there is one, a few frames later.
pub fn need(ctx: &Context, font: &FontId, text: &str) {
    if text.is_ascii() {
        return;
    }
    let missing: Vec<char> = ctx.fonts(|fonts| {
        let lacks = |c: &char| !c.is_control() && !fonts.has_glyph(font, *c);
        text.chars().filter(lacks).collect()
    });
    if !missing.is_empty() {
        ctx.data_mut(|d| {
            d.get_temp_mut_or_default::<Missing>(Id::NULL)
                .0
                .extend(missing);
        });
    }
}

pub struct Fonts {
    ctx: Context,
    skin: Option<Arc<FontData>>,
    /// Those found on the system so far.
    system: Vec<Arc<FontData>>,
    /// Letters looked for, found or not.
    searched: HashSet<char>,
    search: Option<Receiver<Vec<FontData>>>,
}

impl Fonts {
    /// Before the first frame: it may already write with [`skin_font`].
    pub fn new(ctx: Context, skin: Option<&[u8]>) -> Self {
        let mut fonts = Self {
            ctx,
            skin: None,
            system: Vec::new(),
            searched: HashSet::new(),
            search: None,
        };
        fonts.set_skin(skin);
        fonts
    }

    /// The font of another skin. One that can't be read is left out.
    pub fn set_skin(&mut self, font: Option<&[u8]>) {
        self.skin = font.and_then(|data| match Face::parse(data, 0) {
            Ok(_) => Some(Arc::new(FontData::from_owned(data.to_vec()))),
            Err(e) => {
                eprintln!("The skin's font can't be used: {e}");
                None
            }
        });
        self.ctx.set_fonts(self.definitions());
    }

    /// Once per frame: have looked for what [`need`] reported, and use what
    /// was found.
    pub fn refresh(&mut self) {
        if let Some(search) = &self.search {
            match search.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {}
                Ok(found) if found.is_empty() => {}
                Ok(found) => {
                    self.system.extend(found.into_iter().map(Arc::new));
                    self.ctx.set_fonts(self.definitions());
                }
            }
            self.search = None;
        }
        let missing = self
            .ctx
            .data_mut(|d| std::mem::take(&mut d.get_temp_mut_or_default::<Missing>(Id::NULL).0));
        let new = |c: &char| self.searched.insert(*c);
        let missing: Vec<char> = missing.into_iter().filter(new).collect();
        if missing.is_empty() {
            return;
        }
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        let search = move || {
            let _ = tx.send(search(missing));
            ctx.request_repaint();
        };
        let thread = std::thread::Builder::new().name("oneamp-fonts".into());
        if thread.spawn(search).is_ok() {
            self.search = Some(rx);
        }
    }

    fn definitions(&self) -> FontDefinitions {
        let mut defs = FontDefinitions::default();
        for (n, font) in self.system.iter().enumerate() {
            let name = format!("system {n}");
            defs.font_data.insert(name.clone(), font.clone());
            for family in defs.families.values_mut() {
                family.push(name.clone());
            }
        }
        let mut family = defs.families[&FontFamily::Proportional].clone();
        if let Some(font) = &self.skin {
            defs.font_data.insert("skin".into(), font.clone());
            family.insert(0, "skin".into());
        }
        defs.families.insert(skin_family(), family);
        defs
    }
}

/// Fonts of the system that have the `missing` letters between them, as far
/// as there are any.
fn search(mut missing: Vec<char>) -> Vec<FontData> {
    let mut found = Vec::new();
    while !missing.is_empty() && found.len() < MAX_FOUND {
        let font = candidates(&missing).into_iter().find_map(|(path, index)| {
            let data = std::fs::read(path).ok()?;
            let rest = lacking(&data, index, &missing)?;
            let index_and_data = FontData {
                index,
                ..FontData::from_owned(data)
            };
            (rest.len() < missing.len()).then_some((index_and_data, rest))
        });
        let Some((font, rest)) = font else { break };
        found.push(font);
        missing = rest;
    }
    found
}

/// Those of `letters` the font can't draw; `None` when it can't be read.
/// Pictures instead of outlines (emoji fonts) don't count, egui has no use
/// for them.
fn lacking(font: &[u8], index: u32, letters: &[char]) -> Option<Vec<char>> {
    let face = Face::parse(font, index).ok()?;
    let drawn = |c: char| {
        let glyph = face.glyph_index(c)?;
        face.glyph_bounding_box(glyph)
    };
    let lacks = |c: &char| drawn(*c).is_none();
    Some(letters.iter().copied().filter(lacks).collect())
}

/// Font files and faces to try for these letters, the best first.
/// Fontconfig knows them all, and the ones the user prefers.
#[cfg(target_os = "linux")]
fn candidates(letters: &[char]) -> Vec<(PathBuf, u32)> {
    let mut pattern = String::from(":charset=");
    for c in letters.iter().take(64) {
        pattern += &format!("{:x} ", u32::from(*c));
    }
    // The same characters are drawn differently in Chinese.
    if letters.iter().any(|c| matches!(c, '\u{3040}'..='\u{30ff}')) {
        pattern += ":lang=ja";
    }
    let found = std::process::Command::new("fc-match")
        .args(["-f", "%{index} %{file}", &pattern])
        .output();
    let found = found.map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
    let found = found.unwrap_or_default();
    // The upper half of the index names a variant of a variable font.
    let font = found.split_once(' ').and_then(|(index, file)| {
        let index: u32 = index.parse().ok()?;
        Some((PathBuf::from(file), index & 0xffff))
    });
    font.into_iter().collect()
}

/// Font files and faces to try, the ones with the most letters first.
#[cfg(not(target_os = "linux"))]
fn candidates(letters: &[char]) -> Vec<(PathBuf, u32)> {
    let hangul = letters.iter().any(|c| matches!(c, '\u{ac00}'..='\u{d7a3}'));
    #[cfg(target_os = "windows")]
    let (folder, korean, others) = (
        PathBuf::from(std::env::var_os("WINDIR").unwrap_or("C:\\Windows".into())).join("Fonts"),
        "malgun.ttf",
        [
            "YuGothM.ttc",
            "meiryo.ttc",
            "msgothic.ttc",
            "msyh.ttc",
            "msjh.ttc",
            "simsun.ttc",
            "segoeui.ttf",
            "LeelawUI.ttf",
            "Nirmala.ttc",
            "Nirmala.ttf",
            "seguisym.ttf",
        ],
    );
    #[cfg(not(target_os = "windows"))]
    let (folder, korean, others) = (
        PathBuf::from("/System/Library/Fonts"),
        "AppleSDGothicNeo.ttc",
        [
            "ヒラギノ角ゴシック W3.ttc",
            "Hiragino Sans GB.ttc",
            "PingFang.ttc",
            "Supplemental/Arial Unicode.ttf",
            "Apple Symbols.ttf",
        ],
    );
    let korean = hangul.then_some(korean);
    let names = korean.into_iter().chain(others);
    names.map(|name| (folder.join(name), 0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ctx: &Context, fonts: &mut Fonts, text: &str) {
        let _ = ctx.run(Default::default(), |ctx| {
            fonts.refresh();
            need(ctx, &skin_font(10.0), text);
        });
    }

    #[test]
    fn a_broken_font_in_a_skin_is_left_out() {
        let ctx = Context::default();
        let mut fonts = Fonts::new(ctx.clone(), Some(b"\0\x01\0\0\0fake-ttf"));
        assert!(fonts.skin.is_none());
        frame(&ctx, &mut fonts, "Text");
        let hack = FontDefinitions::default().font_data["Hack"].clone();
        fonts.set_skin(Some(&hack.font));
        assert!(fonts.skin.is_some());
        frame(&ctx, &mut fonts, "Text");
    }

    #[test]
    fn letters_no_font_has_are_looked_for_once() {
        let ctx = Context::default();
        let mut fonts = Fonts::new(ctx.clone(), None);
        // Nothing to look for: egui writes these itself.
        frame(&ctx, &mut fonts, "Déjà vu, Кино");
        frame(&ctx, &mut fonts, "");
        assert!(fonts.searched.is_empty());

        // The last one is no letter: no font can have it.
        let text = "東\u{e123}";
        frame(&ctx, &mut fonts, text);
        frame(&ctx, &mut fonts, text);
        assert_eq!(fonts.searched.len(), 2);
        let found = fonts.search.take().unwrap().recv().unwrap();
        // Whether this machine has a font for the first or not.
        let covered = |f: &FontData| lacking(&f.font, f.index, &['東']) == Some(vec![]);
        assert!(found.is_empty() || covered(&found[0]));
        frame(&ctx, &mut fonts, text);
        frame(&ctx, &mut fonts, text);
        assert!(fonts.search.is_none());
    }
}
