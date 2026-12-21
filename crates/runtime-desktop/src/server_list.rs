//! Plugin buttons under Home in the server list, for
//! `phoenix.ui.addServerListButton`.
//!
//! A detour on the function that draws the list's entries puts the buttons in
//! a column under Home's, the first entry. The list keeps the height it
//! measured for each entry, so when the buttons come or go, the list's render
//! first has it measure them all again.

use std::{
   ffi::c_void,
   panic::{
      self,
      AssertUnwindSafe,
   },
   ptr,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
      mpsc,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::rail;

use crate::{
   gpui::{
      self,
      RawAnyElement,
      RawDiv,
      RcFnVtbl,
      gpui_px,
      h_row,
      push_any,
      push_div,
      str_to_any,
      style_div,
      svg_any,
      v_stack,
      write_any,
   },
   js,
   mana_theme::{
      color_to_hsla,
      sunbird_palette,
   },
   modal,
   panel_tune::Tune,
};

/// A plugin's button, as drawn: its icon when it has one Sunbird can draw,
/// and its label when that is not blank.
pub struct Button {
   pub id:    u64,
   pub label: String,
   pub icon:  Option<&'static str>,
   pub ghost: bool,
   /// The owning plugin's name, so the row draws in one stable order
   /// instead of the order the plugins happened to start in.
   pub name:  String,
}

/// What a button's pill holds. A blank label never becomes a text element,
/// and a button with neither part is not drawn at all.
#[derive(Debug, PartialEq, Eq)]
struct Parts<'a> {
   icon: bool,
   text: Option<&'a str>,
}

fn parts(label: &str, has_icon: bool) -> Option<Parts<'_>> {
   let text = Some(label.trim()).filter(|text| !text.is_empty());
   (has_icon || text.is_some()).then_some(Parts { icon: has_icon, text })
}

/// `fn(out, &Rail, index, u32, bool, window, cx) -> out`, with one more
/// word before the window from build 2383. The small arguments ride in whole
/// registers or stack slots, so all pass through as `usize`, and older builds
/// never read the extra last one.
type ItemFn = unsafe extern "C" fn(
   *mut RawAnyElement,
   *mut u8,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
) -> *mut RawAnyElement;

/// `fn(out, &Rail, window, cx) -> out`, the list's render.
type RenderFn = unsafe extern "C" fn(*mut u8, *mut u8, *mut c_void, *mut c_void) -> *mut u8;
/// `ListState::remeasure(&self)`.
type RemeasureFn = unsafe extern "C" fn(*mut u8);

/// The list's render and what it takes to measure the entries again.
struct Heights {
   render:    RenderFn,
   list:      rail::List,
   remeasure: RemeasureFn,
}

/// Home's index among the entries.
const HOME: usize = 0;
/// Space between Home and the buttons, and under the last button.
const GAP_PX: f32 = 8.0;
/// `AlignItems::Center`, and `JustifyContent::Center`.
const ALIGN_CENTER: u8 = 4;
const JUSTIFY_CENTER: u8 = 4;
/// `CursorStyle::PointingHand`.
const CURSOR_POINTING_HAND: u8 = 5;
/// A server's icon is this wide, and so are the buttons, unless
/// `panel-tune.conf` says otherwise.
#[cfg(test)]
const BUTTON_PX: f32 = 48.0;
/// The height of a count badge in a button's corner.
const BADGE_PX: f32 = 16.0;
const FONT_PX: f32 = 11.0;
const ICON_PX: f32 = 20.0;
/// Beside a label the icon shrinks to what Vencord's ServerListIndicators
/// draws, so a count still fits the pill.
const LABELLED_ICON_PX: f32 = 12.0;
const ICON_GAP_PX: f32 = 4.0;
/// Room kept between a pill's content and its left and right edges.
const PAD_X_PX: f32 = 2.0;
const LINE_PX: f32 = FONT_PX + 3.0;
/// One line of label sits in a box as tall as an icon alone, so a row of
/// pills lines up.
const LABEL_MIN_PX: f32 = ICON_PX;
const SEMIBOLD: f32 = 600.0;

