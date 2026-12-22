//! Panels plugins add to the user area above the account row
//! (`phoenix.ui.addUserPanel`, and `ui.add-user-panel` for wasm plugins): an
//! image beside a title over a subtitle, a progress bar and a row of buttons.
//!
//! The detour on the user panel render only marks the thread while the render
//! runs. The render names its panel stack `user-panels` through `Div::id`, and
//! the composer's `Div::id` detour hands that div to [`join`], which puts a
//! spacer per panel first in it. The account area's background is a later
//! child that paints over the whole stack, so the panels themselves go in at
//! the render's last call, which wraps the finished stack: [`wrap_detour`]
//! appends them there, laid over their spacers.

use std::{
   cell::{
      Cell,
      RefCell,
   },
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
      mpsc,
   },
};

use phoenix_hook::image::Image;

use crate::{
   accessories,
   gpui::{
      RawAnyElement,
      RawDiv,
      RcFnVtbl,
      W_FULL,
      div_any,
      gpui_px,
      gpui_rems,
      zoomed,
      h_row,
      image_any,
      push_any,
      push_div,
      raw_div,
      str_to_any,
      style_div,
      svg_any,
      text_block,
      v_stack,
   },
   js,
   mana_theme,
   modal,
};

/// The id the user panel render gives its panel stack.
pub const ANCHOR: &[u8] = b"user-panels";

/// A button on a plugin panel: its icon, else its label.
pub struct Button {
   pub id:     u64,
   pub label:  String,
   /// The SVG the plugin passed as its icon, registered for drawing.
   pub icon:   Option<&'static str>,
   /// Drawn in the theme's accent color, like a toggle that is on.
   pub active: bool,
}

/// A bar filled to `value` (0 to 1), with `start` and `end` under its ends.
pub struct Progress {
   pub value: f32,
   pub start: String,
   pub end:   String,
}

/// A plugin panel as the render draws it.
pub struct Panel {
   pub id:       u64,
   /// A URL drawn square before the title and subtitle, as tall as both.
   pub image:    Option<String>,
   pub title:    String,
   pub subtitle: String,
   pub progress: Option<Progress>,
   pub buttons:  Vec<Button>,
}

static PANELS: Mutex<Vec<Panel>> = Mutex::new(Vec::new());
/// The first draw with something of ours in it is logged once.
static TOLD: std::sync::Once = std::sync::Once::new();

type RenderFn = unsafe extern "C" fn(usize, usize, usize, usize, usize) -> usize;

static ORIG: OnceLock<RenderFn> = OnceLock::new();

/// The wrap call's target: the return slot, the finished stack `Div`, and an
/// `Rc` it clones.
type WrapFn = unsafe extern "C" fn(usize, *mut u8, usize) -> usize;

static WRAP: OnceLock<WrapFn> = OnceLock::new();
/// Where the wrap call returns to, which tells it from the wrapper's other
/// callers on arm64.
#[cfg(arm64_desktop)]
static WRAP_RETURN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

thread_local! {
   /// Whether this thread is inside the user panel render.
   static IN_PANEL: Cell<bool> = const { Cell::new(false) };
   /// The panels [`join`] made room for in this render, which [`wrap_detour`]
   /// appends once Discord's children are in.
   static CARDS: RefCell<Vec<RawDiv>> = const { RefCell::new(Vec::new()) };
   /// The Quest bar Discord rendered in this pass, held for [`wrap_detour`]
   /// to draw at the top of the stack.
   static QUEST: RefCell<Vec<RawAnyElement>> = const { RefCell::new(Vec::new()) };
   /// Whether the last pass drew a Quest bar, so [`join`] makes its room.
   static QUEST_SEEN: Cell<bool> = const { Cell::new(false) };
}

