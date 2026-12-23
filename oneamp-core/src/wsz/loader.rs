use super::bitmap::BitmapAtlas;
use super::cursor::{CursorKind, kind_from_filename, parse_ani_first_frame, parse_cur};
use super::pledit::parse_pledit;
use super::region::parse_region_file;
use super::skin::{SkinComponent, SkinMetadata, WszSkin};
use super::viscolor::parse_viscolor;
use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek};
use std::path::Path;
use zip::ZipArchive;

/// Bounds against a hostile `.wsz` (skins are downloaded from the web, so
/// treat the archive as untrusted input). A genuine Winamp skin has a
/// couple dozen small BMPs/text files; these caps are generous multiples
/// of that while still ruling out a zip-bomb-style blowup.
const MAX_ZIP_ENTRIES: usize = 4096;
const MAX_ENTRY_DECOMPRESSED_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB / file
const MAX_TOTAL_DECOMPRESSED_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB / archive

/// Read `file` fully, bounded by both a per-entry cap and a running
/// archive-wide total — independent of whatever uncompressed size the ZIP's
/// central directory *claims*, since that header is attacker-controlled.
/// Reads one byte past the per-entry cap to detect an overrun without
/// buffering the whole bomb first.
fn read_bounded<R: Read>(file: &mut R, total_decompressed: &mut u64) -> Result<Vec<u8>> {
    let remaining_total = MAX_TOTAL_DECOMPRESSED_BYTES.saturating_sub(*total_decompressed);
    let cap = MAX_ENTRY_DECOMPRESSED_BYTES.min(remaining_total);
    let mut buffer = Vec::new();
    let read = file.take(cap + 1).read_to_end(&mut buffer)?;
    if read as u64 > cap {
        bail!(
            "entry exceeds the {}-byte decompressed size limit (archive total cap {} MiB)",
            cap,
            MAX_TOTAL_DECOMPRESSED_BYTES / (1024 * 1024)
        );
    }
    *total_decompressed += read as u64;
    Ok(buffer)
}

pub struct WszLoader;

impl WszLoader {
    pub fn load_from_file<P: AsRef<Path>>(path: P) -> Result<WszSkin> {
        let file = File::open(path.as_ref()).context("Failed to open WSZ file")?;
        Self::load_from_reader(BufReader::new(file))
    }

    pub fn load_from_bytes(data: &[u8]) -> Result<WszSkin> {
        Self::load_from_reader(Cursor::new(data))
    }

    fn load_from_reader<R: Read + Seek>(reader: R) -> Result<WszSkin> {
        let mut skin = Self::read(reader)?;
        // Without it this is no skin, but some other archive.
        if !skin.has_component(SkinComponent::Main) {
            bail!("Invalid skin: missing main.bmp");
        }
        // As in Winamp the balance looks like the volume then.
        if !skin.has_component(SkinComponent::Balance)
            && let Some(volume) = skin.bitmaps.get(&SkinComponent::Volume)
        {
            let volume = volume.clone();
            skin.bitmaps.insert(SkinComponent::Balance, volume);
        }
        for sheet in SkinComponent::REQUIRED {
            if !skin.has_component(sheet)
                && let Some(base) = WszSkin::base().get_bitmap(sheet)
            {
                skin.bitmaps.insert(sheet, base.clone());
            }
        }
        Self::apply_region_masks(&mut skin);
        Ok(skin)
    }

    /// Winamp's own skin.
    pub(super) fn base() -> WszSkin {
        let archive = include_bytes!("../../../skins/base-2.91.wsz");
        let skin = Self::read(Cursor::new(archive)).map(|mut skin| {
            Self::apply_region_masks(&mut skin);
            skin
        });
        skin.expect("a test loads it")
    }

    /// What there is in the archive. A file that can't be read is as good as
    /// missing.
    fn read<R: Read + Seek>(reader: R) -> Result<WszSkin> {
        let mut archive = ZipArchive::new(reader).context("Failed to read ZIP archive")?;
        if archive.len() > MAX_ZIP_ENTRIES {
            bail!(
                "WSZ archive has {} entries, exceeding the {} limit",
                archive.len(),
                MAX_ZIP_ENTRIES
            );
        }
        let mut skin = WszSkin::new();
        let mut total = 0;
        for i in 0..archive.len() {
            let mut path = format!("entry {i}");
            let read = archive
                .by_index(i)
                .map_err(Into::into)
                .and_then(|mut file| {
                    path = file.name().context("unreadable name")?.to_lowercase();
                    // Many skins are zipped with their folder.
                    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
                    let Some(part) = Part::of(name) else {
                        return Ok(());
                    };
                    part.add_to(&mut skin, &read_bounded(&mut file, &mut total)?)
                });
            if let Err(e) = read {
                eprintln!("Skin without {path}: {e:#}");
            }
        }
        Ok(skin)
    }

