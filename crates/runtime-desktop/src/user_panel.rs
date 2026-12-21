//! Panels plugins add to the user area above the account row
//! (`phoenix.ui.addUserPanel`, and `ui.add-user-panel` for wasm plugins): an
//! image beside a title over a subtitle, a progress bar and a row of buttons.
//!
//! The detour on the user panel render only marks the thread while the render
//! runs. The render names its panel stack `user-panels` through `Div::id` (from
//! 2.0.101321 the div around it, `user-panels-host`), and
//! the composer's `Div::id` detour hands that div to [`join`], which puts a
//! spacer per panel first in it. The account area's background is a later
//! child that paints over the whole stack, so the panels themselves go in at
//! the render's last call, which wraps the finished stack: [`wrap_detour`]
//! appends them there, laid over their spacers. It also puts the account
//! buttons' row in the finished stack, right before the account row.
//!
//! Panels that are only a title and a line, like the call timer and the
//! voice quality, share one short line. Every panel has an opaque fill, so
//! the channel list never reads through. When Discord draws the Quest bar
//! outside this render, its card opens upward over whatever is above it, so
//! while it is open a spacer under the panels holds that room.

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
      atomic::{
         AtomicU32,
         Ordering,
      },
      mpsc,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::user_panel::{
   Anchor,
   MOST_ARGS,
};

use crate::{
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
      insert_child,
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

/// The id of the div the plugin panels join, set with the hook.
static ANCHOR: OnceLock<Anchor> = OnceLock::new();
/// Where among the render's arguments `&mut App` is, its last.
static APP_ARG: OnceLock<usize> = OnceLock::new();
/// Internal title sentinel used by Who's Watching to render viewer avatars and
/// count inline inside Discord's Go Live row instead of the top panel strip.
const STREAM_WATCHERS_MARKER: &str = "__hc_stream_watchers__";
/// Compact avatar size and max inline faces shown beside Go Live.
const INLINE_FACE_PX: f32 = 20.0;
const INLINE_FACE_RING_PX: f32 = 1.5;
const INLINE_MAX_FACES: usize = 4;
/// Clearance from the Go Live card's right edge for the stop-stream `[X]` button.
const GO_LIVE_STOP_CLEARANCE_PX: f32 = 44.0;
/// Cap on distinct inner `user-panels` ids logged for diagnostics.
const INNER_ID_LOG_CAP: usize = 64;

/// A button on a plugin panel: its icon, else its label.
#[derive(PartialEq, Eq)]
pub struct Button {
   pub id:     u64,
   pub label:  String,
   /// The SVG the plugin passed as its icon, registered for drawing.
   pub icon:   Option<&'static str>,
   /// Drawn in the theme's accent color, like a toggle that is on.
   pub active: bool,
}

/// A bar filled to `value` (0 to 1), with `start` and `end` under its ends.
#[derive(PartialEq)]
pub struct Progress {
   pub value: f32,
   pub start: String,
   pub end:   String,
}

/// A plugin panel as the render draws it.
#[derive(PartialEq)]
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

/// The round pictures a panel draws under its heading, and how many more
/// people a chip after them counts.
#[derive(Clone, Default, PartialEq, Eq)]
struct Faces {
   urls: Vec<String>,
   more: u32,
}

impl Faces {
   /// The pictures drawn and the count the chip shows: the first
   /// [`MAX_FACES`], then the rest with `more`.
   fn shown(&self) -> (&[String], u32) {
      let cut = self.urls.len().min(MAX_FACES);
      let rest = u32::try_from(self.urls.len() - cut).unwrap_or(u32::MAX);
      (&self.urls[..cut], self.more.saturating_add(rest))
   }

   fn is_empty(&self) -> bool {
      self.urls.is_empty() && self.more == 0
   }
}

/// Each panel's [`Faces`], by panel id. A plugin's panels are few, and a
/// panel's entry goes when the panel is dropped.
static FACES: Mutex<Vec<(u64, Faces)>> = Mutex::new(Vec::new());
/// The first draw with something of ours in it is logged once.
static TOLD: std::sync::Once = std::sync::Once::new();

/// The render with as many arguments as it may take. Forwarding more than it
/// reads only fills registers and stack slots it ignores.
type RenderFn =
   unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize) -> usize;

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
   /// Whether this thread is inside the Quest bar's render.
   static IN_QUEST: Cell<bool> = const { Cell::new(false) };
   /// Discord's own inner panel cards seen during `IN_PANEL`, whose top corners
   /// are flattened in [`wrap_detour`] whenever plugin cards sit above them.
   static INNER_CARDS: RefCell<Vec<crate::gpui::Styled>> = const { RefCell::new(Vec::new()) };
   /// Whether the inline stream watchers overlay was already placed in this render.
   static WATCHERS_PLACED: Cell<bool> = const { Cell::new(false) };
   /// The open card's body this Quest bar render drew, with the height
   /// Discord gave it.
   static QUEST_BODY: Cell<Option<Option<f32>>> = const { Cell::new(None) };
   /// Whether this Quest bar render drew the shut bar.
   #[cfg(x86_desktop)]
   static QUEST_PARTS: Cell<QuestParts> = const { Cell::new(QuestParts::Empty) };
   static QUEST_SHUT: Cell<bool> = const { Cell::new(false) };
}

/// The room an open Quest card takes above its bar.
#[derive(Clone, Copy, Debug, PartialEq)]
enum QuestRoom {
   /// The height Discord gave the card's body, in its own px.
   Discord(f32),
   /// `quest_open` from the tune file.
   Tuned,
}

/// The open Quest card's room, or none while it is shut or drawn inside the
/// panel render.
static QUEST_OPEN: Mutex<Option<QuestRoom>> = Mutex::new(None);
/// Which Quest bar parts had their layout logged.
static QUEST_LOGGED: AtomicU32 = AtomicU32::new(0);
/// A body shorter than this is still animating open, or not sized.
const QUEST_BODY_MIN_PX: f32 = 40.0;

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
/// A face in a panel's picture row, its ring, the gap between faces, and how
/// many it draws before the `+n` chip, as Discord's own row of viewers.
const FACE_PX: f32 = 24.0;
const FACE_RING_PX: f32 = 2.0;
const FACE_GAP_PX: f32 = 4.0;
const MAX_FACES: usize = 12;
/// A line of short panels: its padding above and below, and its text.
const LINE_PAD_PX: f32 = 6.0;
const LINE_TEXT_PX: f32 = 18.0;
const LINE_FONT_PX: f32 = 13.0;
/// Between one panel and the next on a line.
const LINE_SEP: &str = "\u{b7}";
const LINE_GAP_PX: f32 = 5.0;
/// The account buttons' row wraps: `FlexWrap::Wrap`.
const FLEX_WRAP: u8 = 1;
/// The stack's last children, which the account buttons go before: the account
/// row, then the element the render adds after it.
const AFTER_BUTTONS: usize = 2;
/// The narrowest the stack gets in the channel column, in px at 100% zoom.
/// Narrower, it stays across the rail as Discord lays it out, so the account
/// row keeps room for the mic, headset and gear.
const MIN_STACK_PX: f32 = 240.0;

