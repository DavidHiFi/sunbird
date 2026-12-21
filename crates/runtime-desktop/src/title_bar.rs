//! Plugin buttons in the title bar row, the `title-bar` slot.
//!
//! With Windows' own titlebar on, Discord's title row hides but its holder
//! keeps the row's height, an empty strip over the content. The buttons draw
//! in that strip, right-aligned like a header bar. Where the strip is not
//! there to draw in, they go to the channel header toolbar instead, so a
//! plugin's button never goes missing.

use std::sync::{
   Mutex,
   PoisonError,
   atomic::{
      AtomicUsize,
      Ordering,
   },
};

use crate::{
   accessories,
   composer::buttons,
   gpui::{
      RawDiv,
      W_FULL,
      gpui_px,
      h_row,
      push_any,
      style_div,
   },
   toolbar,
   window,
};

/// The strip Discord's title row leaves, measured on the running client.
pub const STRIP_PX: f32 = 32.0;
/// Back and forward, above the DM button. The server rail is this wide.
pub const NAV_PX: f32 = 72.0;
/// The header bar's icons and the boxes around them.
const ICON_PX: f32 = 18.0;
const CELL_PX: f32 = 24.0;
const GAP_PX: f32 = 8.0;
/// Between the last button and the window's edge.
const EDGE_PX: f32 = 8.0;

struct Entry {
   button: buttons::Button,
   /// The same icon for the channel header, which draws Mana icons by number.
   glyph:  Option<u16>,
   /// The owning plugin's name, so the row keeps one order whichever plugin
   /// starts first.
   owner:  String,
}

static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
/// How many buttons the strip last drew, for the drag hit test.
static DRAWN: AtomicUsize = AtomicUsize::new(0);

/// Whether the buttons have anywhere to draw on this build.
pub fn ready() -> bool {
   window::title_row_hooked() || toolbar::ready()
}

/// Adds or replaces the button with `button.id` and redraws.
pub fn set(button: buttons::Button, glyph: Option<u16>, owner: String) {
   let (id, label) = (button.id, button.label.clone());
   {
      let mut entries = ENTRIES.lock().unwrap_or_else(PoisonError::into_inner);
      let entry = Entry {
         button,
         glyph,
         owner,
      };
      match entries.iter_mut().find(|known| known.button.id == id) {
         Some(known) => *known = entry,
         None => entries.push(entry),
      }
      entries.sort_by(|a, b| (&a.owner, a.button.id).cmp(&(&b.owner, b.button.id)));
   }
   if window::title_bar_buttons() {
      accessories::invalidate_discord_windows();
   } else if let Some(glyph) = glyph {
      toolbar::set(id, glyph, label, 0);
   }
}

/// Stops drawing the button `id`, wherever it is.
pub fn remove(id: u64) {
   ENTRIES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .retain(|entry| entry.button.id != id);
   // Redraws the strip too.
   toolbar::remove(id);
}

/// Moves every button between the strip and the channel header after the
/// window settings changed.
pub fn reroute() {
   let in_strip = window::title_bar_buttons();
   let known = ENTRIES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .map(|entry| (entry.button.id, entry.glyph, entry.button.label.clone()))
      .collect::<Vec<_>>();
   for (id, glyph, label) in known {
      match glyph {
         Some(glyph) if !in_strip => toolbar::set(id, glyph, label, 0),
         _ => toolbar::remove(id),
      }
   }
}

/// Hides the app icon and everything after back and forward.
///
/// The title row's children are the app icon, back, forward, then the inbox
/// and help. The icon and the later buttons stay hidden. Back and forward
/// stay, in the rail above the DM button.
pub fn retain_arrows(div: &mut RawDiv) {
   let Some(items) = children(div) else {
      return;
   };
   if items.len() < 3 {
      return;
   }
   // SAFETY: each element is moved out and its holder written back.
   unsafe {
      let icon = std::ptr::read(&items[0]);
      std::ptr::write(&mut items[0], crate::views::hide(icon));
      for item in items.iter_mut().skip(3) {
         let taken = std::ptr::read(item);
         std::ptr::write(item, crate::views::hide(taken));
      }
   }
}