/// Buttons sit 1.25rem wide with 1.25rem between them, like the chat bar's.
const ICON_REMS: f32 = 1.25;
/// `CursorStyle::PointingHand`.
const CURSOR_POINTING_HAND: u8 = 5;
/// `AlignItems::Center`.
const ALIGN_CENTER: u8 = 4;
const POSITION_ABSOLUTE: u8 = 1;
const OVERFLOW_HIDDEN: u8 = 2;
const DISPLAY_NONE: u8 = 3;
const WHITE_SPACE_NOWRAP: u8 = 1;
/// A panel's padding and line, its title over its subtitle, and the gap before
/// each part after them, in px at Discord's 100% zoom. Spacers hold this much
/// room, so the parts have fixed heights, all in rems ([`zoomed`]): Mana's text
/// follows the rem size, and at a larger text size a px room clipped its
/// second line.
const FRAME_PX: f32 = 17.0;
const TEXT_PX: f32 = 38.0;
/// What each line after the first adds to the title and to the subtitle (a
/// plugin breaks long text with `\n`, which GPUI's text layout honors).
const TITLE_LINE_PX: f32 = 20.0;
const SUBTITLE_LINE_PX: f32 = 18.0;
const GAP_PX: f32 = 6.0;
const PROGRESS_PX: f32 = 24.0;
const BAR_PX: f32 = 4.0;
const BUTTONS_PX: f32 = 28.0;
/// The image is as tall as the title and subtitle, with a little room and
/// rounding.
const IMAGE_GAP_PX: f32 = 8.0;
const IMAGE_RADIUS_PX: f32 = 4.0;
const PAD_PX: f32 = 8.0;
/// The account buttons' row wraps: `FlexWrap::Wrap`.
const FLEX_WRAP: u8 = 1;
/// An account button's box and the gap after it, both in px at 100% zoom:
/// 2rem boxes with 0.5rem between them.
const ACCOUNT_BOX_PX: f32 = 32.0;
const ACCOUNT_PITCH_PX: f32 = 40.0;
/// The room the Quest bar takes at the top of the stack, from its card on
/// screen: its padding around the icon and two text lines.
const QUEST_PX: f32 = 72.0;

/// How tall `panel` draws.
fn height(panel: &Panel) -> f32 {
   let extra =
      |text: &str| f32::from(u16::try_from(text.matches('\n').count()).unwrap_or(u16::MAX));
   let mut px = extra(&panel.subtitle).mul_add(
      SUBTITLE_LINE_PX,
      extra(&panel.title).mul_add(TITLE_LINE_PX, FRAME_PX + TEXT_PX),
   );
   if panel.progress.is_some() {
      px += GAP_PX + PROGRESS_PX;
   }
   if !panel.buttons.is_empty() {
      px += GAP_PX + BUTTONS_PX;
   }
   px
}

/// How many rows `count` account buttons wrap onto in the channel column:
/// each takes [`ACCOUNT_PITCH_PX`] with the card's padding and the rail's
/// inset off the measured sidebar width.
fn account_rows(count: usize) -> usize {
   let inner =
      (crate::sidebar::channel_width() - crate::sidebar::inset() - 2.0 * PAD_PX)
         .max(ACCOUNT_PITCH_PX);
   let per_row = ((inner + (ACCOUNT_PITCH_PX - ACCOUNT_BOX_PX)) / ACCOUNT_PITCH_PX)
      .floor()
      .max(1.0) as usize;
   count.div_ceil(per_row.max(1))
}

/// The room the account buttons' row takes: its padding and 1 px line around
/// `rows` button boxes with the gap between them.
fn account_height(rows: usize) -> f32 {
   let rows = rows.max(1) as f32;
   2.0 * PAD_PX + 1.0 + rows * ACCOUNT_BOX_PX + (rows - 1.0) * (ACCOUNT_PITCH_PX - ACCOUNT_BOX_PX)
}