/// The px Discord leaves between the stack and each side of the sidebar at 100%
/// zoom, as `f32` bits. NaN until the stack was measured.
static GUTTER: AtomicU32 = AtomicU32::new(f32::NAN.to_bits());

/// Discord's Quest bar render, `fn(out, closure, window, cx) -> out`.
type QuestFn =
   unsafe extern "C" fn(*mut RawAnyElement, usize, usize, usize) -> *mut RawAnyElement;

static QUEST_ORIG: OnceLock<QuestFn> = OnceLock::new();
static QUEST_OUTSIDE: std::sync::Once = std::sync::Once::new();
static FIT_TOLD: std::sync::Once = std::sync::Once::new();
static ABOVE_TOLD: std::sync::Once = std::sync::Once::new();
static FOOTER_TOLD: std::sync::Once = std::sync::Once::new();
/// The gap under each card and its rounding, matching Discord's own cards
/// in the floating user area.
const CARD_GAP_PX: f32 = 8.0;
const CARD_RADIUS_PX: f32 = 8.0;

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
   if has_faces(panel.id) {
      px += GAP_PX + FACE_PX;
   }
   px
}

fn has_faces(id: u64) -> bool {
   FACES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .any(|(known, _)| *known == id)
}

/// Draws `urls` as a row of round pictures under panel `id`'s heading, then a
/// `+n` chip for the rest and `more`, or takes the row away when both are
/// empty. Redraws only on a change.
pub fn faces(id: u64, urls: &[String], more: u32) {
   let faces = Faces { urls: urls.to_vec(), more };
   let mut held = FACES.lock().unwrap_or_else(PoisonError::into_inner);
   let at = held.iter().position(|(known, _)| *known == id);
   match (at, faces.is_empty()) {
      (Some(at), true) => {
         held.swap_remove(at);
      },
      (Some(at), false) if held[at].1 == faces => return,
      (Some(at), false) => held[at].1 = faces,
      (None, true) => return,
      (None, false) => held.push((id, faces)),
   }
   drop(held);
   redraw();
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
   if found.args > MOST_ARGS {
      log::warn!(
         "user panel: the render takes {} arguments, plugin panels stay off",
         found.args
      );
      return;
   }
   let _ = ANCHOR.set(found.anchor);
   let _ = APP_ARG.set(found.args - 1);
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
   // at least the render's arguments and returns its return slot.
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
   log::info!("user panel: hooked the render @ {:#x}", found.render);
   hook_quest(image, ix);
}

/// Hooks the Quest bar's render, so a bar rendered inside the user panel goes
/// to the top of the stack instead of between the panels and Go Live.
fn hook_quest(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let entry = match crate::located::VIEWS.get(ix) {
      Ok(found) => found
         .entries
         .iter()
         .find(|entry| entry.name.ends_with("::quest_bar::QuestBar"))
         .map(|entry| entry.render),
      Err(err) => {
         log::info!("user panel: views: {err}, the Quest bar stays where Discord draws it");
         return;
      },
   };
   let Some(entry) = entry else {
      log::info!("user panel: no Quest bar view, it stays where Discord draws it");
      return;
   };
   // SAFETY: runs from `prepare` before Discord's threads, `entry` is a render
   // entry `sigs` decoded with `QuestFn`'s signature, and the detour forwards
   // every argument.
   match unsafe { image.hook_entry(entry, quest_detour as *const () as usize) } {
      Ok(orig) => {
         // SAFETY: the hook returned the render's original entry.
         let _ = QUEST_ORIG.set(unsafe { std::mem::transmute::<usize, QuestFn>(orig) });
         log::info!("user panel: hooked the Quest bar @ {entry:#x}");
      },
      Err(err) => log::warn!("user panel: Quest bar @ {entry:#x}: {err}"),
   }
}

unsafe extern "C" fn quest_detour(
   out: *mut RawAnyElement,
   closure: usize,
   window: usize,
   cx: usize,
) -> *mut RawAnyElement {
   let orig = *QUEST_ORIG.get().expect("the detour only runs once QUEST_ORIG is set");
   let outer = IN_QUEST.replace(true);
   #[cfg(x86_desktop)]
   let previous = QUEST_PARTS.take();
   QUEST_BODY.set(None);
   QUEST_SHUT.set(false);
   // SAFETY: forwards the render's own arguments.
   let ret = unsafe { orig(out, closure, window, cx) };
   IN_QUEST.set(outer);
   #[cfg(x86_desktop)]
   let parts = QUEST_PARTS.replace(if outer { QuestParts::Skip } else { previous });
   let open = (!IN_PANEL.get()).then(|| quest_room(QUEST_BODY.get(), QUEST_SHUT.get())).flatten();
   let _ = panic::catch_unwind(|| note_quest_open(open));
   if IN_PANEL.get() {
      // SAFETY: the render just wrote its element to `out`.
      let _ = panic::catch_unwind(AssertUnwindSafe(|| unsafe { stash_quest(out) }));
   } else {
      QUEST_OUTSIDE.call_once(|| {
         log::info!("user panel: the Quest bar rendered outside the user panel render");
      });
      if QUEST_SHUT.get() && QUEST_BODY.get().is_none() && !outer {
         #[cfg(x86_desktop)]
         if ret == out && !out.is_null() {
            // SAFETY: this pass returned the collapsed body nested in its card
            // and bar on this thread. No handles survive this render.
            unsafe { fit_finished_quest(parts) };
         }
         // SAFETY: the native render just returned its complete, owned element.
         unsafe { wrap_collapsed_quest(out) };
      }
   }
   ret
}

