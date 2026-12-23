//! A menu with submenus: a window of its own, above the others, since those
//! of the player are too small for it.
//!
//! It closes with Escape, with a press in the player, or when it loses the
//! keyboard focus to another window. Check marks and the arrows of submenus
//! are drawn: the fonts of skins have no such signs.

use crate::wsz_ui::main_window::MainWindowAction;
use egui::{Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct MenuItem {
    label: String,
    /// What a click asks for, unless the item only has a submenu.
    action: Option<MainWindowAction>,
    /// For what can be on or off, or chosen.
    checked: Option<bool>,
    submenu: Vec<MenuItem>,
    /// Whether another group of items begins here, after a line.
    separated: bool,
}

impl MenuItem {
    /// Does nothing: a mere remark.
    pub fn label(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            action: None,
            checked: None,
            submenu: Vec::new(),
            separated: false,
        }
    }

    pub fn action(label: impl Into<String>, action: MainWindowAction) -> Self {
        Self {
            action: Some(action),
            ..Self::label(label)
        }
    }

    pub fn toggle(label: impl Into<String>, action: MainWindowAction, on: bool) -> Self {
        Self {
            checked: Some(on),
            ..Self::action(label, action)
        }
    }

    pub fn parent(label: impl Into<String>, submenu: Vec<MenuItem>) -> Self {
        Self {
            submenu,
            ..Self::label(label)
        }
    }

    /// With a line above it.
    pub fn with_separator(mut self) -> Self {
        self.separated = true;
        self
    }
}

pub struct Menu {
    /// Tells its window from others.
    id: &'static str,
    /// While it is open: its corner, in the window that opened it.
    at: Option<Pos2>,
    /// The row open at each level: the panel of level `i + 1` is the submenu
    /// of row `armed_path[i]`.
    armed_path: Vec<usize>,
    /// The menu had the keyboard focus. Some window managers never give it
    /// to a menu, which then stays open without it.
    had_focus: bool,
    closed: Option<Instant>,
}

impl Menu {
    /// A press in the player takes the focus from the menu, which may close
    /// before the press is known of here.
    const SAME_PRESS: Duration = Duration::from_millis(200);

    pub fn new(id: &'static str) -> Self {
        Self {
            id,
            at: None,
            armed_path: Vec::new(),
            had_focus: false,
            closed: None,
        }
    }

    /// Open it with its corner here, in points of the window that shows it.
    pub fn open(&mut self, at: Pos2) {
        *self = Self {
            at: Some(at),
            ..Self::new(self.id)
        };
    }

    pub fn is_open(&self) -> bool {
        self.at.is_some()
    }

    /// Close the menu, for a press in the player. True if there was one: a
    /// press on its button is meant to close it, not to open it again.
    pub fn dismiss(&mut self) -> bool {
        let just_closed = self.closed.is_some_and(|t| t.elapsed() < Self::SAME_PRESS);
        let open = self.is_open();
        self.close();
        open || just_closed
    }

    fn close(&mut self) {
        if self.is_open() {
            *self = Self {
                closed: Some(Instant::now()),
                ..Self::new(self.id)
            };
        }
    }