/// How a pill makes room for its label inside the rail's blob width, so
/// every pill in the column has the same width.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Layout {
   /// The pill's own width, always the blob's.
   width:   f32,
   /// The icon stands over the label instead of beside it.
   stacked: bool,
   /// The width the label wraps at, when one line of it is too long.
   wrap:    Option<f32>,
}

/// About as wide as `text` draws at [`FONT_PX`] semibold. A little over the
/// real width for every common letter, so what fits by this fits on screen.
fn text_px(text: &str) -> f32 {
   text
      .chars()
      .map(|c| match c {
         ' ' | '.' | ',' | ':' | ';' | '!' | '\'' | '|' | 'i' | 'j' | 'l' | 'I' => 0.32,
         'f' | 'r' | 't' | '(' | ')' | '-' | '/' => 0.46,
         '0'..='9' => 0.62,
         'm' | 'w' | 'M' | 'W' | '%' | '@' => 0.96,
         'A'..='Z' => 0.74,
         'a'..='z' | '+' => 0.64,
         // Emoji and full-width scripts.
         _ => 1.2,
      })
      .sum::<f32>()
      * FONT_PX
}

fn layout(parts: &Parts<'_>, blob: f32) -> Layout {
   let Some(text) = parts.text else {
      return Layout {
         width:   blob,
         stacked: false,
         wrap:    None,
      };
   };
   let text = text_px(text);
   let room = PAD_X_PX.mul_add(-2.0, blob);
   if parts.icon && LABELLED_ICON_PX + ICON_GAP_PX + text <= room {
      return Layout {
         width:   blob,
         stacked: false,
         wrap:    None,
      };
   }
   // A long label wraps inside the blob rather than widening it.
   Layout {
      width:   blob,
      stacked: parts.icon,
      wrap:    (text > room).then_some(room),
   }
}

static ORIGINAL: OnceLock<ItemFn> = OnceLock::new();
static HEIGHTS: OnceLock<Heights> = OnceLock::new();
/// Set when the buttons came or went since the list last measured Home.
static REMEASURE: AtomicBool = AtomicBool::new(false);
static BUTTONS: Mutex<Vec<Button>> = Mutex::new(Vec::new());

/// Hooks the server list's entries and its render from [`crate::prepare`].
/// Both are found before either is hooked: the entries without the render
/// would leave the buttons over the first server, and the render alone draws
/// nothing.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   if !gpui::supports_push_any() {
      log::warn!("server list: GPUI push primitives unavailable, no plugin buttons");
      return;
   }
   let found = crate::located::RAIL_LIST
      .get(ix)
      .and_then(|list| Ok((list, crate::located::RAIL_ITEM.get(ix)?)));
   let (list, entries) = match found {
      Ok(found) => found,
      Err(err) => {
         log::warn!("server list: {err}, no plugin buttons");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and `render` has the list
   // render's ABI with the return slot first.
   let Some(original) = (unsafe {
      crate::hook_sret::<RenderFn>(
         image,
         list.render,
         render as *const () as usize,
         "server list render",
      )
   }) else {
      return;
   };
   let _ = HEIGHTS.set(Heights {
      render: original,
      list,
      // SAFETY: the locator found `ListState::remeasure(&self)` there.
      remeasure: unsafe { std::mem::transmute::<usize, RemeasureFn>(list.remeasure) },
   });
   // SAFETY: as above, and `item` has the entry renderer's ABI with the
   // return slot first.
   if let Some(original) = unsafe {
      crate::hook_sret::<ItemFn>(image, entries, item as *const () as usize, "server list")
   } {
      let _ = ORIGINAL.set(original);
      log::info!("server list: hooked the entries @ {entries:#x}");
      crate::folder_column::install(image, ix);
      crate::rail_row::install(image, ix);
      crate::folder_toggle::install(ix);
      crate::server_icon::install(ix);
   }
}

/// Whether buttons can be drawn: both hooks are in.
pub fn ready() -> bool {
   ORIGINAL.get().is_some() && HEIGHTS.get().is_some()
}

/// Adds or replaces the button with `button.id` and redraws.
pub fn set(button: Button) {
   let mut buttons = BUTTONS.lock().unwrap_or_else(PoisonError::into_inner);
   // A new label can wrap to another line, so Home's height changes too.
   if let Some(known) = buttons.iter_mut().find(|known| known.id == button.id) {
      *known = button;
   } else {
      buttons.push(button);
   }
   drop(buttons);
   REMEASURE.store(true, Ordering::Release);
   invalidate();
}

pub fn remove(ids: &[u64]) {
   let mut buttons = BUTTONS.lock().unwrap_or_else(PoisonError::into_inner);
   let before = buttons.len();
   buttons.retain(|button| !ids.contains(&button.id));
   if buttons.len() != before {
      drop(buttons);
      REMEASURE.store(true, Ordering::Release);
      invalidate();
   }
}

/// Has the list measure every entry again at its next render, and redraws.
pub fn remeasure() {
   REMEASURE.store(true, Ordering::Release);
   invalidate();
}

pub fn invalidate() {
   #[cfg(any(x86_desktop, target_os = "macos"))]
   crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::ServerRail]);
   #[cfg(not(any(x86_desktop, target_os = "macos")))]
   crate::accessories::invalidate_discord_windows();
}