unsafe extern "C" fn detour(
   a0: usize,
   a1: usize,
   a2: usize,
   a3: usize,
   a4: usize,
   a5: usize,
   a6: usize,
   a7: usize,
) -> usize {
   let orig = *ORIG.get().expect("the detour only runs once ORIG is set");
   let app = [a0, a1, a2, a3, a4, a5, a6, a7][*APP_ARG.get().expect("set before the hook")];
   let outer = IN_PANEL.replace(true);
   let cards = CARDS.take();
   let inner_cards = INNER_CARDS.take();
   let watchers_placed = WATCHERS_PLACED.replace(false);
   // SAFETY: the render's arguments are live, and only one that is the
   // current view's Window is read as such.
   #[cfg(any(x86_desktop, target_os = "macos"))]
   unsafe {
      crate::redraw::capture_if_window(crate::redraw::Target::UserPanel, a3);
   }
   // The render's last argument is `&mut App`, which `img` takes on newer
   // builds; keep it on this thread while the render and panel cards build.
   // SAFETY: forwards every argument to the render.
   let out = crate::gpui::with_app(ptr::with_exposed_provenance_mut(app), || unsafe {
      orig(a0, a1, a2, a3, a4, a5, a6, a7)
   });
   IN_PANEL.set(outer);
   WATCHERS_PLACED.set(watchers_placed);
   let _ = INNER_CARDS.replace(inner_cards);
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
   let inner_cards = if ours { INNER_CARDS.take() } else { Vec::new() };
   if ours && !stack.is_null() {
      // SAFETY: `stack` is the render's finished stack `Div`, which the locator
      // checked the wrap call takes, and gets back the div it becomes. Appended
      // after Discord's children, the panels paint over the account area's
      // background.
      // Discord's local need not be as aligned as `RawDiv`'s scratch buffer.
      unsafe {
         let mut div = stack.cast::<RawDiv>().read_unaligned();
         // Collapsed keeps the display none above and Discord's own box.
         let pad = if crate::sidebar::collapsed() {
            0.0
         } else {
            fit_column(&mut div)
         };
         // First, while the account row is still next to last.
         if crate::composer::buttons::above()
            && let Some(buttons) =
               panic::catch_unwind(AssertUnwindSafe(account_buttons)).unwrap_or_default()
         {
            let placed = insert_child(&mut div, buttons, AFTER_BUTTONS);
            ABOVE_TOLD.call_once(|| {
               log::info!("user panel: account buttons above the account row: {placed}");
            });
         }
         let mut has_footer = false;
         // Under the account row, before the element the render adds after it.
         if !crate::sidebar::collapsed()
            && let Some(footer) =
               panic::catch_unwind(AssertUnwindSafe(crate::panel_footer::row)).unwrap_or_default()
         {
            let placed = insert_child(&mut div, footer, 1);
            has_footer = placed;
            FOOTER_TOLD.call_once(|| log::info!("user panel: footer under the account row: {placed}"));
         }
         let quest = quest_holder(pad);
         if quest.is_none() {
            QUEST_SEEN.set(false);
         }
         if !cards.is_empty() || quest.is_some() {
            for styled in inner_cards {
               crate::gpui::restyle_base(styled, |s| {
                  s.length(s.at.corner_radii[0], gpui_px(0.0));
                  s.length(s.at.corner_radii[1], gpui_px(0.0));
               });
            }
         }
         if pad > 0.0 {
            for card in &mut cards {
               style_div(card, |s| s.length(s.at.inset[3], gpui_px(pad)));
            }
         }
         if let Some(quest) = quest {
            div = push_div(div, quest);
         }
         div = cards.into_iter().fold(div, push_div);
         if !crate::sidebar::collapsed()
            // On an unknown rail layout the avatar position is uncertain.
            && pad == 0.0
            && crate::composer::buttons::profile_mounted()
            && let Some(target) = avatar_target(has_footer)
         {
            div = push_div(div, target);
         }
         stack.cast::<RawDiv>().write_unaligned(div);
      }
   }
   // SAFETY: forwards the wrap call's own arguments.
   unsafe { wrap(slot, stack, rc) }
}

/// Moves the panel stack `div` off the server rail into the channel column.
/// Discord lays it across both, a gutter in from each side of the sidebar, so
/// its left edge moves right by the rail and its border, and its right edge
/// stays. Returns how far in the stack's children still have to start: zero
/// once the stack itself moved, or the rail when only padding could move them.
fn fit_column(div: &mut RawDiv) -> f32 {
   let inset = crate::sidebar::inset();
   if inset <= 0.0 {
      note_gutter(None);
      return 0.0;
   }
   let mut fit = None;
   let mut gutter = None;
   style_div(div, |s| {
      let (Some(left), Some(width), Some(sidebar)) = (
         s.px(s.at.inset[3]),
         s.px(s.at.size[0]),
         crate::sidebar::sidebar_width(),
      ) else {
         return;
      };
      // The stack is the sidebar less a gutter each side, all scaled by
      // Discord's zoom, so the scale falls out of the three.
      let scale = 2.0f32.mul_add(left, width) / sidebar;
      if !(0.5..=4.0).contains(&scale) {
         return;
      }
      let shift = inset * scale;
      FIT_TOLD.call_once(|| {
         log::info!(
            "user panel: stack left {left} width {width} in a {sidebar} sidebar, \
             scale {scale:.3}, moved {shift} right"
         );
      });
      let side = left / scale;
      gutter = Some(side);
      if !fits(sidebar, inset, side) {
         fit = Some(0.0);
         return;
      }
      s.length(s.at.inset[3], gpui_px(left + shift));
      s.length(s.at.size[0], gpui_px(width - shift));
      fit = Some(0.0);
   });
   note_gutter(gutter);
   fit.unwrap_or_else(|| {
      style_div(div, |s| s.length(s.at.padding[3], gpui_px(inset)));
      inset
   })
}

/// Whether the stack, a `gutter` in from each side of the sidebar, still has
/// room in the channel column past the rail's `inset`. All in px at 100% zoom.
fn fits(sidebar: f32, inset: f32, gutter: f32) -> bool {
   2.0f32.mul_add(-gutter, sidebar) - inset >= MIN_STACK_PX
}

/// Keeps the stack's gutter for [`off_rail`], and lays the workspace out again
/// when it changed, since the server list was sized before the panel rendered.
fn note_gutter(gutter: Option<f32>) {
   let new = gutter.unwrap_or(f32::NAN);
   let old = f32::from_bits(GUTTER.swap(new.to_bits(), Ordering::AcqRel));
   let same = (old.is_nan() && new.is_nan()) || (old - new).abs() < 0.01;
   if !same {
      crate::accessories::invalidate_discord_windows();
   }
}

/// Whether the panel leaves the server rail uncovered: it sits in the channel
/// column, or is hidden with it. Answers for the sidebar width being laid out
/// now, so the server list and the panel agree while the sidebar is dragged.
#[cfg(x86_desktop)]
pub fn off_rail() -> bool {
   if !hooked() {
      return false;
   }
   if crate::sidebar::collapsed() {
      return true;
   }
   let inset = crate::sidebar::inset();
   let gutter = f32::from_bits(GUTTER.load(Ordering::Acquire));
   inset > 0.0
      && !gutter.is_nan()
      && crate::sidebar::sidebar_width().is_some_and(|sidebar| fits(sidebar, inset, gutter))
}

/// The px Discord leaves between the stack and the sidebar's foot at 100%
/// zoom, its own spacing until the stack was measured.
pub fn gutter() -> f32 {
   const DISCORD: f32 = 8.0;
   let gutter = f32::from_bits(GUTTER.load(Ordering::Acquire));
   if gutter.is_nan() { DISCORD } else { gutter }
}

/// Whether the user panel render is hooked, so panels draw.
pub fn hooked() -> bool {
   ORIG.get().is_some()
}

/// Whether this thread is inside the user panel render.
pub fn inside() -> bool {
   IN_PANEL.get()
}

/// The room the Quest bar's open card takes, from what its render drew: the
/// body it gave a height, else the tuned room. None while the bar is shut.
fn quest_room(body: Option<Option<f32>>, shut: bool) -> Option<QuestRoom> {
   if shut {
      return None;
   }
   let px = body?;
   Some(match px {
      Some(px) if px >= QUEST_BODY_MIN_PX => QuestRoom::Discord(px),
      _ => QuestRoom::Tuned,
   })
}

