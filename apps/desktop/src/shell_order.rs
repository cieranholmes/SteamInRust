//! The order of the main sections in the header (Store, Community, you, …):
//! drag one along the header to move it. Only the sections take part, so the
//! back and forward arrows and the logo always stay before them.

use egui::emath::TSTransform;
use egui::{CursorIcon, Id, Key, PointerButton, Rangef, Response, Ui, vec2};

/// The Plugins menu, which sits among the sections without being a page.
pub(super) const PLUGINS_MENU: &str = "plugins-menu";

/// Put `items` in the saved order. Ones it doesn't know (a new plugin's
/// page) keep their own order after the rest.
pub(super) fn arrange<T>(items: &mut [T], saved: &[String], id: impl Fn(&T) -> &str) {
    items.sort_by_key(|x| saved.iter().position(|s| s == id(x)).unwrap_or(usize::MAX));
}

/// The section being dragged.
#[derive(Clone)]
struct Held {
    id: String,
    /// From its left edge to where it was grabbed.
    grab: f32,
    /// When the drag began, so each one animates from scratch.
    since: f64,
}

/// What's kept between frames.
#[derive(Clone, Default)]
struct Memory {
    held: Option<Held>,
    /// The sections drawn last, left to right, where they are at rest.
    spans: Vec<(String, Rangef)>,
}

/// One frame of the header's sections: draw each with [`Strip::tab`], then
/// ask [`Strip::finish`] whether one was dropped in a new place.
///
/// Sections are laid out where they are at rest, and only drawn elsewhere
/// during a drag, so nothing else in the header moves.
pub(super) struct Strip {
    key: Id,
    memory: Memory,
    /// The held section: its place, the place it would land in, and its
    /// left edge under the pointer.
    held_at: Option<(usize, usize, f32)>,
    drawn: Vec<(String, Rangef)>,
}

impl Strip {
    pub fn new(ui: &Ui) -> Self {
        let key = Id::unique("section-strip");
        let memory: Memory = ui.data(|d| d.get_temp(key)).unwrap_or_default();
        let held_at = memory.held.as_ref().and_then(|h| {
            let from = memory.spans.iter().position(|(id, _)| *id == h.id)?;
            let spans: Vec<Rangef> = memory.spans.iter().map(|(_, s)| *s).collect();
            let x = ui.input(|i| i.pointer.latest_pos())?.x - h.grab;
            // Never past the first or the last section.
            let left = x.min(spans.last()?.max - spans[from].span()).max(spans[0].min);
            Some((from, landing(&spans, from, left), left))
        });
        Self { key, memory, held_at, drawn: Vec::new() }
    }

    /// A section is being dragged (menus stay closed meanwhile).
    pub fn dragging(&self) -> bool {
        self.memory.held.is_some()
    }