/// Hooks the user panel render from [`crate::prepare`], after the composer
/// buttons hooked `Div::id`.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   if !crate::composer::buttons::ids_hooked() {
      log::warn!("user panel: Div::id is not hooked, plugin panels stay off");
      return;
   }
   // Without it the times, labels and icons never join their parents.
   if !crate::gpui::supports_push_any() {
      log::warn!("user panel: Div::child for elements was not found, plugin panels stay off");
      return;
   }
   let found = match crate::located::get("user_panel::user_panels", || {
      phoenix_sigs::locate::user_panel::user_panels(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("user panel: {err}, plugin panels stay off");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and `wrap_detour`
   // takes the wrap call's three arguments and returns its return slot.
   #[cfg(not(arm64_desktop))]
   let wrap = unsafe { image.hook_call(found.wrap, &[], wrap_detour as *const () as usize) };
   // SAFETY: as above, with the return address after the three arguments.
   #[cfg(arm64_desktop)]
   let wrap =
      unsafe { image.hook_sret_entry(found.wrapper, wrap_detour as *const () as usize, Some(3)) };
   let wrap = match wrap {
      Ok(target) => target,
      Err(err) => {
         log::warn!("user panel: wrap call: {err}, plugin panels stay off");
         return;
      },
   };
   #[cfg(arm64_desktop)]
   WRAP_RETURN.store(found.wrap + 4, std::sync::atomic::Ordering::Release);
   // SAFETY: the hook returned the wrapper's original entry, which has
   // `WrapFn`'s signature.
   let _ = WRAP.set(unsafe { std::mem::transmute::<usize, WrapFn>(wrap) });
   // SAFETY: runs from `prepare` before Discord's threads, and `detour` takes
   // the render's five arguments and returns its return slot.
   let Some(orig) = (unsafe {
      crate::hook_sret::<RenderFn>(
         image,
         found.render,
         detour as *const () as usize,
         "user panel",
      )
   }) else {
      return;
   };
   let _ = ORIG.set(orig);
   spawn_ping_watch();
   log::info!("user panel: hooked the render @ {:#x}", found.render);
}

unsafe extern "C" fn detour(a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
   let orig = *ORIG.get().expect("the detour only runs once ORIG is set");
   let outer = IN_PANEL.replace(true);
   let cards = CARDS.take();
   // The render's last argument is `&mut App`, which `img` takes on newer
   // builds; keep it on this thread while the render and panel cards build.
   // SAFETY: forwards every argument to the render.
   let out = crate::gpui::with_app(ptr::with_exposed_provenance_mut(a4), || unsafe {
      orig(a0, a1, a2, a3, a4)
   });
   IN_PANEL.set(outer);
   if !CARDS.replace(cards).is_empty() {
      // A `Div` has no drop of its own here, so cards the wrap call never took leak.
      log::warn!("user panel: the render returned before its wrap call");
   }
   out
}

/// On arm64 the wrapper itself is hooked, and only its call from the render,
/// returning to `ret`, takes the panels.
unsafe extern "C" fn wrap_detour(slot: usize, stack: *mut u8, rc: usize, ret: usize) -> usize {
   let wrap = *WRAP.get().expect("the detour only runs once WRAP is set");
   #[cfg(arm64_desktop)]
   let ours = ret == WRAP_RETURN.load(std::sync::atomic::Ordering::Acquire);
   #[cfg(not(arm64_desktop))]
   let ours = {
      let _ = ret;
      true
   };
   if ours && crate::sidebar::collapsed() && !stack.is_null() {
      // Discord sizes the panel from the sidebar's width and never lays its
      // row out narrower than the 264 px the resize handle allows, so at the
      // rail's width the mic, headset and gear spill over the message box.
      // SAFETY: as below, `stack` is the render's finished stack `Div`.
      unsafe {
         let mut div = stack.cast::<RawDiv>().read_unaligned();
         style_div(&mut div, |s| s.set(s.at.display, DISPLAY_NONE));
         stack.cast::<RawDiv>().write_unaligned(div);
      }
   }
   let mut cards = if ours { CARDS.take() } else { Vec::new() };
   if ours && !stack.is_null() {
      // The stack spans the rail and the channel column, so inset it (and the
      // cards laid over it) to the channel column. Collapsed keeps the
      // display none above and no inset.
      let inset = if crate::sidebar::collapsed() {
         0.0
      } else {
         crate::sidebar::inset()
      };
      let quest = quest_holder(inset);
      if quest.is_none() {
         QUEST_SEEN.set(false);
      }
      if inset > 0.0 {
         for card in &mut cards {
            style_div(card, |s| s.length(s.at.inset[3], gpui_px(inset)));
         }
      }
      // SAFETY: `stack` is the render's finished stack `Div`, which the locator
      // checked the wrap call takes, and gets back the div it becomes. Appended
      // after Discord's children, the panels paint over the account area's
      // background.
      // Discord's local need not be as aligned as `RawDiv`'s scratch buffer.
      unsafe {
         let mut div = stack.cast::<RawDiv>().read_unaligned();
         if inset > 0.0 {
            style_div(&mut div, |s| s.length(s.at.padding[3], gpui_px(inset)));
         }
         if let Some(quest) = quest {
            div = push_div(div, quest);
         }
         if let Some(row) = ping_row() {
            div = push_div(div, row);
         }
         div = cards.into_iter().fold(div, push_div);
         if let Some(below) = below_name() {
            div = push_div(div, below);
         }
         stack.cast::<RawDiv>().write_unaligned(div);
      }
   }
   // SAFETY: forwards the wrap call's own arguments.
   unsafe { wrap(slot, stack, rc) }
}

/// Where a name starts in the account row: its padding, the avatar and the
/// gap after it, at 100% zoom.
const NAME_LEAD_PX: f32 = 51.0;

/// The account panel's `after` rows (`phoenix.ui.patchView` on `PanelView`)
/// as the stack's last child, under the account row and lined up with the
/// name.
fn below_name() -> Option<RawDiv> {
   let mut row = crate::views::panel_after()?;
   let mut holder = raw_div()?;
   style_div(&mut holder, |s| {
      s.length(s.at.padding[3], zoomed(NAME_LEAD_PX));
      s.length(s.at.padding[2], zoomed(4.0));
   });
   push_any(&mut holder, &mut row).then_some(holder)
}

/// Whether the user panel render is hooked, so panels draw.
pub fn hooked() -> bool {
   ORIG.get().is_some()
}

/// Whether this thread is inside the user panel render.
pub fn inside() -> bool {
   IN_PANEL.get()
}

/// Takes the element at `out` (the Quest bar, rendered inside the user panel)
/// to draw at the top of the stack instead, leaving an empty element in its
/// place so its old slot collapses. False when nothing can be held.
///
/// # Safety
/// `out` holds a live `AnyElement`.
pub unsafe fn stash_quest(out: *mut RawAnyElement) -> bool {
   if !crate::gpui::supports_push_any() {
      return false;
   }
   let Some(empty) = raw_div().and_then(div_any) else {
      return false;
   };
   // SAFETY: the caller's guarantee.
   let element = unsafe { ptr::read(out) };
   QUEST.with_borrow_mut(|held| held.push(element));
   // SAFETY: the caller's guarantee, and `empty` is a whole element.
   unsafe { ptr::write(out, empty) };
   if !QUEST_SEEN.replace(true) {
      log::info!("user panel: quest bar held for the top of the stack");
   }
   true
}

/// The Quest bar held by [`stash_quest`], for [`wrap_detour`].
fn take_quest() -> Option<RawAnyElement> {
   QUEST.with_borrow_mut(|held| held.pop())
}

/// The held Quest bar in a holder laid over the top of the stack, inside the
/// channel column.
fn quest_holder(inset: f32) -> Option<RawDiv> {
   let mut element = take_quest()?;
   let mut holder = raw_div()?;
   style_div(&mut holder, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px(0.0));
      s.length(s.at.inset[1], gpui_px(0.0));
      s.length(s.at.inset[3], gpui_px(inset));
   });
   push_any(&mut holder, &mut element).then_some(holder)
}