/// Keeps whether the Quest card is open, and redraws the panel when that
/// changed so the stack makes room for it or gives it back.
fn note_quest_open(open: Option<QuestRoom>) {
   let mut held = QUEST_OPEN.lock().unwrap_or_else(PoisonError::into_inner);
   if *held == open {
      return;
   }
   *held = open;
   drop(held);
   log::info!("user panel: Quest card {open:?}");
   // Off the render that noticed, which is still painting.
   let _ = std::thread::Builder::new()
      .name("sunbird-quest-room".to_owned())
      .spawn(redraw);
}

/// Only the collapsed body gets header space. The expansion owns its animated
/// height, and the outer container can remain mounted with no quest in it.
fn quest_insets(part: crate::panel_fit::Quest, tune: &crate::panel_tune::Tune) -> Option<(f32, f32)> {
   if part != crate::panel_fit::Quest::Shut || !tune.quest_card {
      return None;
   }
   let room = (tune.quest_room - tune.quest_top).max(0.0);
   Some((room, tune.quest_header.min((room - 60.0).max(0.0))))
}

/// A named part can itself be a foreground layer. Paint only the parent
/// of the finished native element, leaving Discord's gradients intact.
///
/// # Safety
/// `out` holds the render's initialised, uniquely owned element.
unsafe fn wrap_collapsed_quest(out: *mut RawAnyElement) {
   let tune = crate::panel_tune::get();
   if !tune.quest_card || out.is_null() || !crate::gpui::supports_push_any() {
      return;
   }
   let Some(mut holder) = v_stack(0.0) else { return };
   let palette = mana_theme::sunbird_palette();
   let fill = mana_theme::color_to_hsla(palette.bg_surface.mix(palette.text, 0.04), Some(1.0));
   style_div(&mut holder, |s| {
      s.length(s.at.size[0], W_FULL);
      s.solid_background(fill);
      s.lengths(&s.at.corner_radii, zoomed(tune.quest_radius));
   });
   // SAFETY: move the element once and replace its slot with the new parent.
   // Both construction and conversion use the same immutable GPUI symbols.
   if push_any(&mut holder, unsafe { &mut *out }) {
      crate::gpui::write_any(holder, out);
   }
}

/// Only the exact, non-nested collapsed render can be adjusted. The boxed
/// styles move into the returned tree with their divs, as in voice_panel.
#[cfg(x86_desktop)]
#[derive(Default, Clone, Copy)]
enum QuestParts {
   #[default]
   Empty,
   Body(crate::gpui::Styled),
   Card(crate::gpui::Styled, crate::gpui::Styled),
   Bar([crate::gpui::Styled; 3]),
   Skip,
}

#[cfg(x86_desktop)]
fn remember_quest(part: crate::panel_fit::Quest, div: &mut RawDiv) {
   use crate::panel_fit::Quest;
   use QuestParts::{Bar, Body, Card, Empty, Skip};
   // SAFETY: the named div is still being built on this render thread.
   let current = unsafe { crate::gpui::styled(div) };
   QUEST_PARTS.set(match (QUEST_PARTS.take(), part, current) {
      (Empty, Quest::Shut, Some(body)) => Body(body),
      (Body(body), Quest::Card, Some(card)) => Card(body, card),
      (Card(body, card), Quest::Bar, Some(bar)) => Bar([body, card, bar]),
      _ => Skip,
   });
}

/// # Safety
/// The just-returned Quest tree owns all three styles for this call.
#[cfg(x86_desktop)]
unsafe fn fit_finished_quest(parts: QuestParts) {
   use crate::panel_fit::Quest;
   let QuestParts::Bar(styles) = parts else { return };
   let tune = crate::panel_tune::get();
   let Some((room, header)) = quest_insets(Quest::Shut, &tune) else { return };
   static TOLD: std::sync::Once = std::sync::Once::new();
   let report = !TOLD.is_completed();
   for (index, style) in styles.into_iter().enumerate() {
      // SAFETY: the render owns these boxed styles until the returned bar
      // is dropped. The guard above excludes expansions and partial builds.
      unsafe {
         crate::gpui::restyle_base(style, |s| {
            let height = s.at.size[1];
            if report {
               log::info!("user panel: finished Quest {index} height {:?}, padding {:?}, inset {:?}",
                  s.px(height), s.px(s.at.padding[0]), s.px(s.at.inset[0]));
            }
            let room = zoomed(room.clamp(64.0, 144.0));
            s.length(height, room);
            s.length(s.at.min_size[1], room);
            s.length(s.at.max_size[1], room);
            if index == 0 {
               s.length(s.at.padding[0], zoomed(header));
               if tune.quest_indent > 0.0 {
                  s.length(s.at.padding[3], zoomed(tune.quest_indent));
               }
               if tune.quest_shift > 0.0 {
                  s.length(s.at.inset[0], zoomed(tune.quest_shift));
               }
            } else if index == 1 && tune.quest_outer > 0.0 {
               s.length(s.at.padding[0], zoomed(tune.quest_outer));
            }
         });
      }
   }
   TOLD.call_once(|| {});
}

/// Record the native parts without painting over the label or progress ring.
pub fn note_quest(part: crate::panel_fit::Quest, div: &mut RawDiv, tune: &crate::panel_tune::Tune) {
   use crate::panel_fit::Quest;
   if !IN_QUEST.get() {
      return;
   }
   let bit = match part {
      Quest::Open => 1,
      Quest::Shut => 2,
      Quest::Bar => 4,
      Quest::Container => 8,
      Quest::Card => 16,
   };
   let mut height = None;
   style_div(div, |s| {
      height = s.px(s.at.size[1]);
      if QUEST_LOGGED.load(Ordering::Relaxed) & bit == 0
         && QUEST_LOGGED.fetch_or(bit, Ordering::Relaxed) & bit == 0
      {
         log::info!(
            "user panel: Quest {part:?}: position {:?}, inset {:?} {:?} {:?} {:?}, size {:?} x {:?}",
            s.byte(s.at.position),
            s.px(s.at.inset[0]),
            s.px(s.at.inset[1]),
            s.px(s.at.inset[2]),
            s.px(s.at.inset[3]),
            s.px(s.at.size[0]),
            height,
         );
      }
      if IN_PANEL.get() && let Some((room, header)) = quest_insets(part, tune) {
         s.length(s.at.min_size[1], zoomed(room));
         s.length(s.at.padding[0], zoomed(header));
      }
      // Opaque, so the channel list never reads through the Quest: the card
      // a step lighter, its container the panel's own colour so the card's
      // rounded corners still show.
      if tune.panel_fill {
         let palette = mana_theme::sunbird_palette();
         let fill = match part {
            Quest::Open | Quest::Shut | Quest::Card => Some(palette.bg_surface.mix(palette.text, 0.04)),
            Quest::Container => Some(palette.bg_surface),
            _ => None,
         };
         if let Some(fill) = fill {
            s.solid_background(mana_theme::color_to_hsla(fill, Some(1.0)));
         }
      }
   });
   #[cfg(x86_desktop)]
   if !IN_PANEL.get() && tune.quest_card {
      remember_quest(part, div);
   }
   match part {
      Quest::Open => QUEST_BODY.set(Some(height)),
      Quest::Shut => QUEST_SHUT.set(true),
      _ => {},
   }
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
   QUEST_SEEN.set(true);
   true
}

