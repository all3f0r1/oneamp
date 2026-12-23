use super::bitmap::BitmapAtlas;
use super::cursor::{CursorImage, CursorKind};
use super::pledit::{DEFAULT_PLEDIT_COLORS, PleditTheme};
use super::region::Region;
use super::viscolor::{DEFAULT_VIS_COLORS, VisColors};
use std::collections::HashMap;
use std::sync::LazyLock;

/// A sheet of sprites, named after its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkinComponent {
    Main,
    CButtons,
    MonoSter,
    Numbers,
    /// `nums_ex.bmp` — Winamp 2.9+: `numbers.bmp` with a minus sign, for the
    /// time that is left.
    NumsEx,
    PlayPaus,
    PosBar,
    TitleBar,
    Volume,
    Balance,
    Shufrep,
    Text,
    Pledit,
    EqMain,
    /// `eqmain_iso.bmp` — Winamp 5.5+: `eqmain.bmp` for the bands of ISO,
    /// whose frequencies it has under the sliders.
    EqMainIso,
}

impl SkinComponent {
    /// Those without which something can't be drawn.
    pub const REQUIRED: [Self; 13] = [
        Self::Main,
        Self::CButtons,
        Self::MonoSter,
        Self::Numbers,
        Self::PlayPaus,
        Self::PosBar,
        Self::TitleBar,
        Self::Volume,
        Self::Balance,
        Self::Shufrep,
        Self::Text,
        Self::Pledit,
        Self::EqMain,
    ];

    /// By the name of its file, in lower case and without the extension.
    pub fn from_stem(stem: &str) -> Option<Self> {
        Some(match stem {
            "main" => Self::Main,
            "cbuttons" => Self::CButtons,
            "monoster" => Self::MonoSter,
            "numbers" => Self::Numbers,
            "nums_ex" => Self::NumsEx,
            "playpaus" => Self::PlayPaus,
            "posbar" => Self::PosBar,
            "titlebar" => Self::TitleBar,
            "volume" => Self::Volume,
            "balance" => Self::Balance,
            "shufrep" => Self::Shufrep,
            "text" => Self::Text,
            "pledit" => Self::Pledit,
            "eqmain" => Self::EqMain,
            "eqmain_iso" => Self::EqMainIso,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SkinMetadata {
    pub name: String,
    pub author: Option<String>,
    pub version: Option<String>,
}

impl Default for SkinMetadata {
    fn default() -> Self {
        Self {
            name: "Unknown Skin".to_string(),
            author: None,
            version: None,
        }
    }
}

impl SkinMetadata {
    /// Skins say who made them in a text for people: the first line is mostly
    /// the name.
    pub(super) fn from_readme(readme: &str) -> Self {
        let mut found = Self::default();
        let mut named = false;
        for line in readme.lines().take(10).map(str::trim) {
            if !named && !line.is_empty() && !line.starts_with('#') {
                found.name = line.to_owned();
                named = true;
            }
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let field = match key.trim().to_lowercase().as_str() {
                "author" => &mut found.author,
                "version" => &mut found.version,
                _ => continue,
            };
            *field = Some(value.trim().to_owned());
        }
        found
    }
}

#[derive(Debug, Clone)]
pub struct WszSkin {
    pub metadata: SkinMetadata,
    pub bitmaps: HashMap<SkinComponent, BitmapAtlas>,
    pub regions: Vec<Region>,
    pub vis_colors: VisColors,
    pub pledit: PleditTheme,
    /// Raw bytes of a TTF/OTF font shipped inside the WSZ archive. Per the
    /// `pledit.txt` spec, Winamp loads this for the playlist editor and
    /// minibrowser instead of the named OS font. `None` means the skin
    /// didn't ship one; the renderer should fall back to its default
    /// family. Wrapped in `Arc` so registering it with egui's
    /// `FontDefinitions` is a refcount bump rather than a clone.
    pub font_data: Option<std::sync::Arc<Vec<u8>>>,
    /// Decoded `.cur` cursor sprites keyed by their Winamp slot. Empty
    /// when the skin ships no cursors; the renderer should fall back to
    /// the OS arrow in that case.
    pub cursors: HashMap<CursorKind, CursorImage>,
}

impl WszSkin {
    pub fn new() -> Self {
        Self {
            metadata: SkinMetadata::default(),
            bitmaps: HashMap::new(),
            regions: Vec::new(),
            vis_colors: DEFAULT_VIS_COLORS,
            pledit: PleditTheme {
                colors: DEFAULT_PLEDIT_COLORS,
                font: None,
            },
            font_data: None,
            cursors: HashMap::new(),
        }
    }

    /// Case-insensitive lookup for a named region. Returns the first non-empty
    /// region matching `name` — empty regions are treated as "no mask".
    pub fn region_by_name(&self, name: &str) -> Option<&Region> {
        self.regions
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name) && !r.is_empty())
    }

    /// Winamp's own skin: the one to begin with, and the one that has what
    /// another lacks.
    pub fn base() -> &'static Self {
        static BASE: LazyLock<WszSkin> = LazyLock::new(super::loader::WszLoader::base);
        &BASE
    }

    pub fn get_bitmap(&self, component: SkinComponent) -> Option<&BitmapAtlas> {
        self.bitmaps.get(&component)
    }

    pub fn has_component(&self, component: SkinComponent) -> bool {
        self.bitmaps.contains_key(&component)
    }
}

impl Default for WszSkin {
    fn default() -> Self {
        Self::new()
    }
}