    /// Show the open menu, with `items`, and return what was picked.
    pub fn show(
        &mut self,
        parent: &egui::Context,
        scale: f32,
        items: &[MenuItem],
    ) -> Option<MainWindowAction> {
        let at = self.at?;
        let style = Style::new(scale);
        let (window, escape) = parent.input(|i| {
            (
                i.viewport().outer_rect.map_or(Pos2::ZERO, |r| r.min),
                i.key_pressed(egui::Key::Escape),
            )
        });
        let corner = window + at.to_vec2();
        let panels = layout_panels(
            items,
            &self.armed_path,
            |items| style.panel_width(parent, items),
            style.row,
            around(corner, screen_size(parent)),
        );
        // What the window of the menu has to cover, from the corner.
        let all = panels
            .iter()
            .fold(Rect::NOTHING, |all, p| all.union(p.rect));

        let armed_path = std::mem::take(&mut self.armed_path);
        let mut had_focus = self.had_focus;
        let (picked, next_armed, close) = parent.show_viewport_immediate(
            egui::ViewportId::from_hash_of(self.id),
            egui::ViewportBuilder::default()
                .with_title("OneAmp menu")
                .with_inner_size(all.size())
                .with_position(corner + all.min.to_vec2())
                .with_decorations(false)
                .with_resizable(false)
                .with_transparent(true)
                .with_window_level(egui::WindowLevel::AlwaysOnTop)
                .with_active(true)
                .with_taskbar(false),
            |ctx, _class| {
                let mut picked = None;
                let mut next_armed: Vec<usize> = Vec::with_capacity(armed_path.len() + 1);
                egui::Area::new(egui::Id::new(self.id))
                    .fixed_pos(Pos2::ZERO)
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        for (level, panel) in panels.iter().enumerate() {
                            let armed = armed_path.get(level).copied();
                            let panel = Panel {
                                rect: panel.rect.translate(-all.min.to_vec2()),
                                ..*panel
                            };
                            let (clicked, open) = style.show_panel(ui, level, &panel, armed);
                            picked = clicked.or(picked.take());
                            next_armed.extend(open);
                        }
                    });

                let close = ctx.input(|i| {
                    had_focus |= i.focused;
                    // Next to a short panel, the window is see-through.
                    let beside = i.pointer.any_pressed()
                        && i.pointer.latest_pos().is_some_and(|at| {
                            let at = at + all.min.to_vec2();
                            !panels.iter().any(|panel| panel.rect.contains(at))
                        });
                    i.viewport().close_requested()
                        || i.key_pressed(egui::Key::Escape)
                        || (had_focus && !i.focused)
                        || beside
                });
                if close || picked.is_some() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                // The rows light up under the mouse at once.
                ctx.request_repaint();

                (picked, next_armed, close)
            },
        );

        self.armed_path = next_armed;
        self.had_focus = had_focus;
        if picked.is_some() || close || escape {
            self.close();
        }
        picked
    }
}

/// How menus look, at one scale.
struct Style {
    scale: f32,
    font: FontId,
    /// Height of a row.
    row: f32,
}

const FILL: Color32 = Color32::from_rgb(20, 20, 20);
const BORDER: Color32 = Color32::from_rgb(120, 200, 80);
const LIT: Color32 = Color32::from_rgb(40, 80, 40);
const LINE: Color32 = Color32::from_rgb(80, 120, 60);
const CHECK: Color32 = Color32::from_rgb(0, 220, 80);
const ARROW: Color32 = Color32::from_rgb(180, 220, 180);
const TEXT: Color32 = Color32::from_rgb(220, 220, 220);
const REMARK: Color32 = Color32::from_rgb(130, 130, 130);

impl Style {
    fn new(scale: f32) -> Self {
        let font = crate::fonts::skin_font(10.0 * scale);
        Self {
            scale,
            row: (font.size + 4.0 * scale).max(14.0 * scale),
            font,
        }
    }

    /// Room for check marks and for arrows, only where there are any.
    fn gutters(&self, items: &[MenuItem]) -> (f32, f32) {
        let checks = items.iter().any(|item| item.checked.is_some());
        let arrows = items.iter().any(|item| !item.submenu.is_empty());
        (
            if checks { 14.0 } else { 6.0 } * self.scale,
            if arrows { 16.0 } else { 8.0 } * self.scale,
        )
    }

    /// Of one column: as wide as the longest label needs.
    fn panel_width(&self, ctx: &egui::Context, items: &[MenuItem]) -> f32 {
        let widest = items.iter().fold(0.0_f32, |widest, item| {
            crate::fonts::need(ctx, &self.font, &item.label);
            let text = ctx
                .fonts(|f| f.layout_no_wrap(item.label.clone(), self.font.clone(), Color32::WHITE));
            widest.max(text.size().x)
        });
        let (left, right) = self.gutters(items);
        (left + widest + right).ceil()
    }