/// The account row is 60 logical pixels high with a 32-pixel avatar
/// centred vertically. Absolute positioning leaves the layout unchanged.
/// GPUI hitboxes pass through by default. Only a handled secondary press
/// stops propagation, leaving normal account clicks to Discord.
fn avatar_target(footer: bool) -> Option<RawDiv> {
   let mut target = raw_div()?;
   let bottom = 14.0 + if footer { crate::panel_footer::CONTENT_HEIGHT } else { 0.0 };
   style_div(&mut target, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[2], zoomed(bottom));
      s.length(s.at.inset[3], zoomed(12.0));
      s.length(s.at.size[0], zoomed(32.0));
      s.length(s.at.size[1], zoomed(32.0));
   });
   crate::composer::buttons::listen_profile(&mut target).then_some(target)
}

/// The Quest bar held by [`stash_quest`], for [`wrap_detour`].
fn take_quest() -> Option<RawAnyElement> {
   QUEST.with_borrow_mut(|held| held.pop())
}

/// The held Quest bar in a holder laid over the top of the stack, inside the
/// channel column. The holder is as tall as the room [`join`] made, so the
/// bar lays out at its full height with its date clear of its icon, on an
/// opaque card so the list under the stack never reads through.
fn quest_holder(inset: f32) -> Option<RawDiv> {
   let mut element = take_quest()?;
   let tune = crate::panel_tune::get();
   let palette = mana_theme::sunbird_palette();
   let fill = mana_theme::color_to_hsla(palette.bg_surface.mix(palette.text, 0.04), Some(1.0));
   let line = mana_theme::color_to_hsla(palette.border, None);
   let mut holder = raw_div()?;
   style_div(&mut holder, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], zoomed(tune.quest_top));
      s.length(s.at.inset[1], gpui_px(0.0));
      s.length(s.at.inset[3], gpui_px(inset));
      s.length(s.at.size[1], zoomed((tune.quest_room - tune.quest_top).max(0.0)));
      if tune.quest_card {
         s.solid_background(fill);
         s.lengths(&s.at.corner_radii, zoomed(tune.quest_radius));
         s.lengths(&s.at.border_widths, gpui_px(1.0));
         s.hsla(s.at.border_color, line);
         s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
         s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
      }
   });
   push_any(&mut holder, &mut element).then_some(holder)
}

/// Redraws the user panel, which the account row is part of.
pub fn redraw() {
   #[cfg(any(x86_desktop, target_os = "macos"))]
   crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::UserPanel]);
   #[cfg(not(any(x86_desktop, target_os = "macos")))]
   crate::accessories::invalidate_discord_windows();
}

/// Whether the panels join the host div, which from 2.0.101321 floats over
/// the server rail and the channel list. Those scroll on under it, so a panel
/// there is a card of its own, as Discord's voice and account cards are,
/// rather than a see-through row.
fn floating() -> bool {
   ANCHOR.get() == Some(&Anchor::Host)
}

/// Whether `id` names the div the plugin panels join.
pub fn is_anchor(id: &[u8]) -> bool {
   ANCHOR.get().is_some_and(|anchor| anchor.id() == id)
}

/// Adds or replaces the panel with `panel.id` and redraws if it changed.
/// Panels stay in id order (the order they were added), so one hidden and shown again keeps its
/// place.
pub fn set(panel: Panel) {
   let mut panels = PANELS.lock().unwrap_or_else(PoisonError::into_inner);
   match panels.binary_search_by_key(&panel.id, |known| known.id) {
      Ok(at) if panels[at] == panel => return,
      Ok(at) => panels[at] = panel,
      Err(at) => panels.insert(at, panel),
   }
   drop(panels);
   redraw();
}

pub fn remove(ids: &[u64]) {
   let mut panels = PANELS.lock().unwrap_or_else(PoisonError::into_inner);
   let before = panels.len();
   panels.retain(|panel| !ids.contains(&panel.id));
   if panels.len() != before {
      drop(panels);
      redraw();
   }
}

/// Makes room for the plugin panels at the top of the panel stack `stack`
/// holds, a spacer per panel, and builds the panels to lay over them, which
/// [`wrap_detour`] appends once Discord's children are in.
pub fn join(stack: *mut RawDiv) {
   let _ = panic::catch_unwind(AssertUnwindSafe(|| {
      if !stack.is_null() && crate::panel_tune::get().panel_fill {
         let palette = mana_theme::sunbird_palette();
         let fill = mana_theme::color_to_hsla(palette.bg_surface, Some(1.0));
         // SAFETY: `stack` is the live `user-panels` div returned by `Div::id`.
         style_div(unsafe { &mut *stack }, |s| {
            s.solid_background(fill);
         });
      }
      let panels = PANELS.lock().unwrap_or_else(PoisonError::into_inner);
      let tune = crate::panel_tune::get();
      let mut room = Vec::new();
      // The Quest bar goes first, above the panels: its room comes before
      // theirs once a pass has drawn one.
      let mut top = 0.0;
      if QUEST_SEEN.get()
         && let Some(spacer) = spacer(tune.quest_room)
      {
         room.push(spacer);
         top = tune.quest_room;
      }
      let visible: Vec<usize> = panels
         .iter()
         .enumerate()
         .filter(|(_, panel)| !is_stream_watchers_panel(panel))
         .map(|(index, _)| index)
         .collect();
      let short: Vec<bool> = visible
         .iter()
         .map(|&at| tune.compact_panels && short(&panels[at]))
         .collect();
      let mut cards = Vec::new();
      for (index, block) in blocks(&short).into_iter().enumerate() {
         let first = index == 0 && top <= 0.0;
         let (built, px) = match block {
            Block::Card(at) => {
               let panel = &panels[visible[at]];
               let px = height(panel);
               (card(panel, top, px, first), px)
            },
            Block::Line(from, to) => {
               let line_panels: Vec<&Panel> =
                  visible[from..to].iter().map(|&at| &panels[at]).collect();
               let px = line_height();
               (line_card(&line_panels, top, px, first), px)
            },
         };
         let px = if floating() { px + CARD_GAP_PX } else { px };
         if let Some((card, spacer)) = built.zip(spacer(px)) {
            room.push(spacer);
            cards.push(card);
            top += px;
         }
      }
      let count = visible.len();
      drop(panels);
      // The open Quest card's room, under the panels and over its bar.
      let open = *QUEST_OPEN.lock().unwrap_or_else(PoisonError::into_inner);
      if tune.quest_flow
         && !QUEST_SEEN.get()
         && let Some(open) = open
         && let Some(spacer) = sized_spacer(match open {
            QuestRoom::Discord(px) => gpui_px(px),
            QuestRoom::Tuned => zoomed(tune.quest_open),
         })
      {
         room.push(spacer);
      }
      if room.is_empty() {
         return;
      }
      TOLD.call_once(|| {
         log::info!("user panel: drew {count} panels in {} cards", cards.len());
      });
      // SAFETY: `stack` holds the div `Div::id` just returned, and gets back
      // the div it becomes.
      let div = room.into_iter().fold(unsafe { ptr::read(stack) }, push_div);
      // SAFETY: as above.
      unsafe { ptr::write(stack, div) };
      CARDS.with_borrow_mut(|held| held.extend(cards));
   }));
}