extern "C" fn render(out: *mut u8, rail: *mut u8, window: *mut c_void, cx: *mut c_void) -> *mut u8 {
   #[cfg(any(x86_desktop, target_os = "macos"))]
   // SAFETY: Rail::render receives the live Window on GPUI's UI thread.
   unsafe { crate::redraw::capture(crate::redraw::Target::ServerRail, window) };
   // The jump is written just before `HEIGHTS` is set, all before Discord
   // runs.
   let heights = HEIGHTS.wait();
   if !rail.is_null() && REMEASURE.swap(false, Ordering::AcqRel) {
      // SAFETY: Discord hands its live `Rail`, whose list field points at the
      // box of its `RefCell`d state, an `Rc` allocation and so 8-aligned.
      // `remeasure` panics on a held borrow, so a borrowed list waits for the
      // next render.
      unsafe {
         let field = rail.offset(heights.list.field);
         let state = field.cast::<*const u8>().read_unaligned();
         if !state.is_null()
            && state.addr().is_multiple_of(align_of::<usize>())
            && state
               .offset(heights.list.borrow)
               .cast::<usize>()
               .read_unaligned()
               == 0
         {
            (heights.remeasure)(field);
         } else {
            REMEASURE.store(true, Ordering::Release);
         }
      }
   }
   let _ = panic::catch_unwind(AssertUnwindSafe(|| crate::folder_toggle::apply(rail, cx)));
   // SAFETY: the render hands its live `Context<Rail>` on the UI thread.
   unsafe { crate::server_icon::capture(cx) };
   // SAFETY: the trampoline runs the original with Phoenix's arguments.
   let out = unsafe { (heights.render)(out, rail, window, cx) };
   if crate::folder_column::ready() {
      let _ = panic::catch_unwind(AssertUnwindSafe(|| {
         // The row stands in for the list, so it gets the buttons too.
         let entry = |slot, index, state: crate::rail_row::State| {
            let [count, marked, media] = state.arguments();
            let (window, cx) = (window as usize, cx as usize);
            !item(slot, rail, index, count, marked, media, window, cx).is_null()
         };
         if crate::rail_row::wrap(out, rail, window, entry) {
            crate::folder_column::give_way();
         } else {
            crate::folder_column::wrap(out, rail, window, cx, |slot, index| {
               draw(slot, rail, index, window, cx)
            });
         }
      }));
   }
   out
}

/// Draws entry `index` into `slot` as the list does, with the render's own
/// window and `cx`.
fn draw(
   slot: *mut RawAnyElement,
   rail: *mut u8,
   index: usize,
   window: *mut c_void,
   cx: *mut c_void,
) -> bool {
   let Some(original) = ORIGINAL.get() else {
      return false;
   };
   // SAFETY: the list calls the drawer with its `Rail`, the window, `cx` and
   // zero for the three small arguments between, as here inside the list's
   // render.
   let returned = unsafe { original(slot, rail, index, 0, 0, 0, window as usize, cx as usize) };
   !returned.is_null()
}