    /// Apply each `region.txt` polygon section as an alpha mask on the
    /// matching atlas. This is what gives Winamp its chamfered corners —
    /// pixels outside the polygon become transparent so the OS desktop shows
    /// through. No-op for sections missing from `region.txt`.
    ///
    /// Sections per Winamp spec:
    /// - `[Normal]` → main.bmp (full atlas)
    /// - `[WindowShade]` → titlebar.bmp shade strip (y=0..14)
    /// - `[Equalizer]` → window of eqmain.bmp and eqmain_iso.bmp (y=0..116)
    fn apply_region_masks(skin: &mut WszSkin) {
        if let Some(region) = skin.region_by_name("Normal").cloned()
            && let Some(main) = skin.bitmaps.get_mut(&SkinComponent::Main)
        {
            main.apply_region_mask(&region);
        }
        if let Some(region) = skin.region_by_name("Equalizer").cloned() {
            for sheet in [SkinComponent::EqMain, SkinComponent::EqMainIso] {
                // eqmain.bmp is 275×~313 — only the top 116 rows are the
                // visible window, the rest holds sprite frames that must
                // remain opaque.
                if let Some(eq) = skin.bitmaps.get_mut(&sheet) {
                    eq.apply_region_mask_in_rect(&region, 0, 0, 275, 116);
                }
            }
        }
        if let Some(region) = skin.region_by_name("WindowShade").cloned()
            && let Some(tb) = skin.bitmaps.get_mut(&SkinComponent::TitleBar)
        {
            // The shade-mode window uses the active strip at (27, 29)
            // 275×14, but the spec defines the polygon in 0..275 × 0..14
            // local coordinates. Mask only that strip.
            tb.apply_region_mask_in_rect(&region, 27, 29, 275, 14);
        }
    }
}

/// What a file of the archive is for.
enum Part {
    Sheet(SkinComponent),
    /// The still picture of a cursor, or the first one of an animated one.
    Cursor(CursorKind),
    AnimatedCursor(CursorKind),
    Regions,
    VisColors,
    Playlist,
    Readme,
    Font,
}

impl Part {
    /// By the name of the file, in lower case. `None` for what no classic
    /// skin needs: there are pictures of the author's cat in some.
    fn of(name: &str) -> Option<Self> {
        let (stem, extension) = name.rsplit_once('.')?;
        match (stem, extension) {
            (_, "bmp" | "png") => SkinComponent::from_stem(stem).map(Self::Sheet),
            (_, "cur") => kind_from_filename(name).map(Self::Cursor),
            (_, "ani") => kind_from_filename(name).map(Self::AnimatedCursor),
            ("region", "txt") => Some(Self::Regions),
            ("viscolor", "txt") => Some(Self::VisColors),
            ("pledit", "txt") => Some(Self::Playlist),
            ("readme" | "read_me", "txt") => Some(Self::Readme),
            (_, "ttf" | "otf") => Some(Self::Font),
            _ => None,
        }
    }