/// How the panels lay out: a card each, or a run of short ones on one line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
   Card(usize),
   /// Panels `from..to`.
   Line(usize, usize),
}

/// The panels in order, runs of `short` ones as lines.
fn blocks(short: &[bool]) -> Vec<Block> {
   let mut blocks = Vec::new();
   let mut at = 0;
   while at < short.len() {
      if short[at] {
         let from = at;
         while at < short.len() && short[at] {
            at += 1;
         }
         blocks.push(Block::Line(from, at));
      } else {
         blocks.push(Block::Card(at));
         at += 1;
      }
   }
   blocks
}

/// Whether `panel` is only a one-line title and a one-line subtitle.
fn short(panel: &Panel) -> bool {
   panel.image.is_none()
      && panel.progress.is_none()
      && panel.buttons.is_empty()
      && !has_faces(panel.id)
      && !panel.title.contains('\n')
      && !panel.subtitle.contains('\n')
}

/// Whether `panel` carries the inline Go Live stream watchers instead of a top
/// stack card.
fn is_stream_watchers_panel(panel: &Panel) -> bool {
   panel.title == STREAM_WATCHERS_MARKER
}

/// Whether `id` names one of Discord's inner cards inside `user-panels` whose
/// top corners should flatten when plugin cards sit above it.
fn is_inner_card_id(id: &[u8]) -> bool {
   // Names taken from this Discord build's own strings. Guessed names never
   // matched, so the top corners under the plugin cards stayed round.
   matches!(
      id,
      b"panel-frame"
         | b"activity-panel-go-live"
         | b"activity-panel-channel"
         | b"activity-panel-not-sharing"
         | b"activity-panel-card-anchor"
         | b"rtc-panel"
         | b"rtc-panel-elsewhere"
         | b"voice-panel"
         | b"voice-panel-slide"
   )
}

/// Whether `id` names the Go Live row inside `user-panels` where inline
/// stream watchers sit beside the stop-screen-share `[X]` button.
fn is_go_live_card_id(id: &[u8]) -> bool {
   matches!(id, b"activity-panel-go-live")
}

/// Notes named divs rendered inside `user-panels`: records inner cards so
/// [`wrap_detour`] flattens their top corners beneath plugin cards, and
/// attaches inline stream watcher avatars + count to the Go Live card.
pub fn note_panel_div(id: &[u8], div: *mut RawDiv) {
   if !IN_PANEL.get() || div.is_null() {
      return;
   }
   let _ = panic::catch_unwind(AssertUnwindSafe(|| {
      static LOGGED: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);
      {
         let mut guard = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
         let set = guard.get_or_insert_with(std::collections::HashSet::new);
         if set.len() < INNER_ID_LOG_CAP {
            let name = String::from_utf8_lossy(id).into_owned();
            if set.insert(name.clone()) {
               log::info!("user panel: inner id {name}");
            }
         }
      }
      if is_inner_card_id(id) {
         // SAFETY: `div` is the live div `Div::id` just returned on this render thread.
         if let Some(styled) = unsafe { crate::gpui::styled(div) } {
            INNER_CARDS.with_borrow_mut(|held| held.push(styled));
         }
      }
      if is_go_live_card_id(id)
         && !WATCHERS_PLACED.get()
         && let Some(overlay) = stream_watchers_overlay()
      {
         WATCHERS_PLACED.set(true);
         // SAFETY: `div` holds the live Go Live card `Div`.
         let built = push_div(unsafe { ptr::read(div) }, overlay);
         // SAFETY: write back the updated `Div`.
         unsafe { ptr::write(div, built) };
      }
   }));
}

/// Compact viewer avatars + count overlay positioned inside the Go Live row,
/// to the right of Go Live and to the left of the `[X]` stop-stream button.
fn stream_watchers_overlay() -> Option<RawDiv> {
   let (panel_id, count_text) = {
      let panels = PANELS.lock().unwrap_or_else(PoisonError::into_inner);
      let panel = panels.iter().find(|p| is_stream_watchers_panel(p))?;
      (panel.id, panel.subtitle.clone())
   };
   let faces = FACES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .find(|(known, _)| *known == panel_id)
      .map(|(_, faces)| faces.clone())
      .unwrap_or_default();
   let count_num: u32 = count_text.trim().parse().unwrap_or(0);
   if faces.is_empty() && count_num == 0 {
      return None;
   }
   let palette = mana_theme::sunbird_palette();
   let ring = mana_theme::color_to_hsla(palette.accent, None);
   let text_color = mana_theme::color_to_hsla(palette.text, None);
   let muted = mana_theme::color_to_hsla(palette.text_muted, None);
   let mut row = h_row(4.0, false)?;
   style_div(&mut row, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui_px(0.0));
      s.length(s.at.inset[2], gpui_px(0.0));
      s.length(s.at.inset[1], zoomed(GO_LIVE_STOP_CLEARANCE_PX));
      s.set(s.at.align_items, ALIGN_CENTER);
      s.float(s.at.flex_shrink, 0.0);
   });
   let inner = INLINE_FACE_PX - 2.0 * INLINE_FACE_RING_PX;
   let shown = faces.urls.len().min(INLINE_MAX_FACES);
   for url in &faces.urls[..shown] {
      let Some(mut image) = image_any(url, inner, inner, inner / 2.0) else {
         continue;
      };
      let mut face = raw_div()?;
      style_div(&mut face, |s| {
         s.length(s.at.size[0], zoomed(INLINE_FACE_PX));
         s.length(s.at.size[1], zoomed(INLINE_FACE_PX));
         s.float(s.at.flex_shrink, 0.0);
         s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
         s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
         s.lengths(&s.at.corner_radii, zoomed(INLINE_FACE_PX / 2.0));
         s.lengths(&s.at.border_widths, gpui_px(INLINE_FACE_RING_PX));
         s.hsla(s.at.border_color, ring);
      });
      push_any(&mut face, &mut image);
      row = push_div(row, face);
   }
   let label_text = if !count_text.trim().is_empty() {
      count_text.trim().to_owned()
   } else {
      faces.urls.len().to_string()
   };
   let mut label = raw_div()?;
   style_div(&mut label, |s| {
      s.length(s.at.font_size, zoomed(12.0));
      s.length(s.at.line_height, zoomed(16.0));
      s.hsla(s.at.text_color, if shown > 0 { text_color } else { muted });
      s.set(s.at.white_space, WHITE_SPACE_NOWRAP);
   });
   let mut text = str_to_any(&label_text)?;
   push_any(&mut label, &mut text);
   row = push_div(row, label);
   Some(row)
}

