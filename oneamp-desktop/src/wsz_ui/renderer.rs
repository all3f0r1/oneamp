use super::texture_cache::TextureCache;
use egui::{Color32, Image, Pos2, Rect, Sense, Ui, Vec2};
use oneamp_core::wsz::{bitmap::BitmapRegion, skin::SkinComponent, skin::WszSkin};
use std::sync::Arc;

/// A rectangle of a sheet: x, y, width, height.
pub type Part = (u32, u32, u32, u32);

pub struct WszRenderer {
    texture_cache: TextureCache,
    skin: Arc<WszSkin>,
    scale: f32,
}

impl WszRenderer {
    pub fn new(skin: Arc<WszSkin>, scale: f32) -> Self {
        Self {
            texture_cache: TextureCache::new(),
            skin,
            scale,
        }
    }

    pub fn set_skin(&mut self, skin: Arc<WszSkin>) {
        *self = Self::new(skin, self.scale);
    }

    pub fn get_scale(&self) -> f32 {
        self.scale
    }

    pub fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
    }

    pub fn render_component(
        &mut self,
        ui: &mut Ui,
        component: &SkinComponent,
        pos: Pos2,
    ) -> Option<Rect> {
        let atlas = self.skin.get_bitmap(component)?;
        let key = format!("{:?}", component);
        let texture = self.texture_cache.get_or_create(ui.ctx(), &key, atlas);

        let size = Vec2::new(
            atlas.width as f32 * self.scale,
            atlas.height as f32 * self.scale,
        );

        let rect = Rect::from_min_size(pos, size);

        let image = Image::from_texture(texture)
            .fit_to_exact_size(size)
            .sense(Sense::hover());

        ui.put(rect, image);

        Some(rect)
    }

    pub fn render_region(
        &mut self,
        ui: &mut Ui,
        region: &BitmapRegion,
        pos: Pos2,
        key_suffix: &str,
    ) -> Rect {
        // Full source rect in the key: e.g. EQ fills share x across the
        // positive (y=229) and negative (y=164) rows.
        let key = format!(
            "region_{}_{}_{}_{}x{}",
            key_suffix, region.x, region.y, region.width, region.height
        );
        let texture = self.texture_cache.get_or_create_region(
            ui.ctx(),
            &key,
            &region.data,
            region.width,
            region.height,
        );

        let size = Vec2::new(
            region.width as f32 * self.scale,
            region.height as f32 * self.scale,
        );

        let rect = Rect::from_min_size(pos, size);

        let image = Image::from_texture(texture)
            .fit_to_exact_size(size)
            .sense(Sense::hover());

        ui.put(rect, image);

        rect
    }

    /// The whole bitmap of `component` as a texture, with its size in
    /// pixels, to draw parts of it.
    pub fn sheet(
        &mut self,
        ctx: &egui::Context,
        component: &SkinComponent,
    ) -> Option<(egui::TextureId, Vec2)> {
        let atlas = self.skin.get_bitmap(component)?;
        let key = format!("{component:?}");
        let texture = self.texture_cache.get_or_create(ctx, &key, atlas);
        Some((
            texture.id(),
            Vec2::new(atlas.width as f32, atlas.height as f32),
        ))
    }

    /// Draw parts of a sheet, each at its place in the window at `offset`.
    /// What the sheet lacks of them is left out: some skins have no thumbs,
    /// or a line less than others.
    pub fn draw(
        &mut self,
        ui: &Ui,
        offset: Pos2,
        sheet: &SkinComponent,
        parts: &[(Part, (u32, u32))],
    ) {
        let Some((texture, size)) = self.sheet(ui.ctx(), sheet) else {
            return;
        };
        for &((x, y, w, h), (to_x, to_y)) in parts {
            let part =
                Rect::from_min_size(Pos2::new(x as f32, y as f32), Vec2::new(w as f32, h as f32))
                    .intersect(Rect::from_min_size(Pos2::ZERO, size));
            if !part.is_positive() {
                continue;
            }
            let to = Rect::from_min_size(
                self.skin_to_screen(to_x, to_y, offset),
                part.size() * self.scale,
            );
            let uv = Rect::from_min_max(
                (part.min.to_vec2() / size).to_pos2(),
                (part.max.to_vec2() / size).to_pos2(),
            );
            ui.painter().image(texture, to, uv, Color32::WHITE);
        }
    }

    pub fn skin_to_screen(&self, skin_x: u32, skin_y: u32, offset: Pos2) -> Pos2 {
        Pos2::new(
            offset.x + skin_x as f32 * self.scale,
            offset.y + skin_y as f32 * self.scale,
        )
    }

    pub fn get_skin(&self) -> &WszSkin {
        &self.skin
    }
}