    /// Draw section `id`. `add` returns its response, which has to sense
    /// clicks and drags.
    pub fn tab(&mut self, ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui) -> Response) -> Response {
        let shift = vec2(self.shift(ui, id), 0.0);
        let r = ui.with_visual_transform(TSTransform::from_translation(shift), add).inner;
        if r.drag_started_by(PointerButton::Primary)
            && let Some(from) = ui.input(|i| i.pointer.press_origin())
        {
            self.memory.held = Some(Held { id: id.to_string(), grab: from.x - r.rect.left(), since: ui.input(|i| i.time) });
        }
        self.drawn.push((id.to_string(), r.rect.x_range()));
        r
    }

    /// How far from its place at rest a section is drawn: the held one is
    /// under the pointer, the ones it passes slide over to make room.
    fn shift(&self, ui: &Ui, id: &str) -> f32 {
        let (Some(held), Some((from, to, left))) = (&self.memory.held, self.held_at) else { return 0.0 };
        let spans = &self.memory.spans;
        let Some(i) = spans.iter().position(|(s, _)| s == id) else { return 0.0 };
        if i == from {
            return left - spans[i].1.min;
        }
        let gap = spans[1].1.min - spans[0].1.max;
        let room = spans[from].1.span() + gap;
        let target = if from < i && i <= to {
            -room
        } else if to <= i && i < from {
            room
        } else {
            0.0
        };
        ui.ctx().animate_value_with_time(self.key.with((id, held.since.to_bits())), target, 0.12)
    }

    /// After the last section. When one was dropped in a new place, the
    /// order to save: `saved` is the order so far, `all` every section there
    /// is now, also those without room in the header.
    pub fn finish(mut self, ui: &Ui, saved: &[String], all: &[String]) -> Option<Vec<String>> {
        let mut order = None;
        if self.dragging() {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            let (released, down, escape) = ui.input(|i| (i.pointer.button_released(PointerButton::Primary), i.pointer.primary_down(), i.key_pressed(Key::Escape)));
            if released || !down || escape {
                let held = self.memory.held.take();
                if let (true, false, Some(held), Some((from, to, _))) = (released, escape, held, self.held_at)
                    && from != to
                {
                    let mut shown: Vec<&str> = self.memory.spans.iter().map(|(id, _)| id.as_str()).filter(|id| *id != held.id).collect();
                    shown.insert(to, &held.id);
                    order = Some(moved(saved, all, &shown, to));
                }
                ui.ctx().request_repaint();
            }
        }
        self.memory.spans = self.drawn;
        ui.data_mut(|d| d.insert_temp(self.key, self.memory));
        order
    }
}

/// The place the section at `from` lands in with its left edge at `left`:
/// past every section whose middle it covers.
fn landing(spans: &[Rangef], from: usize, left: f32) -> usize {
    let right = left + spans[from].span();
    let before = spans[..from].iter().filter(|s| s.center() <= left).count();
    let after = spans[from + 1..].iter().filter(|s| s.center() < right).count();
    before + after
}