/// How tall a line of short panels draws, with its line under it.
fn line_height() -> f32 {
   2.0f32.mul_add(LINE_PAD_PX, LINE_TEXT_PX) + 1.0
}

/// Leaves room under the end of the server rail (`rail`) and of the channel
/// list (`channels`) for the plugin panels floating over them, since Discord
/// keeps those clear of its own cards only. Discord pads `channels` itself
/// after naming it, so that one takes a margin.
pub fn clear_under(id: &[u8], div: *mut RawDiv) {
   if id != b"rail" && id != b"channels" || !floating() {
      return;
   }
   let _ = panic::catch_unwind(AssertUnwindSafe(|| {
      let panels = PANELS.lock().unwrap_or_else(PoisonError::into_inner);
      let room: f32 = panels.iter().map(|panel| height(panel) + CARD_GAP_PX).sum();
      drop(panels);
      if room > 0.0 {
         // SAFETY: `div` holds the div `Div::id` just returned.
         style_div(unsafe { &mut *div }, |s| {
            let field = if id == b"rail" {
               s.at.padding[2]
            } else {
               s.at.margin[2]
            };
            s.length(field, gpui_px(room));
         });
      }
   }));
}

/// The room one panel takes in the stack.
fn spacer(px: f32) -> Option<RawDiv> {
   sized_spacer(zoomed(px))
}

fn sized_spacer(height: u64) -> Option<RawDiv> {
   let mut spacer = raw_div()?;
   style_div(&mut spacer, |s| {
      s.length(s.at.size[0], W_FULL);
      s.length(s.at.size[1], height);
      s.float(s.at.flex_shrink, 0.0);
   });
   Some(spacer)
}

/// A card's box over its spacer: `px` tall from `top`, with the line under
/// it, and the opaque fill when `panel_fill` is on. The first card rounds
/// its top corners like the Quest card.
fn card_box(card: &mut RawDiv, top: f32, px: f32, first: bool) {
   let tune = crate::panel_tune::get();
   let palette = mana_theme::sunbird_palette();
   let line = mana_theme::color_to_hsla(palette.border, None);
   let fill = mana_theme::color_to_hsla(palette.bg_surface.mix(palette.text, 0.04), Some(1.0));
   style_div(card, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(s.at.inset[0], zoomed(top));
      s.length(s.at.inset[1], gpui_px(0.0));
      s.length(s.at.inset[3], gpui_px(0.0));
      s.length(s.at.size[1], zoomed(px));
      s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
      s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
      s.set(s.at.white_space, WHITE_SPACE_NOWRAP);
      if floating() {
         s.solid_background(mana_theme::color_to_hsla(
            mana_theme::gradient_tinted(palette.bg_surface),
            None,
         ));
         s.lengths(&s.at.corner_radii, gpui_px(CARD_RADIUS_PX));
         s.lengths(&s.at.border_widths, gpui_px(1.0));
      } else {
         s.length(s.at.border_widths[2], gpui_px(1.0));
      }
      s.hsla(s.at.border_color, line);
      if tune.panel_fill {
         s.solid_background(fill);
         if first {
            s.lengths(&s.at.corner_radii[..2], zoomed(tune.quest_radius));
         }
      }
   });
}

/// Short panels on one line, each title then its subtitle in the muted
/// color, a dot between panels, cut off at the card's edge.
fn line_card(panels: &[&Panel], top: f32, px: f32, first: bool) -> Option<RawDiv> {
   let palette = mana_theme::sunbird_palette();
   let text = mana_theme::color_to_hsla(palette.text, None);
   let muted = mana_theme::color_to_hsla(palette.text_muted, None);
   let mut card = h_row(LINE_GAP_PX, false)?;
   card_box(&mut card, top, px, first);
   style_div(&mut card, |s| {
      s.set(s.at.align_items, ALIGN_CENTER);
      s.length(s.at.padding[0], zoomed(LINE_PAD_PX));
      s.length(s.at.padding[2], zoomed(LINE_PAD_PX));
      s.length(s.at.padding[1], zoomed(PAD_PX));
      s.length(s.at.padding[3], zoomed(PAD_PX));
   });
   for (index, panel) in panels.iter().enumerate() {
      if index > 0 {
         card = push_div(card, line_text(LINE_SEP, muted)?);
      }
      if !panel.title.is_empty() {
         card = push_div(card, line_text(&panel.title, text)?);
      }
      if !panel.subtitle.is_empty() {
         card = push_div(card, line_text(&panel.subtitle, muted)?);
      }
   }
   Some(card)
}

/// One piece of a line of short panels.
fn line_text(text: &str, color: [f32; 4]) -> Option<RawDiv> {
   let mut label = raw_div()?;
   style_div(&mut label, |s| {
      s.length(s.at.font_size, zoomed(LINE_FONT_PX));
      s.length(s.at.line_height, zoomed(LINE_TEXT_PX));
      s.hsla(s.at.text_color, color);
      s.set(s.at.white_space, WHITE_SPACE_NOWRAP);
   });
   let mut text = str_to_any(text)?;
   push_any(&mut label, &mut text);
   Some(label)
}

/// The account buttons' row, wrapping onto as many lines as the column takes.
/// It sits in the stack's own flow, so Discord makes room for it. It has no
/// line of its own: Discord already draws one between the voice panel and the
/// account row.
fn account_buttons() -> Option<RawDiv> {
   let mut row = crate::composer::buttons::account_row()?;
   style_div(&mut row, |s| {
      s.length(s.at.size[0], W_FULL);
      s.set(s.at.flex_wrap, FLEX_WRAP);
   });
   let background = crate::composer::buttons::panel_background();
   let mut frame = h_row(0.0, false)?;
   style_div(&mut frame, |s| {
      s.length(s.at.size[0], W_FULL);
      s.float(s.at.flex_shrink, 0.0);
      s.set(s.at.align_items, ALIGN_CENTER);
      s.lengths(&s.at.padding, zoomed(PAD_PX));
      if let Some(background) = background {
         s.lengths(&s.at.corner_radii, zoomed(PAD_PX));
         s.solid_background(crate::gpui::argb_to_hsla(background));
      }
   });
   Some(push_div(frame, row))
}