/// The title row's children, when this `Div` still holds them.
fn children(div: &mut RawDiv) -> Option<&mut [crate::gpui::RawAnyElement]> {
   let layout = crate::gpui::layout()?;
   const INLINE: usize = 2;
   // SAFETY: `div` is the live title row, and its children sit at the
   // decoded offset as a `SmallVec<[AnyElement; 2]>`.
   unsafe {
      let children = div.as_mut_ptr().cast::<u8>().add(layout.div.children);
      let capacity = children.add(8 * 8).cast::<usize>().read_unaligned();
      if capacity <= INLINE {
         Some(std::slice::from_raw_parts_mut(
            children.cast::<crate::gpui::RawAnyElement>(),
            capacity,
         ))
      } else {
         let [heap, len] = children.cast::<[usize; 2]>().read_unaligned();
         Some(std::slice::from_raw_parts_mut(
            std::ptr::with_exposed_provenance_mut::<crate::gpui::RawAnyElement>(heap),
            len,
         ))
      }
   }
}

/// The title row above the DM button, holding only the arrows. `nav` is the
/// row, already clipped to [`NAV_PX`]. The plugin buttons stay out of the
/// strip: spreading them across the top read as scattered icons with huge
/// gaps (owner, 21 Dec), and he never asked for them there.
pub fn place(nav: RawDiv) -> RawDiv {
   DRAWN.store(0, Ordering::Release);
   nav
}

/// Whether a press at `(x, y)` in a client area `width` wide drags the window:
/// the strip, apart from the buttons the last frame drew in it. All in
/// physical pixels, at `scale` to a layout pixel.
pub fn drags(x: i32, y: i32, width: i32, scale: f32) -> bool {
   drags_with(DRAWN.load(Ordering::Acquire), x, y, width, scale)
}

/// The width `count` buttons take at the strip's right end.
fn cluster_px(count: usize) -> f32 {
   if count == 0 {
      return 0.0;
   }
   #[expect(clippy::cast_precision_loss, reason = "a handful of buttons")]
   let count = count as f32;
   count.mul_add(CELL_PX, (count - 1.0) * GAP_PX) + EDGE_PX
}

#[expect(
   clippy::cast_precision_loss,
   reason = "window coordinates are far below 2^23"
)]
fn drags_with(count: usize, x: i32, y: i32, width: i32, scale: f32) -> bool {
   count > 0
      && y >= 0
      && (y as f32) < STRIP_PX * scale
      && (x as f32) >= NAV_PX * scale
      && (x as f32) < cluster_px(count).mul_add(-scale, width as f32)
}

#[cfg(test)]
mod tests {
   use super::{
      CELL_PX,
      GAP_PX,
      ICON_PX,
      STRIP_PX,
      cluster_px,
      drags_with,
   };

   #[test]
   fn the_buttons_fit_the_strip_discord_leaves() {
      assert!(CELL_PX <= STRIP_PX);
      assert!(ICON_PX <= CELL_PX);
      assert!(GAP_PX > 0.0);
   }

   #[test]
   fn the_cluster_grows_by_a_cell_and_a_gap() {
      assert!(cluster_px(0).abs() < f32::EPSILON);
      assert!((cluster_px(1) - 32.0).abs() < f32::EPSILON);
      assert!((cluster_px(6) - 192.0).abs() < f32::EPSILON);
   }

   #[test]
   fn the_strip_drags_beside_the_buttons_and_presses_on_them() {
      assert!(drags_with(6, 100, 10, 1280, 1.0));
      assert!(drags_with(6, 1087, 31, 1280, 1.0));
      assert!(!drags_with(6, 1088, 10, 1280, 1.0));
      assert!(!drags_with(6, 1279, 10, 1280, 1.0));
   }

   #[test]
   fn content_under_the_strip_never_drags() {
      assert!(!drags_with(6, 100, 32, 1280, 1.0));
      assert!(!drags_with(6, 100, -1, 1280, 1.0));
   }

   #[test]
   fn the_strip_follows_the_display_scale() {
      assert!(drags_with(2, 108, 47, 1920, 1.5));
      assert!(!drags_with(2, 108, 48, 1920, 1.5));
      assert!(drags_with(2, 1823, 10, 1920, 1.5));
      assert!(!drags_with(2, 1824, 10, 1920, 1.5));
   }

   #[test]
   fn the_arrows_above_the_dm_button_do_not_drag() {
      assert!(!drags_with(6, 0, 10, 1280, 1.0));
      assert!(!drags_with(6, 71, 31, 1280, 1.0));
      assert!(drags_with(6, 72, 10, 1280, 1.0));
      assert!(!drags_with(2, 107, 10, 1920, 1.5));
      assert!(drags_with(2, 108, 10, 1920, 1.5));
   }

   #[test]
   fn without_buttons_the_hit_test_stays_discords() {
      assert!(!drags_with(0, 100, 10, 1280, 1.0));
   }
}