/// The call ping the row under the account row draws, [`u32::MAX`] when
/// there is none, watched by [`spawn_ping_watch`].
static PING_MS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);
static PING_CONNECTED: std::sync::atomic::AtomicBool =
   std::sync::atomic::AtomicBool::new(false);

/// Polls libdiscord's `voice_state` so the render only reads atomics: the
/// ping under the name, refreshed as it moves, with a redraw when it does.
fn spawn_ping_watch() {
   let _ = std::thread::Builder::new()
      .name("sunbird-user-panel-ping".to_owned())
      .spawn(|| loop {
         std::thread::sleep(std::time::Duration::from_secs(2));
         let (mut next, mut connected) = (u32::MAX, false);
         if let Ok(reply) = phoenix_runtime::discord::command("voice_state", "{}")
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(&reply)
         {
            connected = value
               .get("connected")
               .and_then(serde_json::Value::as_bool)
               .unwrap_or(false)
               && value
                  .get("channel_id")
                  .is_some_and(|channel| !channel.is_null());
            if connected {
               #[expect(
                  clippy::cast_possible_truncation,
                  clippy::cast_sign_loss,
                  reason = "a ping is a small positive number of milliseconds"
               )]
               {
                  next = value
                     .get("ping_ms")
                     .and_then(serde_json::Value::as_f64)
                     .filter(|ping| ping.is_finite() && *ping >= 0.0)
                     .map_or(u32::MAX, |ping| ping.min(f64::from(u32::MAX)) as u32);
               }
            }
         }
         let was = PING_MS.swap(next, std::sync::atomic::Ordering::AcqRel);
         let was_connected =
            PING_CONNECTED.swap(connected, std::sync::atomic::Ordering::AcqRel);
         if was != next || was_connected != connected {
            accessories::invalidate_discord_windows();
         }
      });
}