extern "C" fn item(
   out: *mut RawAnyElement,
   rail: *mut u8,
   index: usize,
   a3: usize,
   a4: usize,
   a5: usize,
   a6: usize,
   a7: usize,
) -> *mut RawAnyElement {
   // The jump is written just before `ORIGINAL` is set, all before Discord
   // runs.
   let original = *ORIGINAL.wait();
   if !crate::rail_row::drawing() {
      let _ = panic::catch_unwind(|| crate::rail_row::saw(index, a3, a4, a5, a6));
   }
   let hidden = panic::catch_unwind(|| crate::folder_column::hide(rail, index))
      .ok()
      .flatten();
   // SAFETY: the trampoline runs the original with Phoenix's arguments.
   let returned = unsafe { original(out, rail, index, a3, a4, a5, a6, a7) };
   drop(hidden);
   if index == HOME && !returned.is_null() {
      let _ = panic::catch_unwind(AssertUnwindSafe(|| {
         if crate::folder_toggle::wants_home() {
            crate::folder_toggle::listen_home(returned);
         }
         decorate(returned);
      }));
   }
   returned
}

/// Puts Home's element, which `sret` holds, in a column above the buttons, or
/// before them in the server row. Everything is built before Home moves, so
/// nothing that can fail runs while `sret` is empty.
fn decorate(sret: *mut RawAnyElement) {
   let tune = crate::panel_tune::get();
   let mut buttons = BUTTONS.lock().unwrap_or_else(PoisonError::into_inner);
   buttons.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
   let mut cells = Vec::new();
   let mut at = 0;
   while at < buttons.len() {
      let first = &buttons[at];
      let run = if tune.rail_stack && is_count(first, &tune) {
         buttons[at..]
            .iter()
            .take_while(|button| button.name == first.name && is_count(button, &tune))
            .count()
      } else {
         1
      };
      let group = &buttons[at..at + run];
      let cell = if run > 1 { stack(group, &tune) } else { pill(first, &tune) };
      if let Some(cell) = cell {
         let label = group
            .iter()
            .map(|button| button.label.trim())
            .collect::<Vec<_>>()
            .join(" \u{b7} ");
         cells.push((first.id, label, cell));
      }
      at += run;
   }
   drop(buttons);
   if cells.is_empty() {
      return;
   }
   let row = crate::rail_row::drawing();
   let stack = if row { h_row(0.0, false) } else { v_stack(GAP_PX) };
   let Some(mut column) = stack else {
      return;
   };
   style_div(&mut column, |s| {
      s.set(s.at.align_items, ALIGN_CENTER);
      if row {
         crate::rail_row::beside_home(s);
      } else {
         s.length(s.at.padding[2], gpui_px(GAP_PX));
      }
   });
   // SAFETY: moves Home's element out of `sret`, which gets it back or the
   // column holding it.
   let mut home = unsafe { ptr::read(sret) };
   if !push_any(&mut column, &mut home) {
      // SAFETY: puts back the element read above, which nothing took.
      unsafe { ptr::write(sret, home) };
      return;
   }
   let mut first = true;
   for (id, label, mut cell) in cells {
      if row && first {
         style_div(&mut cell, crate::rail_row::next_to_home);
      }
      first = false;
      if crate::composer::buttons::tooltips_ready() {
         if let Some(mut any) =
            crate::composer::buttons::wrap_tooltip(cell, id, &label, "sunbird-server-list")
         {
            push_any(&mut column, &mut any);
         }
      } else {
         column = push_div(column, cell);
      }
   }
   write_any(column, sret);
   crate::health::slot_drawn(phoenix_runtime::MountSlot::ServerList);
}

/// Whether a button is an icon with a short number or word, which fits a
/// badge or one row of a stacked button.
fn is_count(button: &Button, tune: &Tune) -> bool {
   let text = button.label.trim();
   button.icon.is_some()
      && !text.is_empty()
      && LABELLED_ICON_PX + ICON_GAP_PX + text_px(text) <= PAD_X_PX.mul_add(-2.0, tune.rail_blob)
}