    /// Returns what was clicked, and the row whose submenu is open next.
    fn show_panel(
        &self,
        ui: &Ui,
        level: usize,
        panel: &Panel,
        armed: Option<usize>,
    ) -> (Option<MainWindowAction>, Option<usize>) {
        let painter = ui.painter();
        painter.rect_filled(panel.rect, 0.0, FILL);
        let (gutter, _) = self.gutters(panel.items);
        let mut picked = None;
        let mut hovered = None;
        for (i, item) in panel.items.iter().enumerate() {
            let rect = panel.row(i);
            let id = egui::Id::new(("menu_row", level, i));
            let response = ui.interact(rect, id, Sense::click());
            if response.hovered() {
                hovered = Some(i);
            }
            if response.clicked() {
                picked = item.action.clone();
            }
            let remark = item.action.is_none() && item.submenu.is_empty();
            if !remark && (response.hovered() || armed == Some(i)) {
                painter.rect_filled(rect.shrink(1.0), 0.0, LIT);
            }
            // Not at the top of a column.
            if item.separated && i % panel.rows > 0 {
                let across = rect.x_range().shrink(6.0 * self.scale);
                painter.hline(across, rect.top() + 1.0, Stroke::new(1.0_f32, LINE));
            }
            self.paint_signs(ui, rect, item);
            painter.text(
                Pos2::new(rect.min.x + gutter, rect.center().y),
                egui::Align2::LEFT_CENTER,
                &item.label,
                self.font.clone(),
                if remark { REMARK } else { TEXT },
            );
        }
        // Within the panel: half of a line on its edge would be cut off with
        // the window.
        painter.rect_stroke(panel.rect.shrink(0.5), 0.0, Stroke::new(1.0_f32, BORDER));

        // On a row, open its submenu or close the one of another row. Off
        // the rows of this panel, the mouse may be on its way to the submenu.
        let has_submenu = |i: &usize| panel.items.get(*i).is_some_and(|it| !it.submenu.is_empty());
        (picked, hovered.or(armed).filter(has_submenu))
    }

    fn paint_signs(&self, ui: &Ui, row: Rect, item: &MenuItem) {
        let size = 3.0 * self.scale;
        let y = row.center().y;
        if item.checked == Some(true) {
            let x = row.min.x + 7.0 * self.scale;
            let points = vec![
                Pos2::new(x - size, y),
                Pos2::new(x - size * 0.3, y + size * 0.8),
                Pos2::new(x + size, y - size * 0.7),
            ];
            let stroke = Stroke::new(1.5 * self.scale, CHECK);
            ui.painter().add(Shape::line(points, stroke));
        }
        if !item.submenu.is_empty() {
            let x = row.max.x - 7.0 * self.scale;
            let points = vec![
                Pos2::new(x - size * 0.5, y - size),
                Pos2::new(x - size * 0.5, y + size),
                Pos2::new(x + size * 0.7, y),
            ];
            let triangle = Shape::convex_polygon(points, ARROW, Stroke::NONE);
            ui.painter().add(triangle);
        }
    }
}

/// An open menu or submenu, and where it is from the corner of the first.
#[derive(Clone, Copy)]
struct Panel<'a> {
    items: &'a [MenuItem],
    rect: Rect,
    /// In a column: one that is longer than the screen is high goes on in
    /// the next.
    rows: usize,
}

impl Panel<'_> {
    fn row(&self, i: usize) -> Rect {
        let columns = self.items.len().div_ceil(self.rows).max(1);
        let rows = self.items.len().min(self.rows).max(1);
        let size = self.rect.size() / Vec2::new(columns as f32, rows as f32);
        let place = Vec2::new((i / self.rows) as f32, (i % self.rows) as f32);
        Rect::from_min_size(self.rect.min + place * size, size)
    }
}

/// In points; without end where the system doesn't tell.
pub(crate) fn screen_size(ctx: &egui::Context) -> Vec2 {
    let size = ctx.input(|i| i.viewport().monitor_size);
    // winit makes up a screen of one pixel when it finds none.
    size.filter(|size| size.min_elem() > 100.0)
        .unwrap_or(Vec2::INFINITY)
}

/// The screen, seen from `corner`. Only its size is known: of several next to
/// each other, the first one is taken for the others.
pub(crate) fn around(corner: Pos2, screen: Vec2) -> Rect {
    let on_screen = Vec2::new(
        corner.x.rem_euclid(screen.x.max(1.0)),
        corner.y.rem_euclid(screen.y.max(1.0)),
    );
    Rect::from_min_size(Pos2::ZERO - on_screen, screen)
}