/// The ping row under the account row: plain muted text aligned under the
/// name (past the avatar), none outside a call.
fn ping_row() -> Option<RawDiv> {
   use std::sync::atomic::Ordering;
   if !PING_CONNECTED.load(Ordering::Acquire) {
      return None;
   }
   let ms = PING_MS.load(Ordering::Acquire);
   if ms == u32::MAX {
      return None;
   }
   let text = format!("Ping {ms} ms");
   let muted =
      mana_theme::color_to_hsla(mana_theme::sunbird_palette().text_muted, None);
   let mut row = raw_div()?;
   style_div(&mut row, |s| {
      s.length(s.at.font_size, zoomed(12.0));
      s.length(s.at.line_height, zoomed(16.0));
      s.hsla(s.at.text_color, muted);
      s.length(s.at.padding[0], zoomed(2.0));
      s.length(s.at.padding[2], zoomed(8.0));
      s.length(s.at.padding[3], zoomed(48.0));
   });
   let mut text = str_to_any(&text)?;
   push_any(&mut row, &mut text).then_some(row)
}

/// Adds or replaces the panel with `panel.id` and redraws. Panels stay in id
/// order (the order they were added), so one hidden and shown again keeps its
/// place.
pub fn set(panel: Panel) {
   let mut panels = PANELS.lock().unwrap_or_else(PoisonError::into_inner);
   match panels.binary_search_by_key(&panel.id, |known| known.id) {
      Ok(at) => panels[at] = panel,
      Err(at) => panels.insert(at, panel),
   }
   drop(panels);
   accessories::invalidate_discord_windows();
}

pub fn remove(ids: &[u64]) {
   let mut panels = PANELS.lock().unwrap_or_else(PoisonError::into_inner);
   let before = panels.len();
   panels.retain(|panel| !ids.contains(&panel.id));
   if panels.len() != before {
      drop(panels);
      accessories::invalidate_discord_windows();
   }
}

/// Makes room for the plugin panels at the top of the panel stack `stack`
/// holds, a spacer per panel, and builds the panels to lay over them, which
/// [`wrap_detour`] appends once Discord's children are in.
pub fn join(stack: *mut RawDiv) {
   let _ = panic::catch_unwind(AssertUnwindSafe(|| {
      crate::views::ensure_quest_hooked();
      let panels = PANELS.lock().unwrap_or_else(PoisonError::into_inner);
      let mut room = Vec::new();
      // The Quest bar goes first, above the panels: its room comes before
      // theirs once a pass has drawn one.
      let mut top = if QUEST_SEEN.get() {
         room.push(QUEST_PX);
         QUEST_PX
      } else {
         0.0
      };
      let mut cards = Vec::new();
      for panel in panels.iter() {
         let px = height(panel);
         if let Some(card) = card(panel, top, px) {
            room.push(px);
            cards.push(card);
            top += px;
         }
      }
      let count = cards.len();
      drop(panels);
      let above = crate::composer::buttons::above();
      if above {
         let px = account_height(account_rows(crate::composer::buttons::account_count()));
         if let Some(card) = account_card(top, px) {
            room.push(px);
            cards.push(card);
         }
      }
      if room.is_empty() {
         return;
      }
      TOLD.call_once(|| {
         log::info!("user panel: drew {count} panels, account buttons above: {above}");
      });
      // SAFETY: `stack` holds the div `Div::id` just returned, and gets back
      // the div it becomes.
      let mut div = unsafe { ptr::read(stack) };
      for px in room {
         if let Some(spacer) = spacer(px) {
            div = push_div(div, spacer);
         }
      }
      // SAFETY: as above.
      unsafe { ptr::write(stack, div) };
      CARDS.with_borrow_mut(|held| held.extend(cards));
   }));
}

/// The room one panel takes in the stack.
fn spacer(px: f32) -> Option<RawDiv> {
   let mut spacer = raw_div()?;
   style_div(&mut spacer, |s| {
      s.length(s.at.size[0], W_FULL);
      s.length(s.at.size[1], zoomed(px));
      s.float(s.at.flex_shrink, 0.0);
   });
   Some(spacer)
}

