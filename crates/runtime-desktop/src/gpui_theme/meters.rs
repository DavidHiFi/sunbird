//! Draws the voice meters' levels: the scene's markers
//! ([`crate::voice_meters::Marker`]) take their real size and color while the
//! renderer reads the scene, and turn back into markers after.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::HashMap,
   hash::{
      DefaultHasher,
      Hasher as _,
   },
};

use crate::{
   gpui::argb_to_hsla,
   gpui_theme::{
      geometry::{
         QUAD_SIZE,
         read4,
         write4,
      },
      radius::{
         MAX_PRIMITIVES,
         SCENE,
         vec_at,
      },
   },
   voice_meters::{
      self,
      GLOW_REACH,
      Marker,
      Part,
   },
};

const BOUNDS: usize = 8;
const MASK: usize = 24;
const TAG: usize = 40;
const COLOR_SPACE: usize = 44;
const SOLID: usize = 48;
const ANGLE: usize = 64;
const STOPS: [usize; 2] = [68, 88];
const BORDER_COLOR: usize = 112;
const BORDER_WIDTHS: usize = 144;

const SOLID_TAG: u32 = 0;
const GRADIENT_TAG: u32 = 1;

const GREEN: u32 = 0xFF21_C55D;
const YELLOW: u32 = 0xFFEA_B308;
const RED: u32 = 0xFFEF_4444;
const PEAK: u32 = 0xFFD3_D3D3;
const PEAK_LOUD: u32 = 0xFFFF_A500;

/// How opaque a glow is half a pixel past its picture, then for each pixel
/// more: the `TestCord` plugin's drop shadows added up.
const GLOW: [f32; GLOW_REACH as usize] = [
   0.918, 0.791, 0.633, 0.492, 0.382, 0.294, 0.221, 0.16, 0.113, 0.077, 0.05, 0.032, 0.02,
];
/// The width of the line around a speaker's tile.
const RING: f32 = 2.0;

/// How many frames the renderer may skip new levels before its damage tracking
/// is taken for not seeing them.
const MISSES: u32 = 8;

type Quad = [u8; QUAD_SIZE];

thread_local! {
   /// Whether the renderer drew since the draw entry was entered.
   static DREW: Cell<bool> = const { Cell::new(false) };
   /// Per renderer, the hash of the meters it last drew and how many frames it
   /// skipped others since.
   static LAST: RefCell<HashMap<usize, (u64, u32)>> = RefCell::new(HashMap::new());
}

/// The scene's markers as they were, put back when dropped.
pub struct Painted {
   saved: Vec<(*mut Quad, Quad)>,
   hash:  u64,
}

impl Drop for Painted {
   fn drop(&mut self) {
      for (at, quad) in &self.saved {
         // SAFETY: `at` is a quad of the scene's list, alive and not moved
         // while the renderer drew it.
         unsafe { at.write_unaligned(*quad) };
      }
   }
}

/// Gives `scene`'s markers their size and color. `None` when it has none or no
/// meter moves.
///
/// # Safety
///
/// `scene` must be a live `&gpui::Scene` pointer not accessed concurrently.
pub unsafe fn paint(scene: usize) -> Option<Painted> {
   if scene == 0 || !voice_meters::armed() {
      return None;
   }
   let quads = SCENE.get()?.quads;
   // SAFETY: the offset was decoded from the renderer.
   let (cap, ptr, len) = unsafe { vec_at(scene, quads)? };
   if ptr == 0 || len > cap || len > MAX_PRIMITIVES || !ptr.is_multiple_of(align_of::<f32>()) {
      return None;
   }
   let mut painted = Painted {
      saved: Vec::new(),
      hash:  0,
   };
   // A panic must not unwind into the renderer.
   std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
      // SAFETY: `ptr` holds `len` live quads.
      let items = unsafe { std::slice::from_raw_parts_mut(ptr as *mut Quad, len) };
      let mut hash = DefaultHasher::new();
      // One moment for the whole scene, so a bar's parts agree.
      let now = crate::gpui::now_ms();
      for quad in items {
         let Some(marker) = marker(quad) else {
            continue;
         };
         let original = *quad;
         painted.saved.push((std::ptr::from_mut(quad), original));
         match marker.part {
            Part::Glow(reach) => draw_glow(quad, reach, voice_meters::lit(marker.slot, now)),
            Part::Ring => draw_ring(quad, voice_meters::lit(marker.slot, now)),
            _ => draw(quad, marker, voice_meters::shown(marker.slot, now)),
         }
         hash.write(quad);
      }
      painted.hash = hash.finish();
   }))
   .ok()?;
   if painted.saved.is_empty() {
      return None;
   }
   voice_meters::note_drawn();
   Some(painted)
}