/// The whole order once the section at `to` in `shown` was put there. Ones
/// that aren't shown (no room, or their plugin is off) keep their place.
fn moved(saved: &[String], all: &[String], shown: &[&str], to: usize) -> Vec<String> {
    let id = shown[to];
    let mut order: Vec<String> = saved.to_vec();
    order.extend(all.iter().filter(|a| !saved.contains(a)).cloned());
    order.retain(|o| o != id);
    let place = |of: &str| order.iter().position(|o| o == of);
    let at = match shown.get(to + 1) {
        Some(next) => place(next),
        None => to.checked_sub(1).and_then(|p| place(shown[p])).map(|p| p + 1),
    };
    order.insert(at.unwrap_or(order.len()), id.to_string());
    order
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Pos2, Rect, Sense, pos2};

    const IDS: [&str; 4] = ["store", "community", "profile", "library"];

    fn ids(x: &[&str]) -> Vec<String> {
        x.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_saved_order_is_used_and_new_sections_go_last() {
        let mut tabs = ids(&["store", "community", "new", "library", "newer"]);
        arrange(&mut tabs, &ids(&["library", "gone", "store", "community"]), |x| x);
        assert_eq!(tabs, ids(&["library", "store", "community", "new", "newer"]));
        // Nothing saved: as it was.
        let mut tabs = ids(&IDS);
        arrange(&mut tabs, &[], |x| x);
        assert_eq!(tabs, ids(&IDS));
    }

    #[test]
    fn sections_that_are_not_shown_keep_their_place() {
        let all = ids(&["store", "library", "downloads", "profile"]);
        // Library to the front, with Downloads hidden.
        assert_eq!(moved(&[], &all, &["library", "store", "profile"], 0), ids(&["library", "store", "downloads", "profile"]));
        // Store to the end.
        assert_eq!(moved(&[], &all, &["library", "profile", "store"], 2), ids(&["library", "downloads", "profile", "store"]));
        // A plugin's page that's off now is remembered.
        assert_eq!(moved(&ids(&["store", "off", "library"]), &ids(&["store", "library"]), &["library", "store"], 0), ids(&["library", "store", "off"]));
    }

    /// What dragging the section at `n` by `by` led to.
    struct Done {
        order: Option<Vec<String>>,
        clicked: Option<String>,
        /// Where "STORE" was drawn while the button was held.
        store_at: f32,
    }

    /// The sections from x = 100, each 80 wide and 20 apart. `n` is pressed
    /// in its middle, moved by `by`, and let go (or Escape is pressed first).
    fn drag(n: usize, by: f32, escape: bool) -> Done {
        let egui = egui::Context::default();
        let start = pos2(140.0 + n as f32 * 100.0, 20.0);
        let end = start + vec2(by, 0.0);
        let button = |pos: Pos2, pressed| egui::Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        let mut done = Done { order: None, clicked: None, store_at: 0.0 };
        for frame in 0..40 {
            let events = match frame {
                2 => vec![egui::Event::PointerMoved(start)],
                3 => vec![button(start, true)],
                5 => vec![egui::Event::PointerMoved(end)],
                30 if escape => vec![egui::Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }],
                32 => vec![button(end, false)],
                _ => vec![],
            };
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 200.0))), time: Some(frame as f64 / 60.0), events, ..Default::default() };
            let mut out = egui.run_ui(raw, |ui| {
                let mut strip = Strip::new(ui);
                for (i, id) in IDS.iter().enumerate() {
                    let rect = Rect::from_min_size(pos2(100.0 + i as f32 * 100.0, 0.0), vec2(80.0, 40.0));
                    let r = strip.tab(ui, id, |ui| {
                        ui.painter().text(rect.min, egui::Align2::LEFT_TOP, id, egui::FontId::default(), egui::Color32::WHITE);
                        ui.interact(rect, Id::unique(("tab", id)), Sense::click_and_drag())
                    });
                    if r.clicked() {
                        done.clicked = Some(id.to_string());
                    }
                }
                if let Some(order) = strip.finish(ui, &[], &ids(&IDS)) {
                    assert!(done.order.replace(order).is_none(), "dropped once");
                }
            });
            out.textures_delta.clear();
            if frame == 29 {
                done.store_at = out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == "store" => Some(t.pos.x),
                    _ => None,
                }).unwrap();
            }
        }
        done
    }

    #[test]
    fn a_section_dragged_along_the_header_moves_there() {
        for (n, by, order) in [
            (0, 110.0, ["community", "store", "profile", "library"]),
            (0, 900.0, ["community", "profile", "library", "store"]),
            (3, -110.0, ["store", "community", "library", "profile"]),
            // Far past the logo: still only the first of the sections.
            (3, -900.0, ["library", "store", "community", "profile"]),
        ] {
            let done = drag(n, by, false);
            assert_eq!(done.order, Some(ids(&order)), "{n} by {by}");
            assert_eq!(done.clicked, None, "a drag opens nothing");
        }
    }

    #[test]
    fn a_click_still_opens_a_section() {
        for by in [0.0, 3.0] {
            let done = drag(1, by, false);
            assert_eq!(done.clicked.as_deref(), Some("community"), "moved {by}");
            assert_eq!(done.order, None);
        }
    }

    #[test]
    fn dropped_in_its_own_place_or_escape_changes_nothing() {
        assert_eq!(drag(1, 25.0, false).order, None);
        assert_eq!(drag(0, 900.0, true).order, None);
    }

    #[test]
    fn the_held_section_follows_the_pointer_and_others_make_room() {
        let near = |a: f32, b: f32| (a - b).abs() < 1.0;
        // Held: under the pointer, but not past the first or last place.
        assert!(near(drag(0, 35.0, false).store_at, 135.0));
        assert!(near(drag(0, -90.0, false).store_at, 100.0));
        assert!(near(drag(0, 900.0, false).store_at, 400.0));
        // Library in front: Store moves one place to the right.
        assert!(near(drag(3, -900.0, false).store_at, 200.0));
        assert!(near(drag(3, -110.0, false).store_at, 100.0));
    }
}