/// The account buttons' row, laid over the last spacer, right above the
/// account row, set off by a line like the panels. The row wraps onto as
/// many rows as the column takes, and `px` is the room [`account_height`]
/// made for them.
fn account_card(top: f32, px: f32) -> Option<RawDiv> {
   let mut row = crate::composer::buttons::account_row()?;
   style_div(&mut row, |s| {
      s.length(s.at.size[0], W_FULL);
      s.set(s.at.flex_wrap, FLEX_WRAP);
   });
   let line = mana_theme::color_to_hsla(mana_theme::sunbird_palette().border, None);
   let mut card = h_row(0.0, false)?;
   style_div(&mut card, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], zoomed(top));
      s.length(s.at.inset[1], gpui_px(0.0));
      s.length(s.at.inset[3], gpui_px(0.0));
      s.length(s.at.size[1], zoomed(px));
      s.set(s.at.align_items, ALIGN_CENTER);
      s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
      s.lengths(&s.at.padding, zoomed(PAD_PX));
      s.length(s.at.border_widths[2], gpui_px(1.0));
      s.hsla(s.at.border_color, line);
   });
   Some(push_div(card, row))
}

/// Panel `index`: its title over its subtitle, then its buttons spread across
/// the width, set off from what follows by a line in the theme's border color.
/// It has no background of its own, so it shows the account area's.
fn card(panel: &Panel, top: f32, px: f32) -> Option<RawDiv> {
   let palette = mana_theme::sunbird_palette();
   let line = mana_theme::color_to_hsla(palette.border, None);
   let icon = mana_theme::color_to_hsla(palette.icon, None);
   let accent = mana_theme::color_to_hsla(palette.accent, None);
   let muted = mana_theme::color_to_hsla(palette.text_muted, None);
   let mut card = v_stack(GAP_PX)?;
   style_div(&mut card, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], zoomed(top));
      s.length(s.at.inset[1], gpui_px(0.0));
      s.length(s.at.inset[3], gpui_px(0.0));
      s.length(s.at.size[1], zoomed(px));
      s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
      s.set(s.at.white_space, WHITE_SPACE_NOWRAP);
      s.lengths(&s.at.padding, zoomed(PAD_PX));
      s.length(s.at.border_widths[2], gpui_px(1.0));
      s.hsla(s.at.border_color, line);
   });
   card = push_div(card, heading(panel)?);
   if let Some(progress) = &panel.progress {
      card = push_div(card, progress_bar(progress, line, accent, muted)?);
   }
   if !panel.buttons.is_empty() {
      let mut row = h_row(0.0, true)?;
      style_div(&mut row, |s| {
         s.length(s.at.size[0], W_FULL);
         s.set(s.at.align_items, ALIGN_CENTER);
      });
      for button in &panel.buttons {
         let color = if button.active { accent } else { icon };
         if let Some(cell) = button_cell(button, color) {
            row = push_div(row, cell);
         }
      }
      card = push_div(card, row);
   }
   Some(card)
}

/// The panel's title over its subtitle, after its image when it has one.
fn heading(panel: &Panel) -> Option<RawDiv> {
   let text = text_block(&panel.title, &panel.subtitle)?;
   let Some(url) = &panel.image else {
      return Some(text);
   };
   let mut row = h_row(IMAGE_GAP_PX, false)?;
   style_div(&mut row, |s| s.length(s.at.size[0], W_FULL));
   if let Some(mut image) = image_any(url, TEXT_PX, TEXT_PX, 0.0) {
      let mut frame = raw_div()?;
      style_div(&mut frame, |s| {
         s.length(s.at.size[0], zoomed(TEXT_PX));
         s.length(s.at.size[1], zoomed(TEXT_PX));
         s.float(s.at.flex_shrink, 0.0);
         s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
         s.lengths(&s.at.corner_radii, gpui_px(IMAGE_RADIUS_PX));
      });
      push_any(&mut frame, &mut image);
      row = push_div(row, frame);
   }
   Some(push_div(row, text))
}