/// Before the draw entry runs the renderer.
pub fn begin() {
   DREW.set(false);
}

/// The renderer's draw runs.
pub fn drew() {
   DREW.set(true);
}

/// After the draw entry of `renderer`. The renderer compares scenes to redraw
/// only what changed, which should see the markers' new sizes; when it keeps
/// skipping them, its comparison goes off while the call lasts.
pub fn finish(renderer: usize, painted: Option<Painted>) {
   let Some(painted) = painted else {
      return;
   };
   let skips = LAST.with_borrow_mut(|last| {
      let entry = last.entry(renderer).or_insert((painted.hash, 0));
      if DREW.get() {
         *entry = (painted.hash, 0);
      } else if entry.0 != painted.hash {
         entry.1 += 1;
      }
      entry.1
   });
   drop(painted);
   if skips == MISSES {
      log::info!("voice meters: the renderer skips new levels, drawing whole frames in calls");
      crate::frames::hold_damage_off(true);
   }
}

fn marker(quad: &Quad) -> Option<Marker> {
   if quad[TAG..TAG + 4] != SOLID_TAG.to_le_bytes() {
      return None;
   }
   Marker::of(read4(quad, SOLID))
}

/// Cuts `quad` from its bar's whole inside to what `marker` shows at `shown`,
/// a level and a peak.
fn draw(quad: &mut Quad, marker: Marker, shown: Option<(f32, Option<f32>)>) {
   let (level, peak) = shown.unwrap_or((0.0, None));
   let (from, to, low, high) = match marker.part {
      Part::Low => (0.0, 0.5, GREEN, GREEN),
      Part::Middle => (0.5, 0.75, GREEN, YELLOW),
      Part::High => (0.75, 1.0, YELLOW, RED),
      Part::Peak => {
         match peak {
            Some(peak) => draw_peak(quad, marker.tile, peak),
            None => hide(quad),
         }
         return;
      },
      Part::Glow(_) | Part::Ring => return,
   };
   let [x, y, w, h] = read4(quad, BOUNDS);
   // The colors stay put and the level uncovers them.
   let fill = h.mul_add(1.0 - level.min(1.0), y);
   let [mask_x, mask_y, mask_w, mask_h] = read4(quad, MASK);
   let mask_top = mask_y.max(fill);
   let mask_bottom = mask_y + mask_h;
   if level <= from || mask_bottom <= mask_top {
      hide(quad);
      return;
   }
   // Where the parts meet is on whole pixels, so there is no seam.
   let edge = |share: f32| {
      if share <= 0.0 {
         y + h
      } else if share >= 1.0 {
         y
      } else {
         h.mul_add(1.0 - share, y).round().clamp(y, y + h)
      }
   };
   let (top, bottom) = (edge(to), edge(from));
   let around = opacity(quad, marker.part);
   let (low, high) = (solid(low, around), solid(high, around));
   write4(quad, BOUNDS, [x, top, w, bottom - top]);
   write4(quad, MASK, [
      mask_x,
      mask_top,
      mask_w,
      mask_bottom - mask_top,
   ]);
   if marker.part == Part::Low {
      write4(quad, SOLID, low);
      return;
   }
   // Zero degrees runs from the bottom to the top.
   gradient(quad, 0.0, low, high);
}

/// The layer of a speaker's glow that reaches `reach` pixels past the picture,
/// on top of the layers that reach further. Together they are as opaque at
/// each pixel as [`GLOW`] says.
fn draw_glow(quad: &mut Quad, reach: u8, lit: Option<(f32, [u32; 2])>) {
   let (lit, [left, right]) = lit.unwrap_or_default();
   let alpha = glow_alpha(reach, lit) * opacity(quad, Part::Glow(reach));
   if alpha <= 0.0 {
      hide(quad);
      return;
   }
   gradient(quad, 90.0, solid(left, alpha), solid(right, alpha));
}