/// A button shaped like a server folder: `width` wide, at least as tall as
/// the rail's blobs, on the surface the rail's own controls use.
fn blob(id: u64, width: f32, stacked: bool, ghost: bool, tune: &Tune) -> Option<RawDiv> {
   let palette = sunbird_palette();
   let mut blob = if stacked { v_stack(0.0)? } else { h_row(0.0, false)? };
   style_div(&mut blob, |s| {
      s.length(s.at.size[0], gpui_px(width));
      s.length(s.at.min_size[0], gpui_px(width));
      s.length(s.at.min_size[1], gpui_px(tune.rail_blob));
      s.lengths(&s.at.corner_radii, gpui_px(tune.rail_radius));
      s.float(s.at.flex_shrink, 0.0);
      s.set(s.at.justify_content, JUSTIFY_CENTER);
      s.set(s.at.align_items, ALIGN_CENTER);
      s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
      if ghost {
         // On the pill, since a color of the label's own would hide the hover's.
         s.hsla(s.at.text_color, color_to_hsla(palette.text_muted, None));
      } else {
         s.solid_background(color_to_hsla(palette.bg_surface, None));
      }
   });
   #[cfg(x86_desktop)]
   if ghost {
      gpui::hover_style(&mut blob, &format!("sunbird-server-list-ghost-{id}"), |s| {
         s.hsla(s.at.text_color, color_to_hsla(palette.text, None));
      });
   }
   #[cfg(all(windows, x86_desktop))]
   if !ghost {
      gpui::hover_background(
         &mut blob,
         &format!("sunbird-server-list-button-{id}"),
         color_to_hsla(palette.bg_surface.mix(palette.text, 0.10), None),
      );
   }
   #[cfg(not(all(windows, x86_desktop)))]
   let _ = id;
   Some(blob)
}

/// A line of label at [`FONT_PX`] semibold, wrapped at `wrap` when given.
fn label(text: &str, color: [f32; 4], wrap: Option<f32>, min_height: f32) -> Option<RawDiv> {
   let mut label = h_row(0.0, false)?;
   style_div(&mut label, |s| {
      if let Some(width) = wrap {
         s.length(s.at.size[0], gpui_px(width));
      }
      s.length(s.at.min_size[1], gpui_px(min_height));
      s.set(s.at.align_items, ALIGN_CENTER);
      s.set(s.at.justify_content, JUSTIFY_CENTER);
      s.length(s.at.font_size, gpui_px(FONT_PX));
      s.length(s.at.line_height, gpui_px(LINE_PX));
      s.hsla(s.at.text_color, color);
      if let Some(field) = s.at.font_weight {
         // `Some(FontWeight(weight))`, laid out as `Some(f32)`.
         s.float(field, SEMIBOLD);
      }
   });
   let mut text = str_to_any(text)?;
   push_any(&mut label, &mut text).then_some(label)
}

/// A count in the bottom-right corner of a button, like a folder's unread
/// badge.
fn badge(text: &str) -> Option<RawDiv> {
   let palette = sunbird_palette();
   let mut badge = label(text, color_to_hsla(palette.bg_code, Some(1.0)), None, BADGE_PX)?;
   style_div(&mut badge, |s| {
      s.set(s.at.position, gpui::POSITION_ABSOLUTE);
      let [_, right, bottom, _] = s.at.inset;
      s.lengths(&[right, bottom], gpui_px(0.0));
      s.length(s.at.min_size[0], gpui_px(BADGE_PX));
      s.length(s.at.size[1], gpui_px(BADGE_PX));
      s.lengths(&[s.at.padding[1], s.at.padding[3]], gpui_px(4.0));
      s.lengths(&s.at.corner_radii, gpui_px(BADGE_PX / 2.0));
      s.solid_background(color_to_hsla(palette.accent, Some(1.0)));
   });
   Some(badge)
}

