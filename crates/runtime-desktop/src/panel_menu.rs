//! Tooltips and right-click menus for the plugin buttons in the account row,
//! as TestCord gives them: the button's label over it once the pointer rests
//! there `tooltip_delay` ms ([`crate::panel_tune`]), and on a right click a
//! menu of the owning plugin's switches, its settings page, and turning it
//! off. Both draw in the workspace overlays ([`crate::modal`]), over
//! everything else, in the theme's own menu colors.
//!
//! The pointer is followed with a mouse-move listener on each button
//! ([`phoenix_sigs::locate::scroll::mouse_move`]); GPUI sends no move once
//! the pointer leaves the window, so a timer also hides the tooltip when the
//! system cursor moves without the window seeing it.

use std::{
   collections::HashMap,
   ffi::c_void,
   panic,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU64,
         Ordering,
      },
   },
   time::Duration,
};

use phoenix_runtime::{
   Chosen,
   Control,
   PluginInfo,
};
use phoenix_sigs::locate::scroll::MouseMove;

use crate::{
   gpui::{
      self,
      POSITION_ABSOLUTE,
      RawDiv,
      RcFnVtbl,
      gpui_px,
      h_row,
      push_any,
      push_div,
      raw_div,
      str_to_any,
      style_div,
      v_stack,
   },
   mana_theme,
   modal,
};


const ALIGN_CENTER: u8 = 4;
/// `JustifyContent::FlexEnd`: a column's content sits at its bottom.
const JUSTIFY_END: u8 = 3;
const WHITE_SPACE_NOWRAP: u8 = 1;
const CURSOR_POINTING_HAND: u8 = 5;
const SEMIBOLD: f32 = 600.0;
const MEDIUM: f32 = 500.0;

/// How far the tooltip and the menu sit above the button.
const GAP_PX: f32 = 8.0;
/// The tooltip's widest, which it centres in over the button.
const TOOLTIP_MAX_PX: f32 = 320.0;
/// The menu's width, as Discord's own menus by the account row.
const MENU_PX: f32 = 220.0;
/// Room kept between the overlay and the window's left side.
const EDGE_PX: f32 = 8.0;
/// The most switches one menu lists, so a long plugin still fits above
/// the row.
const MOST_SWITCHES: usize = 14;

static MOVES: OnceLock<MouseMove> = OnceLock::new();

pub fn install(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::get("scroll::mouse_move", || {
      phoenix_sigs::locate::scroll::mouse_move(ix)
   }) {
      Ok(moves) => {
         let _ = MOVES.set(moves);
      },
      Err(err) => log::warn!("panel menu: {err}, account buttons keep Mana's tooltips"),
   }
}

/// Whether the account buttons can get these tooltips and menus.
pub fn ready() -> bool {
   MOVES.get().is_some()
}

/// The owning plugin and label of each account button drawn, by id.
static BUTTONS: Mutex<Option<HashMap<u64, (String, String)>>> = Mutex::new(None);

/// The button the pointer rests on.
#[derive(Clone, Debug, PartialEq)]
struct Hover {
   id:     u64,
   /// Left, top, width and height in window pixels.
   bounds: [f32; 4],
   since:  u64,
   /// When a move last reached the button, and where the system cursor was.
   moved:  u64,
   cursor: Option<[i32; 2]>,
}

static HOVER: Mutex<Option<Hover>> = Mutex::new(None);
/// Counts hovers, so a timer left from an earlier one does nothing.
static HOVERS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq)]
enum Act {
   Switch { key: String, on: bool },
   Settings,
   TurnOff,
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
   label: String,
   act:   Act,
}

#[derive(Clone, Debug)]
struct Menu {
   owner:  String,
   title:  String,
   bounds: [f32; 4],
   rows:   Vec<Row>,
}

static MENU: Mutex<Option<Menu>> = Mutex::new(None);
/// A press reached the card, so the scrim under it keeps the menu open.
static PRESS_IN_CARD: AtomicBool = AtomicBool::new(false);