/// The menu, then the submenu of each armed row, all within `room`.
fn layout_panels<'a>(
    root: &'a [MenuItem],
    armed_path: &[usize],
    width: impl Fn(&[MenuItem]) -> f32,
    row_h: f32,
    room: Rect,
) -> Vec<Panel<'a>> {
    // `beside`: the panel it belongs to, on whose other side it goes when
    // there is no room on the right.
    let place = |items: &'a [MenuItem], at: Pos2, beside: Option<Rect>| {
        let rows = ((room.height() / row_h) as usize).max(1);
        let columns = items.len().div_ceil(rows).max(1);
        let size = Vec2::new(
            width(items) * columns as f32,
            row_h * items.len().min(rows) as f32,
        );
        let left = beside.filter(|_| at.x + size.x > room.right());
        let at = Pos2::new(left.map_or(at.x, |parent| parent.left() - size.x), at.y);
        let at = at.min(room.max - size).max(room.min);
        Panel {
            items,
            rect: Rect::from_min_size(at, size),
            rows,
        }
    };
    let mut panels = vec![place(root, Pos2::ZERO, None)];
    for &row in armed_path {
        let parent = panels[panels.len() - 1];
        let Some(item) = parent.items.get(row).filter(|it| !it.submenu.is_empty()) else {
            break;
        };
        let at = Pos2::new(parent.rect.right(), parent.row(row).top());
        panels.push(place(&item.submenu, at, Some(parent.rect)));
    }
    panels
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(count: usize) -> Vec<MenuItem> {
        let item = || MenuItem::action("x", MainWindowAction::Quit);
        (0..count).map(|_| item()).collect()
    }

    #[test]
    fn menus_stay_on_the_screen() {
        let wide = MenuItem::parent("wide", items(10));
        let root = [items(1), vec![wide]].concat();
        let width = |items: &[MenuItem]| if items.len() == 10 { 200.0 } else { 100.0 };
        let layout = |corner: Pos2| {
            let room = around(corner, Vec2::new(1000.0, 800.0));
            let panels = layout_panels(&root, &[1, 3], width, 20.0, room);
            let [menu, submenu] = &panels[..] else {
                panic!("{} panels", panels.len());
            };
            assert!(room.contains_rect(menu.rect) && room.contains_rect(submenu.rect));
            (menu.rect.min, submenu.rect.min)
        };
        let at = |x: f32, y: f32| Pos2::new(x, y);
        assert_eq!(layout(at(10.0, 10.0)), (at(0.0, 0.0), at(100.0, 20.0)));
        // No room on the right for the submenu, nor below.
        assert_eq!(layout(at(750.0, 750.0)), (at(0.0, 0.0), at(-200.0, -150.0)));
        // Nor for the menu, on the second screen.
        assert_eq!(layout(at(1950.0, 10.0)).0, at(-50.0, 0.0));
    }

    #[test]
    fn a_screen_of_unknown_size_has_room_for_all() {
        let items = items(100);
        let room = around(Pos2::new(300.0, 200.0), Vec2::INFINITY);
        let panel = layout_panels(&items, &[], |_| 80.0, 20.0, room)[0];
        let all = Rect::from_min_size(Pos2::ZERO, Vec2::new(80.0, 2000.0));
        assert_eq!(panel.rect, all);
    }

    #[test]
    fn a_menu_longer_than_the_screen_goes_on_in_another_column() {
        let items = items(25);
        let room = around(Pos2::new(0.0, 100.0), Vec2::new(1000.0, 210.0));
        let panels = layout_panels(&items, &[], |_| 80.0, 20.0, room);
        let panel = panels[0];
        assert!(room.contains_rect(panel.rect));
        assert_eq!(panel.rect.size(), Vec2::new(240.0, 200.0));
        let rows: Vec<_> = (0..items.len()).map(|i| panel.row(i)).collect();
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.size(), Vec2::new(80.0, 20.0));
            assert!(panel.rect.contains_rect(*row));
            assert!(
                rows[..i]
                    .iter()
                    .all(|other| !other.intersect(*row).is_positive())
            );
        }
        assert_eq!(rows[10].min, panel.rect.min + Vec2::new(80.0, 0.0));
    }
}