/// A plugin's counts in one button, each an icon beside its number on its
/// own row, like Vencord's ServerListIndicators. A press on a row is that
/// count's press.
fn stack(group: &[Button], tune: &Tune) -> Option<RawDiv> {
   let color = color_to_hsla(sunbird_palette().text_muted, None);
   let mut blob = blob(group.first()?.id, tune.rail_blob, true, group.first()?.ghost, tune)?;
   for button in group {
      let mut row = h_row(ICON_GAP_PX, false)?;
      style_div(&mut row, |s| {
         s.set(s.at.align_items, ALIGN_CENTER);
         s.set(s.at.justify_content, JUSTIFY_CENTER);
      });
      if let Some(mut icon) = button
         .icon
         .and_then(|path| svg_any(path, gpui_px(LABELLED_ICON_PX), color))
      {
         push_any(&mut row, &mut icon);
      }
      row = push_div(row, label(button.label.trim(), color, None, LINE_PX)?);
      // The id is never 0, so the data pointer is never null.
      modal::listen_mouse_down(&mut row, button.id as *mut u8, &PRESS_VTBL);
      blob = push_div(blob, row);
   }
   Some(blob)
}

/// A button shaped like a server folder: its icon in the middle, with a
/// short label as a badge in the corner. A long label wraps inside the
/// blob's width.
fn pill(button: &Button, tune: &Tune) -> Option<RawDiv> {
   let mut parts = parts(&button.label, button.icon.is_some())?;
   let color = color_to_hsla(sunbird_palette().text_muted, None);
   let counted = is_count(button, tune);
   // A build that cannot draw SVGs shows the label alone, or nothing.
   let icon_px = if parts.text.is_some() && !counted { LABELLED_ICON_PX } else { tune.rail_icon };
   let mut icon = button
      .icon
      .and_then(|path| svg_any(path, gpui_px(icon_px), color));
   if icon.is_none() {
      parts.icon = false;
      parts.text?;
   }
   let badged = parts.icon && counted;
   let layout = if badged {
      Layout {
         width:   tune.rail_blob,
         stacked: false,
         wrap:    None,
      }
   } else {
      layout(&parts, tune.rail_blob)
   };
   let mut pill = blob(button.id, layout.width, layout.stacked, button.ghost, tune)?;
   if !layout.stacked && parts.icon && parts.text.is_some() && !badged {
      style_div(&mut pill, |s| s.length(s.at.gap[0], gpui_px(ICON_GAP_PX)));
   }
   if let Some(icon) = icon.as_mut()
      && !push_any(&mut pill, icon)
   {
      return None;
   }
   if let Some(text) = parts.text {
      pill = if badged {
         push_div(pill, badge(text)?)
      } else {
         // A label of more lines makes the button taller.
         let height = if layout.stacked { LINE_PX } else { LABEL_MIN_PX };
         push_div(pill, label(text, color, layout.wrap, height)?)
      };
   }
   // The id is never 0, so the data pointer is never null.
   modal::listen_mouse_down(&mut pill, button.id as *mut u8, &PRESS_VTBL);
   Some(pill)
}

/// A press on a button. It is zero-sized, so the button's id rides in its data
/// pointer, which GPUI never reads or frees.
static PRESS_VTBL: RcFnVtbl = RcFnVtbl {
   drop_in_place: noop_drop as *const c_void,
   size:          0,
   align:         1,
   call_once:     press as *const c_void,
   call_mut:      press as *const c_void,
   call:          press as *const c_void,
   extra:         ptr::null(),
};

const unsafe extern "C" fn noop_drop(_data: *mut u8) {}

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn press(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      if phase == modal::PHASE_BUBBLE
         && modal::hovered(hitbox, window)
         && let Some(tx) = worker()
      {
         let _ = tx.send(data as u64);
      }
   });
}