fn glow_alpha(reach: u8, lit: f32) -> f32 {
   let through = |reach: usize| 1.0 - lit * GLOW.get(reach).copied().unwrap_or(0.0);
   let reach = usize::from(reach);
   reach
      .checked_sub(1)
      .map_or(0.0, |inner| 1.0 - through(inner) / through(reach))
}

/// The line just inside the edge of a speaker's tile.
fn draw_ring(quad: &mut Quad, lit: Option<(f32, [u32; 2])>) {
   let (lit, [color, _]) = lit.unwrap_or_default();
   let alpha = lit * opacity(quad, Part::Ring);
   hide(quad);
   if alpha > 0.0 {
      write4(quad, BORDER_COLOR, solid(color, alpha));
      write4(quad, BORDER_WIDTHS, [RING; 4]);
   }
}

/// Fills `quad` from `low` to `high` along `angle` degrees.
fn gradient(quad: &mut Quad, angle: f32, low: [f32; 4], high: [f32; 4]) {
   put(quad, TAG, GRADIENT_TAG.to_le_bytes());
   put(quad, COLOR_SPACE, 0u32.to_le_bytes());
   put(quad, ANGLE, angle.to_le_bytes());
   for (stop, (color, at)) in STOPS.into_iter().zip([(low, 0.0f32), (high, 1.0)]) {
      write4(quad, stop, color);
      put(quad, stop + 16, at.to_le_bytes());
   }
}

fn draw_peak(quad: &mut Quad, tile: bool, peak: f32) {
   let [x, y, w, h] = read4(quad, BOUNDS);
   // Two pixels, as wide as a row's bar inside and a third of a tile's.
   let thick = if tile { w / 3.0 } else { w }.min(h);
   let argb = if peak > 0.995 {
      RED
   } else if peak > 0.916 {
      PEAK_LOUD
   } else {
      PEAK
   };
   let color = solid(argb, opacity(quad, Part::Peak));
   let top = (h - thick).mul_add(1.0 - peak, y);
   write4(quad, BOUNDS, [x, top, w, thick]);
   write4(quad, SOLID, color);
}

/// How opaque the elements around the marker of `part` in `quad` left it.
fn opacity(quad: &Quad, part: Part) -> f32 {
   read4(quad, SOLID)[3] / part.alpha()
}

/// `argb`'s color with the opacity `alpha`.
fn solid(argb: u32, alpha: f32) -> [f32; 4] {
   let [h, s, l, _] = argb_to_hsla(argb);
   [h, s, l, alpha]
}

fn hide(quad: &mut Quad) {
   let [h, s, l, _] = read4(quad, SOLID);
   write4(quad, SOLID, [h, s, l, 0.0]);
}

fn put(quad: &mut Quad, at: usize, bytes: [u8; 4]) {
   quad[at..at + 4].copy_from_slice(&bytes);
}

#[cfg(test)]
mod tests {
   use super::*;

   const BAR: [f32; 4] = [100.0, 200.0, 6.0, 100.0];
   const PARTS: [Part; 4] = [Part::Low, Part::Middle, Part::High, Part::Peak];

   fn quad(part: Part) -> (Quad, Marker) {
      let marker = Marker {
         slot: 3,
         part,
         tile: true,
      };
      let mut quad = [0; QUAD_SIZE];
      write4(&mut quad, BOUNDS, BAR);
      write4(&mut quad, MASK, [0.0, 0.0, 1000.0, 1000.0]);
      write4(&mut quad, SOLID, marker.color());
      (quad, marker)
   }

   fn drawn(part: Part, level: f32, peak: Option<f32>) -> Quad {
      let (mut quad, marker) = quad(part);
      assert_eq!(super::marker(&quad), Some(marker));
      draw(&mut quad, marker, Some((level, peak)));
      quad
   }