fn lock<T>(slot: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
   slot.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Follows the pointer over `div`, the account button `id` of plugin
/// `owner` labeled `label`. Runs each frame the button is built.
pub fn track(div: &mut RawDiv, id: u64, owner: &str, label: &str) {
   let Some(moves) = MOVES.get() else {
      return;
   };
   lock(&BUTTONS)
      .get_or_insert_with(HashMap::new)
      .insert(id, (owner.to_owned(), label.to_owned()));
   let Some(interactivity) = modal::interactivity(div) else {
      return;
   };
   // SAFETY: `interactivity` is the div's live `Interactivity`, and `push` is
   // Discord's own push for its mouse-move listeners. The listener is
   // zero-sized, so GPUI never reads or frees its data, the button's id,
   // which is never 0.
   unsafe {
      crate::gpui::push_listener(
         moves.push,
         interactivity.add(moves.listeners).cast::<c_void>(),
         id as *mut u8,
         &raw const MOVE_VTBL,
      );
   }
}

static MOVE_VTBL: RcFnVtbl = RcFnVtbl::zst(on_move as *const c_void);

/// The left, top, width and height of `hitbox` in window pixels.
///
/// # Safety
/// `hitbox` is the live `&Hitbox` GPUI handed a mouse listener.
pub unsafe fn bounds_of(hitbox: *const c_void) -> Option<[f32; 4]> {
   let moves = MOVES.get()?;
   // SAFETY: per this function's contract, at the offset `sigs` decoded.
   let bounds = unsafe {
      hitbox
         .cast::<u8>()
         .add(moves.hitbox_bounds)
         .cast::<[f32; 4]>()
         .read_unaligned()
   };
   bounds.iter().all(|v| v.is_finite()).then_some(bounds)
}

fn inside([x, y]: [f32; 2], [left, top, width, height]: [f32; 4]) -> bool {
   (left..left + width).contains(&x) && (top..top + height).contains(&y)
}

/// A mouse move anywhere in the window, heard by each account button.
/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn on_move(
   data: *const u8,
   event: *const u8,
   phase: u8,
   hitbox: *const c_void,
   _window: *const c_void,
   _app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      let Some(moves) = MOVES.get().filter(|_| phase == modal::PHASE_CAPTURE) else {
         return;
      };
      let id = data as u64;
      // SAFETY: GPUI passes the live event and the button's hitbox, read at
      // the offsets `sigs` decoded.
      let (position, bounds) = unsafe {
         (
            event
               .add(moves.position)
               .cast::<[f32; 2]>()
               .read_unaligned(),
            bounds_of(hitbox),
         )
      };
      let Some(bounds) = bounds else {
         return;
      };
      let now = gpui::now_ms();
      let mut hover = lock(&HOVER);
      let held = hover.as_ref().is_some_and(|held| held.id == id);
      if inside(position, bounds) {
         if lock(&MENU).is_some() {
            return;
         }
         if held {
            if let Some(held) = hover.as_mut() {
               held.bounds = bounds;
               held.moved = now;
               held.cursor = cursor();
            }
            return;
         }
         let had = hover.is_some();
         *hover = Some(Hover {
            id,
            bounds,
            since: now,
            moved: now,
            cursor: cursor(),
         });
         drop(hover);
         watch(HOVERS.fetch_add(1, Ordering::AcqRel) + 1);
         if had {
            modal::refresh_overlays();
         }
      } else if held {
         *hover = None;
         drop(hover);
         HOVERS.fetch_add(1, Ordering::AcqRel);
         modal::refresh_overlays();
      }
   });
}

/// Draws the tooltip of hover `count` once its delay passes, and hides it
/// when the system cursor moves without the window hearing of it, as when
/// it left the window.
fn watch(count: u64) {
   let delay = u64::from(crate::panel_tune::get().tooltip_delay);
   let _ = std::thread::Builder::new()
      .name("sunbird-panel-tooltip".to_owned())
      .spawn(move || {
         std::thread::sleep(Duration::from_millis(delay));
         if HOVERS.load(Ordering::Acquire) != count {
            return;
         }
         modal::refresh_overlays();
         loop {
            std::thread::sleep(Duration::from_millis(150));
            if HOVERS.load(Ordering::Acquire) != count {
               return;
            }
            let mut hover = lock(&HOVER);
            let Some(held) = hover.as_ref() else {
               return;
            };
            let quiet = gpui::now_ms().saturating_sub(held.moved) > 150;
            let now = cursor();
            if quiet && now.is_some() && held.cursor.is_some() && now != held.cursor {
               *hover = None;
               drop(hover);
               modal::refresh_overlays();
               return;
            }
         }
      });
}