/// The thread that runs presses, kept only once it started.
fn worker() -> Option<&'static mpsc::Sender<u64>> {
   static WORKER: OnceLock<mpsc::Sender<u64>> = OnceLock::new();
   static STARTING: Mutex<()> = Mutex::new(());
   if let Some(tx) = WORKER.get() {
      return Some(tx);
   }
   let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(tx) = WORKER.get() {
      return Some(tx);
   }
   let (tx, rx) = mpsc::channel::<u64>();
   let spawned = std::thread::Builder::new()
      .name("sunbird-server-list".to_owned())
      .spawn(move || {
         while let Ok(id) = rx.recv() {
            if id & phoenix_runtime::wasm::OWNED != 0 {
               phoenix_runtime::wasm_button_pressed(id);
            } else if let Some(engine) = phoenix_runtime::engine() {
               js::ui::press_server_list_button(&engine, id);
            }
         }
      });
   match spawned {
      Ok(_) => Some(WORKER.get_or_init(|| tx)),
      Err(err) => {
         log::warn!("server list: no thread for button presses: {err}");
         None
      },
   }
}

#[cfg(test)]
mod tests {
   use super::{
      BUTTON_PX,
      Button,
      Tune,
      is_count,
      ICON_GAP_PX,
      LABELLED_ICON_PX,
      Layout,
      PAD_X_PX,
      Parts,
      layout,
      parts,
      text_px,
   };

   fn laid(label: &str, icon: bool) -> Layout {
      layout(&parts(label, icon).expect("the button shows something"), BUTTON_PX)
   }

   fn counted(label: &str, icon: bool) -> bool {
      let button = Button {
         id:    1,
         label: label.to_owned(),
         icon:  icon.then_some("icon"),
         name:  "plugin".to_owned(),
         ghost: false,
      };
      is_count(&button, &Tune::default())
   }

   #[test]
   fn short_counts_with_an_icon_become_badges() {
      for count in ["1", "13", "115", "8888"] {
         assert!(counted(count, true), "{count}");
      }
      assert!(!counted("13", false));
      assert!(!counted("", true));
      assert!(!counted("27 online", true));
   }

   #[test]
   fn big_counts_fit_beside_their_icon_in_a_server_icons_width() {
      for count in ["12", "27", "115", "200", "999", "8888"] {
         let layout = laid(count, true);
         assert!(!layout.stacked && layout.wrap.is_none(), "{count}: {layout:?}");
         assert!(layout.width <= BUTTON_PX, "{count}: {layout:?}");
         let content = LABELLED_ICON_PX + ICON_GAP_PX + text_px(count);
         assert!(PAD_X_PX.mul_add(2.0, content) <= layout.width, "{count}: {content}");
      }
   }

   #[test]
   fn a_longer_count_moves_under_its_icon() {
      for count in ["10000", "12,345"] {
         let layout = laid(count, true);
         assert!(layout.stacked && layout.wrap.is_none(), "{count}: {layout:?}");
      }
   }

   #[test]
   fn words_wrap_inside_the_blob_instead_of_widening_it() {
      for label in ["27 online", "115 servers", "26 online 115 servers", "999 online now"] {
         let layout = laid(label, false);
         assert!((layout.width - BUTTON_PX).abs() < f32::EPSILON, "{label}: {layout:?}");
         assert_eq!(layout.wrap, Some(PAD_X_PX.mul_add(-2.0, BUTTON_PX)), "{label}");
      }
   }

   #[test]
   fn every_pill_has_the_blob_width() {
      for label in ["", "1", "15", "999 online", "a very long label from a plugin"] {
         for icon in [true, false] {
            if parts(label, icon).is_some() {
               let width = laid(label, icon).width;
               assert!((width - BUTTON_PX).abs() < f32::EPSILON, "{label}: {width}");
            }
         }
      }
   }

   #[test]
   fn a_blank_label_never_becomes_text() {
      assert_eq!(parts("", true), Some(Parts {
         icon: true,
         text: None,
      }));
      assert_eq!(parts("   ", true), Some(Parts {
         icon: true,
         text: None,
      }));
   }

   #[test]
   fn a_button_with_nothing_to_show_is_not_drawn() {
      assert_eq!(parts("", false), None);
      assert_eq!(parts(" \t", false), None);
   }

   #[test]
   fn a_label_is_trimmed_and_kept_beside_the_icon() {
      assert_eq!(parts(" Search ", true), Some(Parts {
         icon: true,
         text: Some("Search"),
      }));
      assert_eq!(parts("3", false), Some(Parts {
         icon: false,
         text: Some("3"),
      }));
   }
}