   fn near(a: [f32; 4], b: [f32; 4]) {
      assert!(
         a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.01),
         "{a:?} is not {b:?}"
      );
   }

   fn hidden(quad: &Quad) -> bool {
      read4(quad, SOLID)[3] <= 0.0
   }

   #[test]
   fn the_level_uncovers_fixed_colors() {
      let low = drawn(Part::Low, 0.6, None);
      near(read4(&low, BOUNDS), [100.0, 250.0, 6.0, 50.0]);
      near(read4(&low, MASK), [0.0, 240.0, 1000.0, 760.0]);
      near(read4(&low, SOLID), argb_to_hsla(GREEN));
      let middle = drawn(Part::Middle, 0.6, None);
      near(read4(&middle, BOUNDS), [100.0, 225.0, 6.0, 25.0]);
      assert_eq!(middle[TAG..TAG + 4], GRADIENT_TAG.to_le_bytes());
      near(read4(&middle, STOPS[0]), argb_to_hsla(GREEN));
      near(read4(&middle, STOPS[1]), argb_to_hsla(YELLOW));
      // The level has not got there.
      assert!(hidden(&drawn(Part::High, 0.6, None)));
   }

   #[test]
   fn the_peak_line_keeps_to_the_bar() {
      let full = drawn(Part::Peak, 0.2, Some(1.0));
      near(read4(&full, BOUNDS), [100.0, 200.0, 6.0, 2.0]);
      near(read4(&full, SOLID), argb_to_hsla(RED));
      let half = drawn(Part::Peak, 0.2, Some(0.5));
      near(read4(&half, BOUNDS), [100.0, 249.0, 6.0, 2.0]);
      near(read4(&half, SOLID), argb_to_hsla(PEAK));
      assert!(hidden(&drawn(Part::Peak, 0.2, None)));
   }

   #[test]
   fn someone_who_left_shows_nothing() {
      for part in PARTS {
         let (mut quad, marker) = quad(part);
         draw(&mut quad, marker, None);
         assert!(hidden(&quad));
      }
   }

   #[test]
   fn markers_come_back() {
      for part in PARTS {
         let (mut live, marker) = quad(part);
         let original = live;
         draw(&mut live, marker, Some((1.0, Some(1.0))));
         assert_ne!(live, original);
         drop(Painted {
            saved: vec![(&raw mut live, original)],
            hash:  0,
         });
         assert_eq!(live, original);
      }
   }

   const COLORS: [u32; 2] = [0xFF89_B4FA, 0xFFCB_A6F7];

   #[test]
   fn the_glows_layers_add_up() {
      for lit in [0.3, 1.0] {
         let mut through = 1.0;
         for reach in (1..=GLOW_REACH).rev() {
            let (mut quad, _) = quad(Part::Glow(reach));
            draw_glow(&mut quad, reach, Some((lit, COLORS)));
            assert_eq!(quad[TAG..TAG + 4], GRADIENT_TAG.to_le_bytes());
            let [h, s, l, alpha] = read4(&quad, STOPS[0]);
            let [blue_h, blue_s, blue_l, _] = argb_to_hsla(COLORS[0]);
            near([h, s, l, 1.0], [blue_h, blue_s, blue_l, 1.0]);
            through *= 1.0 - alpha;
            let wanted = lit * GLOW[usize::from(reach) - 1];
            assert!((1.0 - through - wanted).abs() < 0.001, "{reach} at {lit}");
         }
      }
   }

   #[test]
   fn the_ring_is_only_a_line() {
      let (mut live, marker) = quad(Part::Ring);
      assert_eq!(super::marker(&live), Some(marker));
      draw_ring(&mut live, Some((1.0, COLORS)));
      assert!(hidden(&live));
      near(read4(&live, BORDER_WIDTHS), [2.0; 4]);
      near(read4(&live, BORDER_COLOR), argb_to_hsla(COLORS[0]));
   }

   #[test]
   fn silence_has_no_light() {
      for lit in [None, Some((0.0, COLORS))] {
         let (mut glow, _) = quad(Part::Glow(4));
         draw_glow(&mut glow, 4, lit);
         let (mut ring, _) = quad(Part::Ring);
         draw_ring(&mut ring, lit);
         assert!(hidden(&glow) && hidden(&ring));
         near(read4(&ring, BORDER_WIDTHS), [0.0; 4]);
      }
   }

   #[test]
   fn other_quads_are_left_alone() {
      let mut quad = [0; QUAD_SIZE];
      write4(&mut quad, SOLID, argb_to_hsla(GREEN));
      assert_eq!(marker(&quad), None);
   }
}