/// The system cursor in screen pixels, read only.
#[cfg(windows)]
fn cursor() -> Option<[i32; 2]> {
   #[link(name = "user32")]
   unsafe extern "system" {
      fn GetCursorPos(point: *mut [i32; 2]) -> i32;
   }
   let mut point = [0_i32; 2];
   // SAFETY: `point` is a writable `POINT`, two `i32`s.
   (unsafe { GetCursorPos(&raw mut point) } != 0).then_some(point)
}

#[cfg(not(windows))]
const fn cursor() -> Option<[i32; 2]> {
   None
}

/// Hides the tooltip, as a press on a button does.
pub fn hide_tooltip() {
   if lock(&HOVER).take().is_some() {
      HOVERS.fetch_add(1, Ordering::AcqRel);
      modal::refresh_overlays();
   }
}

/// Opens the menu of account button `id` over `bounds`, from its right
/// click on the UI thread.
pub fn open(id: u64, bounds: [f32; 4]) {
   let Some((owner, _)) = lock(&BUTTONS)
      .as_ref()
      .and_then(|buttons| buttons.get(&id).cloned())
   else {
      return;
   };
   hide_tooltip();
   let plugins = phoenix_runtime::plugins();
   let Some(info) = plugins.iter().find(|plugin| plugin.name == owner) else {
      return;
   };
   *lock(&MENU) = Some(Menu {
      owner,
      title: title_of(info),
      bounds,
      rows: rows_for(info),
   });
   modal::refresh_overlays();
}

/// Closes the menu. False when none was open, for Escape to close what lies
/// under it instead.
pub fn close() -> bool {
   let open = lock(&MENU).take().is_some();
   if open {
      modal::refresh_overlays();
   }
   open
}

fn title_of(info: &PluginInfo) -> String {
   info
      .header
      .title
      .clone()
      .filter(|title| !title.trim().is_empty())
      .unwrap_or_else(|| info.name.clone())
}

/// The menu rows for `info`: each of its switches, then its settings page,
/// then turning it off.
fn rows_for(info: &PluginInfo) -> Vec<Row> {
   let mut rows: Vec<Row> = info
      .settings
      .iter()
      .filter_map(|setting| match setting.control {
         Control::Switch(on) => Some(Row {
            label: setting.title.clone(),
            act:   Act::Switch {
               key: setting.key.clone(),
               on,
            },
         }),
         _ => None,
      })
      .take(MOST_SWITCHES)
      .collect();
   rows.push(Row {
      label: "Plugin settings".to_owned(),
      act:   Act::Settings,
   });
   rows.push(Row {
      label: format!("Turn off {}", title_of(info)),
      act:   Act::TurnOff,
   });
   rows
}

/// What the overlays draw this frame: the open menu, else the tooltip once
/// its delay passed.
///
/// # Safety
/// `window` and `app` are Discord's live window and app during the
/// workspace's render.
pub unsafe fn build(window: *mut c_void, app: *mut c_void) -> Vec<RawDiv> {
   let menu = lock(&MENU).clone();
   if let Some(menu) = menu {
      modal::register_dismiss("sunbird-panel-menu", window, app);
      return [scrim(), menu_card(&menu)].into_iter().flatten().collect();
   }
   let hover = lock(&HOVER).clone();
   let Some(hover) = hover else {
      return Vec::new();
   };
   let delay = u64::from(crate::panel_tune::get().tooltip_delay);
   if gpui::now_ms().saturating_sub(hover.since) < delay {
      return Vec::new();
   }
   let label = lock(&BUTTONS)
      .as_ref()
      .and_then(|buttons| buttons.get(&hover.id).map(|(_, label)| label.clone()));
   label
      .filter(|label| !label.is_empty())
      .and_then(|label| tooltip(&label, hover.bounds))
      .into_iter()
      .collect()
}