/// A bar in the theme's border color filled in its accent color, over a row
/// with the start and end labels in its muted text color.
fn progress_bar(
   progress: &Progress,
   track: [f32; 4],
   fill: [f32; 4],
   muted: [f32; 4],
) -> Option<RawDiv> {
   let mut part = v_stack(4.0)?;
   style_div(&mut part, |s| {
      s.length(s.at.size[0], W_FULL);
      s.length(s.at.size[1], zoomed(PROGRESS_PX));
   });
   let mut bar = raw_div()?;
   style_div(&mut bar, |s| {
      s.length(s.at.size[0], W_FULL);
      s.length(s.at.size[1], gpui_px(BAR_PX));
      s.lengths(&s.at.corner_radii, gpui_px(BAR_PX / 2.0));
      s.solid_background(track);
   });
   let mut filled = raw_div()?;
   style_div(&mut filled, |s| {
      s.length(
         s.at.size[0],
         crate::gpui::fraction(progress.value.clamp(0.0, 1.0)),
      );
      s.length(s.at.size[1], gpui_px(BAR_PX));
      s.lengths(&s.at.corner_radii, gpui_px(BAR_PX / 2.0));
      s.solid_background(fill);
   });
   bar = push_div(bar, filled);
   part = push_div(part, bar);
   let mut times = h_row(0.0, true)?;
   style_div(&mut times, |s| s.length(s.at.size[0], W_FULL));
   for text in [&progress.start, &progress.end] {
      let mut label = raw_div()?;
      style_div(&mut label, |s| {
         s.length(s.at.font_size, zoomed(12.0));
         s.length(s.at.line_height, zoomed(16.0));
         s.hsla(s.at.text_color, muted);
      });
      let mut text = str_to_any(text)?;
      push_any(&mut label, &mut text);
      times = push_div(times, label);
   }
   Some(push_div(part, times))
}

/// A button drawn like the chat bar's: its icon in Discord's interactive icon
/// color, or its label in that color without one.
fn button_cell(button: &Button, color: [f32; 4]) -> Option<RawDiv> {
   let mut cell = h_row(0.0, false)?;
   style_div(&mut cell, |s| {
      s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
      s.lengths(&s.at.padding, zoomed(4.0));
   });
   if let Some(mut icon) = button
      .icon
      .and_then(|path| svg_any(path, gpui_rems(ICON_REMS), color))
   {
      push_any(&mut cell, &mut icon);
   } else {
      let mut label = raw_div()?;
      style_div(&mut label, |s| {
         s.length(s.at.font_size, zoomed(13.0));
         s.length(s.at.line_height, zoomed(18.0));
         s.hsla(s.at.text_color, color);
      });
      let mut text = str_to_any(&button.label)?;
      push_any(&mut label, &mut text);
      cell = push_div(cell, label);
   }
   // The id is never 0, so the data pointer is never null.
   modal::listen_mouse_down(&mut cell, button.id as *mut u8, &MOUSE_VTBL);
   Some(cell)
}

/// A press on a panel button. It is zero-sized, so the button's id rides in its
/// data pointer, which GPUI never reads or frees.
static MOUSE_VTBL: RcFnVtbl = RcFnVtbl {
   drop_in_place: noop_drop as *const c_void,
   size:          0,
   align:         1,
   call_once:     mouse_press as *const c_void,
   call_mut:      mouse_press as *const c_void,
   call:          mouse_press as *const c_void,
   extra:         ptr::null(),
};

const unsafe extern "C" fn noop_drop(_data: *mut u8) {}

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn mouse_press(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      if phase == modal::PHASE_BUBBLE && modal::hovered(hitbox, window) {
         press(data as u64);
      }
   });
}

/// Hands button `id`'s press to the one worker that calls into the plugins.
fn press(id: u64) {
   static WORKER: OnceLock<mpsc::Sender<u64>> = OnceLock::new();
   let worker = WORKER.get_or_init(|| {
      let (tx, rx) = mpsc::channel::<u64>();
      let _ = std::thread::Builder::new()
         .name("sunbird-user-panel".to_owned())
         .spawn(move || {
            while let Ok(id) = rx.recv() {
               if id & phoenix_runtime::wasm::OWNED != 0 {
                  phoenix_runtime::wasm_button_pressed(id);
               } else if let Some(engine) = phoenix_runtime::engine() {
                  js::ui::press_user_panel_button(&engine, id);
               }
            }
         });
      tx
   });
   let _ = worker.send(id);
}