/// Panel `index`: its title over its subtitle, then its buttons spread across
/// the width, set off from what follows by a line in the theme's border color.
/// It has an opaque fill of its own (see [`card_box`]).
fn card(panel: &Panel, top: f32, px: f32, first: bool) -> Option<RawDiv> {
   let palette = mana_theme::sunbird_palette();
   let line = mana_theme::color_to_hsla(palette.border, None);
   let icon = mana_theme::color_to_hsla(palette.icon, None);
   let accent = mana_theme::color_to_hsla(palette.accent, None);
   let muted = mana_theme::color_to_hsla(palette.text_muted, None);
   let mut card = v_stack(GAP_PX)?;
   card_box(&mut card, top, px, first);
   style_div(&mut card, |s| s.lengths(&s.at.padding, zoomed(PAD_PX)));
   card = push_div(card, heading(panel)?);
   let faces = FACES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .find(|(known, _)| *known == panel.id)
      .map(|(_, faces)| faces.clone());
   if let Some(faces) = faces
      && let Some(row) = face_row(&faces, accent, muted)
   {
      card = push_div(card, row);
   }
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

/// A row of round pictures ringed in the theme's accent color, then a `+n`
/// chip in its muted text color for the people past them.
fn face_row(faces: &Faces, ring: [f32; 4], muted: [f32; 4]) -> Option<RawDiv> {
   let (urls, more) = faces.shown();
   let mut row = h_row(FACE_GAP_PX, false)?;
   style_div(&mut row, |s| {
      s.length(s.at.size[0], W_FULL);
      s.length(s.at.size[1], zoomed(FACE_PX));
      s.float(s.at.flex_shrink, 0.0);
      s.set(s.at.align_items, ALIGN_CENTER);
   });
   let inner = FACE_PX - 2.0 * FACE_RING_PX;
   for url in urls {
      let Some(mut image) = image_any(url, inner, inner, inner / 2.0) else {
         continue;
      };
      let mut face = raw_div()?;
      style_div(&mut face, |s| {
         s.length(s.at.size[0], zoomed(FACE_PX));
         s.length(s.at.size[1], zoomed(FACE_PX));
         s.float(s.at.flex_shrink, 0.0);
         s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
         s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
         s.lengths(&s.at.corner_radii, zoomed(FACE_PX / 2.0));
         s.lengths(&s.at.border_widths, gpui_px(FACE_RING_PX));
         s.hsla(s.at.border_color, ring);
      });
      push_any(&mut face, &mut image);
      row = push_div(row, face);
   }
   if more > 0 {
      let mut chip = h_row(0.0, false)?;
      style_div(&mut chip, |s| {
         s.length(s.at.size[1], zoomed(FACE_PX));
         s.length(s.at.min_size[0], zoomed(FACE_PX));
         s.float(s.at.flex_shrink, 0.0);
         s.set(s.at.align_items, ALIGN_CENTER);
         s.length(s.at.padding[1], zoomed(6.0));
         s.length(s.at.padding[3], zoomed(6.0));
         s.lengths(&s.at.corner_radii, zoomed(FACE_PX / 2.0));
         s.lengths(&s.at.border_widths, gpui_px(FACE_RING_PX));
         s.hsla(s.at.border_color, muted);
         s.length(s.at.font_size, zoomed(12.0));
         s.length(s.at.line_height, zoomed(16.0));
         s.hsla(s.at.text_color, muted);
      });
      let mut text = str_to_any(&format!("+{more}"))?;
      push_any(&mut chip, &mut text);
      row = push_div(row, chip);
   }
   Some(row)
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

#[cfg(test)]
mod tests {
   use super::{
      Block,
      QuestRoom,
      blocks,
      fits,
      quest_room,
   };

   #[test]
   fn deadline_room_is_applied_once_and_never_to_an_expansion() {
      use crate::{panel_fit::Quest, panel_tune::Tune};
      let mut tune = Tune::default();
      assert_eq!(super::quest_insets(Quest::Shut, &tune), Some((96.0, 32.0)));
      for part in [Quest::Open, Quest::Card, Quest::Bar, Quest::Container] {
         assert_eq!(super::quest_insets(part, &tune), None);
      }
      tune.quest_top = 32.0;
      assert_eq!(super::quest_insets(Quest::Shut, &tune), Some((64.0, 4.0)));
      tune.quest_card = false;
      assert_eq!(super::quest_insets(Quest::Shut, &tune), None);
   }

   #[test]
   fn runs_of_short_panels_share_a_line() {
      assert_eq!(blocks(&[]), vec![]);
      assert_eq!(blocks(&[true, true]), vec![Block::Line(0, 2)]);
      assert_eq!(
         blocks(&[true, false, true, true, false]),
         vec![Block::Line(0, 1), Block::Card(1), Block::Line(2, 4), Block::Card(4)]
      );
   }

   #[test]
   fn a_line_is_shorter_than_one_card() {
      let card = super::FRAME_PX + super::TEXT_PX;
      assert!(super::line_height() < card / 1.5);
   }

   #[test]
   fn the_quest_card_takes_room_only_while_open() {
      assert_eq!(quest_room(None, false), None);
      assert_eq!(quest_room(Some(Some(280.0)), true), None);
      assert_eq!(quest_room(Some(Some(280.0)), false), Some(QuestRoom::Discord(280.0)));
      assert_eq!(quest_room(Some(Some(12.0)), false), Some(QuestRoom::Tuned));
      assert_eq!(quest_room(Some(None), false), Some(QuestRoom::Tuned));
   }

   #[test]
   fn the_stack_leaves_the_rail_only_with_room_for_the_account_row() {
      // A 72 px rail with its border, and 8 px beside the stack.
      assert!(fits(380.0, 73.0, 8.0));
      assert!(fits(329.0, 73.0, 8.0));
      assert!(!fits(328.0, 73.0, 8.0));
      // The narrowest the resize handle allows.
      assert!(!fits(264.0, 73.0, 8.0));
   }

   #[test]
   fn faces_past_twelve_join_the_chip() {
      let faces = super::Faces {
         urls: (0..15).map(|n| format!("https://cdn.discordapp.com/embed/avatars/{}.png", n % 6)).collect(),
         more: 2,
      };
      let (urls, more) = faces.shown();
      assert_eq!(urls.len(), super::MAX_FACES);
      assert_eq!(more, 5);
      let few = super::Faces { urls: vec!["a".into()], more: 0 };
      assert_eq!(few.shown(), (&["a".to_owned()][..], 0));
      assert!(super::Faces::default().is_empty());
   }

   #[test]
   fn an_unmeasured_gutter_never_fits() {
      assert!(!fits(432.0, 73.0, f32::NAN));
   }

   #[test]
   fn inner_cards_and_stream_watchers_match_expected_ids() {
      assert!(super::is_inner_card_id(b"activity-panel-go-live"));
      assert!(super::is_inner_card_id(b"panel-frame"));
      assert!(super::is_inner_card_id(b"rtc-panel"));
      assert!(!super::is_inner_card_id(b"user-panel-mute"));
      assert!(!super::is_inner_card_id(b"activity-panel-resize-handle"));
      assert!(super::is_go_live_card_id(b"activity-panel-go-live"));
      assert!(!super::is_go_live_card_id(b"activity-panel-card"));
      assert!(!super::is_go_live_card_id(b"rtc-panel"));
      let watchers = super::Panel {
         id: 99,
         image: None,
         title: super::STREAM_WATCHERS_MARKER.to_owned(),
         subtitle: "2".to_owned(),
         progress: None,
         buttons: Vec::new(),
      };
      assert!(super::is_stream_watchers_panel(&watchers));
   }
}