/// The theme's menu colors, as Discord's own menus by the account row use.
struct Colors {
   back:   [f32; 4],
   border: [f32; 4],
   text:   [f32; 4],
   muted:  [f32; 4],
   hover:  [f32; 4],
   brand:  [f32; 4],
   danger: [f32; 4],
}

fn colors() -> Colors {
   let pal = mana_theme::sunbird_palette();
   let token = |name: &str, fallback| mana_theme::read_token(name).unwrap_or(fallback);
   let solid = |color| mana_theme::color_to_hsla(color, Some(1.0));
   Colors {
      back:   solid(token("background-surface-higher", pal.bg_surface)),
      border: solid(token("border-subtle", pal.border)),
      text:   solid(token("text-strong", pal.text)),
      muted:  solid(token("text-muted", pal.text_muted)),
      hover:  solid(token("background-mod-normal", pal.bg_surface.mix(pal.text, 0.10))),
      brand:  solid(token("background-brand", pal.accent)),
      danger: solid(token("text-feedback-critical", pal.danger)),
   }
}

fn text(label: &str, px: f32, color: [f32; 4], weight: f32) -> Option<RawDiv> {
   let mut div = raw_div()?;
   style_div(&mut div, |s| {
      s.length(s.at.font_size, gpui_px(px));
      s.length(s.at.line_height, gpui_px(px + 4.0));
      s.hsla(s.at.text_color, color);
      s.set(s.at.white_space, WHITE_SPACE_NOWRAP);
      if let Some(field) = s.at.font_weight {
         s.float(field, weight);
      }
   });
   let mut text = str_to_any(label)?;
   push_any(&mut div, &mut text).then_some(div)
}

/// The column the tooltip centres in over a button at `bounds`: its left,
/// width, and height down to `GAP_PX` above the button.
fn tooltip_column([left, top, width, _]: [f32; 4]) -> [f32; 3] {
   let centre = left + width / 2.0;
   let half = (TOOLTIP_MAX_PX / 2.0).min(centre - EDGE_PX).max(width / 2.0);
   [centre - half, half * 2.0, (top - GAP_PX).max(0.0)]
}

/// The menu's left and its column's height over a button at `bounds`.
fn menu_column([left, top, _, _]: [f32; 4]) -> [f32; 2] {
   [left.max(EDGE_PX), (top - GAP_PX).max(0.0)]
}

/// A column from the window's top down to `height`, `width` wide from
/// `left`, holding its content at its bottom.
fn column(left: f32, width: f32, height: f32, centre: bool) -> Option<RawDiv> {
   let mut column = v_stack(0.0)?;
   style_div(&mut column, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px(0.0));
      s.length(s.at.inset[3], gpui_px(left));
      s.length(s.at.size[0], gpui_px(width));
      s.length(s.at.size[1], gpui_px(height));
      s.set(s.at.justify_content, JUSTIFY_END);
      if centre {
         s.set(s.at.align_items, ALIGN_CENTER);
      }
   });
   Some(column)
}

fn tooltip(label: &str, bounds: [f32; 4]) -> Option<RawDiv> {
   let colors = colors();
   let [left, width, height] = tooltip_column(bounds);
   let column = column(left, width, height, true)?;
   let mut pill = raw_div()?;
   style_div(&mut pill, |s| {
      s.length(s.at.padding[0], gpui_px(8.0));
      s.length(s.at.padding[2], gpui_px(8.0));
      s.length(s.at.padding[1], gpui_px(12.0));
      s.length(s.at.padding[3], gpui_px(12.0));
      s.lengths(&s.at.corner_radii, gpui_px(8.0));
      s.lengths(&s.at.border_widths, gpui_px(1.0));
      s.hsla(s.at.border_color, colors.border);
      s.solid_background(colors.back);
      s.float(s.at.flex_shrink, 0.0);
   });
   let pill = push_div(pill, text(label, 14.0, colors.text, SEMIBOLD)?);
   Some(push_div(column, pill))
}