    fn add_to(self, skin: &mut WszSkin, data: &[u8]) -> Result<()> {
        match self {
            Self::Sheet(sheet) => {
                let mut atlas = BitmapAtlas::from_bytes(data)?;
                atlas.apply_transparency();
                // text.bmp ships a non-magenta background in many classic
                // skins (32,66,129 in the base skin). Detect the dominant
                // colour and key it out as well, so that the title display
                // shows the lit pixels only.
                if sheet == SkinComponent::Text
                    && let Some(background) = atlas.dominant_opaque_color()
                {
                    atlas.apply_color_key(background);
                }
                skin.bitmaps.insert(sheet, atlas);
            }
            Self::Cursor(kind) => {
                skin.cursors.insert(kind, parse_cur(data)?);
            }
            Self::AnimatedCursor(kind) => {
                skin.cursors.insert(kind, parse_ani_first_frame(data)?);
            }
            Self::Regions => skin.regions = parse_region_file(&crate::text::decode(data))?,
            Self::VisColors => skin.vis_colors = parse_viscolor(&crate::text::decode(data)),
            Self::Playlist => skin.pledit = parse_pledit(&crate::text::decode(data))?,
            Self::Readme => skin.metadata = SkinMetadata::from_readme(&crate::text::decode(data)),
            // Most skins have one at most: for the playlist, says the
            // documentation of pledit.txt.
            Self::Font => {
                skin.font_data
                    .get_or_insert_with(|| std::sync::Arc::new(data.to_vec()));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::{FileOptions, ZipWriter};

    /// 24 bits, all of one colour.
    fn bmp(width: u32, height: u32, bgr: [u8; 3]) -> Vec<u8> {
        let stride = (width as usize * 3).next_multiple_of(4);
        let pixels = stride * height as usize;
        let mut data = b"BM".to_vec();
        for word in [54 + pixels as u32, 0, 54, 40, width, height] {
            data.extend(word.to_le_bytes());
        }
        data.extend([1, 0, 24, 0]);
        data.extend([0; 24]);
        for _ in 0..height {
            let mut row = bgr.repeat(width as usize);
            row.resize(stride, 0);
            data.extend(row);
        }
        data
    }

    fn wsz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options: FileOptions<'_, '_, ()> = FileOptions::default();
        for (name, data) in files {
            zip.start_file(*name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn pixel(skin: &WszSkin, sheet: SkinComponent) -> [u8; 3] {
        let data = &skin.get_bitmap(sheet).unwrap().data;
        [data[0], data[1], data[2]]
    }

    #[test]
    fn what_a_skin_lacks_is_that_of_the_base_skin() {
        let base = WszSkin::base();
        for sheet in SkinComponent::REQUIRED {
            assert!(base.has_component(sheet), "{sheet:?}");
        }
        assert!(base.cursors.contains_key(&CursorKind::Close));
        for (kind, image) in &base.cursors {
            let pixels = (image.width * image.height) as usize;
            assert!(pixels > 0 && image.rgba.len() == pixels * 4, "{kind:?}");
        }

        let main = bmp(275, 116, [1, 2, 3]);
        let skin = WszLoader::load_from_bytes(&wsz(&[
            ("main.bmp", &main),
            ("cbuttons.bmp", b"no picture"),
        ]))
        .unwrap();
        assert_eq!(pixel(&skin, SkinComponent::Main), [3, 2, 1]);
        for sheet in [SkinComponent::CButtons, SkinComponent::EqMain] {
            let (ours, theirs) = (skin.get_bitmap(sheet), base.get_bitmap(sheet));
            assert_eq!(ours.unwrap().data.len(), theirs.unwrap().data.len());
        }
        // The optional ones would hide what the skin has.
        assert!(!skin.has_component(SkinComponent::NumsEx));
        assert!(!skin.has_component(SkinComponent::EqMainIso));
        assert_eq!(skin.metadata.name, "Unknown Skin");
        assert!(skin.font_data.is_none());
    }

    #[test]
    fn the_files_may_be_in_a_folder_and_of_any_case() {
        let main = bmp(275, 116, [0, 0, 9]);
        let volume = bmp(68, 433, [0, 7, 0]);
        let skin = WszLoader::load_from_bytes(&wsz(&[
            ("My Skin/MAIN.BMP", &main),
            ("My Skin\\Volume.bmp", &volume),
            ("__MACOSX/My Skin/._MAIN.BMP", b"no picture"),
            (
                "My Skin/readme.txt",
                b"\n The Skin\nAuthor: Me\nVersion: 1.0",
            ),
            ("My Skin/Some.TTF", b"a font"),
        ]))
        .unwrap();
        assert_eq!(pixel(&skin, SkinComponent::Main), [9, 0, 0]);
        // It has no balance.bmp.
        for sheet in [SkinComponent::Volume, SkinComponent::Balance] {
            assert_eq!(pixel(&skin, sheet), [0, 7, 0]);
        }
        assert_eq!(skin.metadata.name, "The Skin");
        assert_eq!(skin.metadata.author.as_deref(), Some("Me"));
        assert_eq!(skin.metadata.version.as_deref(), Some("1.0"));
        assert_eq!(skin.font_data.as_ref().unwrap().as_slice(), b"a font");
    }

    #[test]
    fn an_archive_without_main_bmp_is_no_skin() {
        let sheet = bmp(136, 36, [0; 3]);
        assert!(WszLoader::load_from_bytes(&wsz(&[("cbuttons.bmp", &sheet)])).is_err());
        assert!(WszLoader::load_from_bytes(&wsz(&[])).is_err());
        assert!(WszLoader::load_from_bytes(b"no archive").is_err());
    }
}