/// The whole window under the menu: a press outside the menu closes it,
/// and nothing under it sees the press.
fn scrim() -> Option<RawDiv> {
   let mut scrim = raw_div()?;
   style_div(&mut scrim, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      for side in s.at.inset {
         s.length(side, gpui_px(0.0));
      }
   });
   modal::listen_mouse_down(&mut scrim, std::ptr::dangling_mut::<u8>(), &SCRIM_VTBL);
   Some(scrim)
}

fn menu_card(menu: &Menu) -> Option<RawDiv> {
   let colors = colors();
   let [left, height] = menu_column(menu.bounds);
   let column = column(left, MENU_PX, height, false)?;
   let mut card = v_stack(2.0)?;
   style_div(&mut card, |s| {
      s.lengths(&s.at.padding, gpui_px(8.0));
      s.lengths(&s.at.corner_radii, gpui_px(8.0));
      s.lengths(&s.at.border_widths, gpui_px(1.0));
      s.hsla(s.at.border_color, colors.border);
      s.solid_background(colors.back);
      s.float(s.at.flex_shrink, 0.0);
   });
   modal::listen_mouse_down(&mut card, std::ptr::dangling_mut::<u8>(), &CARD_VTBL);
   let mut heading = raw_div()?;
   style_div(&mut heading, |s| {
      s.length(s.at.padding[0], gpui_px(4.0));
      s.length(s.at.padding[2], gpui_px(6.0));
      s.length(s.at.padding[1], gpui_px(8.0));
      s.length(s.at.padding[3], gpui_px(8.0));
   });
   heading = push_div(
      heading,
      text(&menu.title.to_uppercase(), 12.0, colors.muted, SEMIBOLD)?,
   );
   card = push_div(card, heading);
   let switches = menu
      .rows
      .iter()
      .filter(|row| matches!(row.act, Act::Switch { .. }))
      .count();
   for (index, row) in menu.rows.iter().enumerate() {
      if index == switches && switches > 0 {
         card = push_div(card, separator(&colors)?);
      }
      card = push_div(card, menu_row(menu, index, row, &colors)?);
   }
   Some(push_div(column, card))
}

fn separator(colors: &Colors) -> Option<RawDiv> {
   let mut gap = raw_div()?;
   style_div(&mut gap, |s| {
      s.length(s.at.padding[0], gpui_px(4.0));
      s.length(s.at.padding[2], gpui_px(4.0));
      s.length(s.at.padding[1], gpui_px(8.0));
      s.length(s.at.padding[3], gpui_px(8.0));
   });
   let mut line = raw_div()?;
   style_div(&mut line, |s| {
      s.length(s.at.size[0], gpui::W_FULL);
      s.length(s.at.size[1], gpui_px(1.0));
      s.solid_background(colors.border);
   });
   Some(push_div(gap, line))
}

fn menu_row(menu: &Menu, index: usize, row: &Row, colors: &Colors) -> Option<RawDiv> {
   let mut cell = h_row(8.0, true)?;
   style_div(&mut cell, |s| {
      s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
      s.length(s.at.padding[0], gpui_px(6.0));
      s.length(s.at.padding[2], gpui_px(6.0));
      s.length(s.at.padding[1], gpui_px(8.0));
      s.length(s.at.padding[3], gpui_px(8.0));
      s.length(s.at.min_size[1], gpui_px(32.0));
      s.set(s.at.align_items, ALIGN_CENTER);
      s.lengths(&s.at.corner_radii, gpui_px(4.0));
   });
   #[cfg(x86_desktop)]
   {
      let id = format!("sunbird-panel-menu-{}-{index}", menu.owner);
      let _ = gpui::hover_style(&mut cell, &id, |s| s.solid_background(colors.hover));
   }
   #[cfg(not(x86_desktop))]
   let _ = (menu, colors.hover);
   let color = if row.act == Act::TurnOff {
      colors.danger
   } else {
      colors.text
   };
   cell = push_div(cell, text(&row.label, 14.0, color, MEDIUM)?);
   if let Act::Switch { on, .. } = row.act {
      cell = push_div(cell, check(on, colors)?);
   }
   // Index plus one rides in the data pointer, never null.
   modal::listen_mouse_down(&mut cell, (index + 1) as *mut u8, &ROW_VTBL);
   Some(cell)
}

/// A checkbox like Discord's menu checkboxes: filled with the brand color
/// and ticked while on, an outline while off.
fn check(on: bool, colors: &Colors) -> Option<RawDiv> {
   let mut boxed = h_row(0.0, false)?;
   style_div(&mut boxed, |s| {
      s.length(s.at.size[0], gpui_px(18.0));
      s.length(s.at.size[1], gpui_px(18.0));
      s.float(s.at.flex_shrink, 0.0);
      s.set(s.at.align_items, ALIGN_CENTER);
      s.set(s.at.justify_content, 4);
      s.lengths(&s.at.corner_radii, gpui_px(4.0));
      if on {
         s.solid_background(colors.brand);
      } else {
         s.lengths(&s.at.border_widths, gpui_px(1.5));
         s.hsla(s.at.border_color, colors.muted);
      }
   });
   if on {
      boxed = push_div(boxed, text("✓", 12.0, colors.back, SEMIBOLD)?);
   }
   Some(boxed)
}

static SCRIM_VTBL: RcFnVtbl = RcFnVtbl::zst(scrim_press as *const c_void);
static CARD_VTBL: RcFnVtbl = RcFnVtbl::zst(card_press as *const c_void);
static ROW_VTBL: RcFnVtbl = RcFnVtbl::zst(row_press as *const c_void);

/// GPUI dispatches a press back to front in the capture phase, then front to
/// back in the bubble phase, so the card bubbles before the scrim under it,
/// as `modal::scrim_press` relies on too.
unsafe fn scrim_press(
   _data: *const u8,
   _event: *const c_void,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      if phase == modal::PHASE_CAPTURE {
         PRESS_IN_CARD.store(false, Ordering::Relaxed);
         return;
      }
      if phase != modal::PHASE_BUBBLE || !modal::hovered(hitbox, window) {
         return;
      }
      // SAFETY: GPUI passes the live `&mut App`.
      unsafe { modal::stop_propagation(app) };
      if !PRESS_IN_CARD.swap(false, Ordering::Relaxed) {
         close();
      }
   });
}

unsafe fn card_press(
   _data: *const u8,
   _event: *const c_void,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      if phase == modal::PHASE_BUBBLE && modal::hovered(hitbox, window) {
         PRESS_IN_CARD.store(true, Ordering::Relaxed);
      }
   });
}

unsafe fn row_press(
   data: *const u8,
   _event: *const c_void,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      if phase != modal::PHASE_BUBBLE || !modal::hovered(hitbox, window) {
         return;
      }
      // SAFETY: GPUI passes the live `&mut App`.
      unsafe { modal::stop_propagation(app) };
      let index = (data as usize).wrapping_sub(1);
      let Some(menu) = lock(&MENU).take() else {
         return;
      };
      modal::refresh_overlays();
      let Some(row) = menu.rows.get(index).cloned() else {
         return;
      };
      run(&menu.owner, row.act);
   });
}

/// Does what a menu row says, its plugin calls off the UI thread.
fn run(owner: &str, act: Act) {
   if act == Act::Settings {
      gpui::open_sunbird_settings(Some(owner));
      return;
   }
   let owner = owner.to_owned();
   let _ = std::thread::Builder::new()
      .name("sunbird-panel-menu".to_owned())
      .spawn(move || {
         match act {
            Act::Switch { key, on } => phoenix_runtime::set_setting(&owner, &key, Chosen::Switch(!on)),
            Act::TurnOff => phoenix_runtime::set_enabled(&owner, false),
            Act::Settings => {},
         }
      });
}

#[cfg(test)]
mod tests {
   use phoenix_runtime::{
      Control,
      Header,
      PluginInfo,
      Setting,
   };

   use super::{
      Act,
      EDGE_PX,
      GAP_PX,
      MOST_SWITCHES,
      TOOLTIP_MAX_PX,
      inside,
      menu_column,
      rows_for,
      title_of,
      tooltip_column,
   };

   fn setting(key: &str, control: Control) -> Setting {
      Setting {
         key: key.to_owned(),
         title: format!("Title {key}"),
         description: None,
         control,
         multiline: false,
      }
   }

   fn plugin(settings: Vec<Setting>, title: Option<&str>) -> PluginInfo {
      PluginInfo {
         name: "hc-fake-voice".to_owned(),
         state: phoenix_runtime::PluginState::On,
         installed: true,
         header: Header {
            title: title.map(str::to_owned),
            ..Header::default()
         },
         settings,
         permissions: Vec::new(),
      }
   }

   #[test]
   fn the_menu_lists_switches_then_settings_then_turn_off() {
      let info = plugin(
         vec![
            setting("fakeMute", Control::Switch(true)),
            setting("muteKeys", Control::Text("ctrl+j".to_owned())),
            setting("fakeDeafen", Control::Switch(false)),
         ],
         Some("Fake Voice"),
      );
      let rows = rows_for(&info);
      assert_eq!(rows.len(), 4);
      assert_eq!(rows[0].act, Act::Switch { key: "fakeMute".to_owned(), on: true });
      assert_eq!(rows[1].act, Act::Switch { key: "fakeDeafen".to_owned(), on: false });
      assert_eq!(rows[2].act, Act::Settings);
      assert_eq!(rows[2].label, "Plugin settings");
      assert_eq!(rows[3].act, Act::TurnOff);
      assert_eq!(rows[3].label, "Turn off Fake Voice");
   }

   #[test]
   fn a_plugin_without_switches_still_gets_settings_and_turn_off() {
      let rows = rows_for(&plugin(Vec::new(), None));
      assert_eq!(rows.iter().map(|row| &row.act).collect::<Vec<_>>(), [
         &Act::Settings,
         &Act::TurnOff
      ]);
      assert_eq!(rows[1].label, "Turn off hc-fake-voice");
   }

   #[test]
   fn a_long_plugin_lists_at_most_the_cap() {
      let many = (0..30)
         .map(|n| setting(&format!("s{n}"), Control::Switch(false)))
         .collect();
      assert_eq!(rows_for(&plugin(many, None)).len(), MOST_SWITCHES + 2);
   }

   #[test]
   fn a_blank_title_falls_back_to_the_name() {
      assert_eq!(title_of(&plugin(Vec::new(), Some("  "))), "hc-fake-voice");
   }

   #[test]
   fn the_tooltip_centres_over_its_button() {
      let [left, width, height] = tooltip_column([300.0, 900.0, 32.0, 32.0]);
      assert!((left + width / 2.0 - 316.0).abs() < 0.01);
      assert!((width - TOOLTIP_MAX_PX).abs() < 0.01);
      assert!((height - (900.0 - GAP_PX)).abs() < 0.01);
   }

   #[test]
   fn the_tooltip_stays_off_the_window_side() {
      let [left, width, _] = tooltip_column([20.0, 900.0, 32.0, 32.0]);
      assert!(left >= EDGE_PX - 0.01);
      assert!((left + width / 2.0 - 36.0).abs() < 0.01);
   }

   #[test]
   fn the_menu_opens_at_its_button_inside_the_window() {
      assert_eq!(menu_column([120.0, 900.0, 32.0, 32.0]), [120.0, 900.0 - GAP_PX]);
      assert_eq!(menu_column([2.0, 4.0, 32.0, 32.0]), [EDGE_PX, 0.0]);
   }

   #[test]
   fn inside_takes_the_left_top_edges_only() {
      let bounds = [10.0, 10.0, 20.0, 20.0];
      assert!(inside([10.0, 10.0], bounds));
      assert!(inside([29.9, 29.9], bounds));
      assert!(!inside([30.0, 15.0], bounds));
      assert!(!inside([9.9, 15.0], bounds));
   }
}
