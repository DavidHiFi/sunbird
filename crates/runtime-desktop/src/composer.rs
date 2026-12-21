//! The composer's Nitro gift button, which `phoenix.ui.hide("composer.gift")`
//! leaves out, and `phoenix.ui.addComposerButton`'s buttons, drawn ahead of
//! the chat bar's own through a detour on the bar's render. The same buttons
//! go in the account row too, for `phoenix.ui.addAccountButton`.

use std::sync::{
   Mutex,
   OnceLock,
   PoisonError,
   atomic::{
      AtomicU8,
      Ordering,
   },
};

use phoenix_sigs::locate::{
   CodePatch,
   apply_all,
   composer::composer_gift,
};

#[cfg(any(x86_desktop, arm64_desktop))]
pub mod input;

static GIFT: OnceLock<CodePatch> = OnceLock::new();
/// Plugins holding the gift button hidden.
static HIDERS: Mutex<usize> = Mutex::new(0);

/// Finds the gift button's branch from [`crate::prepare`], while the locator
/// indexes are built.
pub fn install(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::get("composer::composer_gift", || composer_gift(ix)) {
      Ok(patch) => {
         let _ = GIFT.set(patch);
      },
      Err(err) => log::warn!("composer gift: {err}, the gift button stays"),
   }
}

/// Hides the gift button until the matching `hide_gift(false)`. False when
/// this build's button was not found.
pub fn hide_gift(hide: bool) -> bool {
   let (Some(patch), Some(state)) = (GIFT.get(), phoenix_runtime::state()) else {
      return false;
   };
   let mut hiders = HIDERS.lock().unwrap_or_else(PoisonError::into_inner);
   let next = if hide {
      *hiders + 1
   } else {
      hiders.saturating_sub(1)
   };
   if (*hiders > 0) != (next > 0) {
      // SAFETY: all patch bytes lie in one aligned word, which the locator
      // checked, so a thread at the branch reads the old or the new opcode
      // whole.
      let written = unsafe { apply_all(&state.image, std::slice::from_ref(patch), hide) };
      if let Err(err) = written {
         log::error!("composer gift: {err}");
         return false;
      }
   }
   *hiders = next;
   true
}

/// DM sidebar rows `phoenix.ui.hide` takes by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
   Nitro,
   Shop,
   Quests,
}

impl Row {
   const ALL: [Self; 3] = [Self::Nitro, Self::Shop, Self::Quests];

   pub fn named(name: &str) -> Option<Self> {
      match name {
         "dm.nitro" => Some(Self::Nitro),
         "dm.shop" => Some(Self::Shop),
         "dm.quests" => Some(Self::Quests),
         _ => None,
      }
   }

   /// The `Div::id`s that draw the row.
   const fn ids(self) -> &'static [&'static [u8]] {
      match self {
         Self::Nitro => &[b"dm-nitro-row"],
         Self::Shop => &[b"dm-shop-row", b"dm-shop-row-item"],
         Self::Quests => &[b"dm-quests"],
      }
   }

   const fn bit(self) -> u8 {
      1 << self as u8
   }
}

/// The [`Row`]s plugins hold hidden, one bit each.
static HIDDEN_ROWS: AtomicU8 = AtomicU8::new(0);

/// Hides exactly `rows`, redrawing when that changes what shows.
pub fn hide_rows(rows: impl Iterator<Item = Row>) {
   let bits = rows.fold(0, |bits, row| bits | row.bit());
   if HIDDEN_ROWS.swap(bits, Ordering::AcqRel) != bits {
      crate::accessories::invalidate_discord_windows();
   }
}

fn row_hidden(id: &[u8]) -> bool {
   let bits = HIDDEN_ROWS.load(Ordering::Acquire);
   bits != 0
      && Row::ALL
         .into_iter()
         .any(|row| bits & row.bit() != 0 && row.ids().contains(&id))
}

pub mod buttons {
   use std::{
      cell::Cell,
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
            AtomicU64,
            Ordering,
         },
         mpsc,
      },
   };

   use phoenix_hook::image::Image;
   use phoenix_sigs::locate::{
      clickable,
      clickable::IdArg,
      composer,
      user_panel::{
         self,
         AccountActions,
      },
   };

   use crate::{
      gpui,
      gpui::{
         BtnSize,
         BtnVariant,
         RawAnyElement,
         RawDiv,
         RcFnVtbl,
         W_FULL,
         build_raw_button,
         flex,
         gpui_px,
         gpui_rems,
         h_row,
         push_any,
         push_div,
         push_raw_button,
         raw_div,
         str_to_any,
         style_div,
         svg_any,
         write_any,
      },
      js,
      modal,
   };
   use phoenix_runtime::wasm::{
      OWNED,
      imports,
   };

   /// A plugin button as the render draws it: its icon, else its label, in
   /// its `tint` while it has one.
   #[derive(PartialEq, Eq)]
   pub struct Button {
      pub id:    u64,
      /// The plugin that drew it, which places it in the account row.
      pub owner: String,
      pub label: String,
      /// The plugin's ARGB tint.
      pub tint:       Option<u32>,
      /// An ARGB box behind the icon, like the account row's muted mic.
      pub background: Option<u32>,
      /// The SVG the plugin passed as its icon, registered for drawing.
      pub icon:       Option<&'static str>,
      /// Whether the plugin says the button is on.
      pub active:     bool,
   }

   /// A layout plugin's account row layout, from `ui.set-account-layout`, and
   /// the id that takes it back.
   static LAYOUT: Mutex<Option<(u64, phoenix_runtime::AccountLayoutSpec)>> = Mutex::new(None);

   fn layout() -> Option<phoenix_runtime::AccountLayoutSpec> {
      LAYOUT
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .as_ref()
         .map(|(_, layout)| layout.clone())
   }

   /// Lays the account row out as `layout` says, as layout `id`.
   pub fn set_layout(id: u64, layout: phoenix_runtime::AccountLayoutSpec) {
      let mut held = LAYOUT.lock().unwrap_or_else(PoisonError::into_inner);
      if held.as_ref().is_some_and(|(_, known)| *known == layout) {
         *held = Some((id, layout));
         return;
      }
      *held = Some((id, layout));
      drop(held);
      log::info!("account buttons: a plugin set the layout");
      crate::user_panel::redraw();
   }

   /// Brings the file's layout back if layout `id` is the one showing.
   pub fn clear_layout(id: u64) {
      let mut held = LAYOUT.lock().unwrap_or_else(PoisonError::into_inner);
      if held.as_ref().is_some_and(|(known, _)| *known == id) {
         *held = None;
         drop(held);
         log::info!("account buttons: back to the file's layout");
         crate::user_panel::redraw();
      }
   }

   /// Where a plugin button goes.
   #[derive(Clone, Copy, PartialEq, Eq)]
   pub enum Place {
      /// The chat bar, ahead of the emoji button.
      Composer,
      /// The account row at the foot of the channel list, ahead of Mute.
      Account,
   }

   static BUTTONS: Mutex<Vec<Button>> = Mutex::new(Vec::new());
   static ACCOUNT: Mutex<Vec<Button>> = Mutex::new(Vec::new());
   /// The mounted Profiles action, or zero while the plugin has no mount.
   static ACCOUNT_PROFILE: AtomicU64 = AtomicU64::new(0);

   fn update_account_profile(buttons: &[Button]) {
      let id = buttons
         .iter()
         .find(|button| {
            button.id & OWNED != 0
               && button.owner == "hc-halo-account-panel-server-profile"
               && button.label == "Profiles"
         })
         .map_or(0, |button| button.id);
      ACCOUNT_PROFILE.store(id, Ordering::Release);
   }

   fn list(place: Place) -> &'static Mutex<Vec<Button>> {
      match place {
         Place::Composer => &BUTTONS,
         Place::Account => &ACCOUNT,
      }
   }

   type RenderFn = unsafe extern "C" fn(usize, usize, usize, usize, usize) -> RawAnyElement;

   static ORIG: OnceLock<RenderFn> = OnceLock::new();

   /// Adds or replaces the button with `button.id` in `place` and redraws if
   /// it changed.
   pub fn set(place: Place, button: Button) {
      let mut buttons = list(place).lock().unwrap_or_else(PoisonError::into_inner);
      match buttons.iter_mut().find(|known| known.id == button.id) {
         Some(known) if *known == button => return,
         Some(known) => *known = button,
         None => {
            buttons.push(button);
            if place == Place::Account {
               let order = ORDER.lock().unwrap_or_else(PoisonError::into_inner);
               // Stable, so buttons the layout doesn't name keep their mount
               // order, after the named ones.
               buttons.sort_by_key(|button| rank(&order, &button.owner));
            }
         },
      }
      if place == Place::Account {
         update_account_profile(&buttons);
      }
      drop(buttons);
      match place {
         Place::Composer => invalidate_composers(),
         Place::Account => crate::user_panel::redraw(),
      }
   }

   /// Whether the chat bar's button row is hooked in this build.
   pub fn hooked() -> bool {
      ORIG.get().is_some()
   }

   /// Whether account row buttons are drawn in this build: either through the
   /// `Node` hook (2.0.101321+) or through `Div::id` inside the `user-panels`
   /// render on older builds.
   pub fn account_hooked() -> bool {
      ACCOUNT_NODE_HOOKED.load(Ordering::Acquire)
         || (ACCOUNT_DIV_ID.load(Ordering::Acquire)
            && ORIG_ID.get().is_some()
            && crate::user_panel::hooked())
   }

   /// Whether the account buttons go in a row of their own above the account
   /// row (the "all top" layout of Halo's old client), so the row keeps the
   /// name and status.
   static ABOVE: AtomicBool = AtomicBool::new(false);
   /// Whether the account row's device-menu chevrons stay hidden, from a
   /// line `chevrons=hide` in the same file.
   static CHEVRONS_HIDDEN: AtomicBool = AtomicBool::new(false);
   /// The plugins whose account buttons come first, left to right, from a
   /// line `order=name,name` in the same file.
   static ORDER: Mutex<Vec<String>> = Mutex::new(Vec::new());

   /// Where `owner`'s account buttons go: its place in `order`, else last.
   fn rank(order: &[String], owner: &str) -> usize {
      order
         .iter()
         .position(|name| name == owner)
         .unwrap_or(order.len())
   }

   /// The plugin names on the `order=` line of the layout file `text`.
   fn parse_order(text: &str) -> Vec<String> {
      text
         .lines()
         .find_map(|line| line.trim().strip_prefix("order="))
         .unwrap_or_default()
         .split(',')
         .map(str::trim)
         .filter(|name| !name.is_empty())
         .map(str::to_owned)
         .collect()
   }

   /// The plugins whose account buttons stay beside Mute and Deafen even when
   /// the rest go above the account row, from a line `inline=name,name`.
   /// Fake mute and deafen are toggles of the real mic and headset, so they
   /// sit with them unless the file says otherwise.
   static INLINE: Mutex<Vec<String>> = Mutex::new(Vec::new());

   /// Kept beside Mute and Deafen when the file has no `inline=` line.
   const DEFAULT_INLINE: &[&str] = &[];

   /// The plugin names on the `inline=` line of the layout file `text`, else
   /// [`DEFAULT_INLINE`]. An empty `inline=` line keeps none inline.
   fn parse_inline(text: &str) -> Vec<String> {
      match text.lines().find_map(|line| line.trim().strip_prefix("inline=")) {
         Some(names) => names
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
         None => DEFAULT_INLINE.iter().map(|name| (*name).to_owned()).collect(),
      }
   }

   fn inline(owner: &str) -> bool {
      INLINE
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .iter()
         .any(|name| name == owner)
   }

   /// What turns [`ABOVE`] on, in Sunbird's home: a line `above=1`.
   const LAYOUT_FILE: &str = "account-buttons.conf";

   /// Reads where the account buttons go, from [`crate::prepare`]. In the
   /// account row unless [`LAYOUT_FILE`] says `above=1`.
   pub fn read_layout(home: &std::path::Path) {
      let text = std::fs::read_to_string(home.join(LAYOUT_FILE)).unwrap_or_default();
      let on = text.lines().any(|line| line.trim() == "above=1");
      let chevrons = text.lines().any(|line| line.trim() == "chevrons=hide");
      ABOVE.store(on, Ordering::Release);
      CHEVRONS_HIDDEN.store(chevrons, Ordering::Release);
      *ORDER.lock().unwrap_or_else(PoisonError::into_inner) = parse_order(&text);
      *INLINE.lock().unwrap_or_else(PoisonError::into_inner) = parse_inline(&text);
      log::info!(
         "account buttons: {}{}",
         if on { "in a row above the account row" } else { "in the account row" },
         if chevrons { ", device chevrons hidden" } else { "" }
      );
   }

   /// Whether this frame draws the account buttons in a row above the account
   /// row: the layout says so and a plugin has one.
   pub fn above() -> bool {
      let layout = layout();
      above_on(layout.as_ref())
         && ACCOUNT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|button| {
               !inline(&button.owner)
                  && !layout
                     .as_ref()
                     .is_some_and(|layout| layout.hidden.contains(&button.owner))
            })
   }

   /// Whether the layout puts account buttons above the account row: a
   /// layout plugin's word, else the file's.
   fn above_on(layout: Option<&phoenix_runtime::AccountLayoutSpec>) -> bool {
      layout
         .and_then(|layout| layout.above)
         .unwrap_or_else(|| ABOVE.load(Ordering::Acquire))
   }

   /// The colour behind the row of buttons above the account row, when a
   /// layout plugin set one.
   pub fn panel_background() -> Option<u32> {
      layout().and_then(|layout| layout.panel_background)
   }

   /// Stops drawing the buttons `ids`, wherever they are.
   pub fn remove(ids: &[u64]) {
      let [composer_changed, account_changed] = [Place::Composer, Place::Account].map(|place| {
         let mut buttons = list(place).lock().unwrap_or_else(PoisonError::into_inner);
         let before = buttons.len();
         buttons.retain(|button| !ids.contains(&button.id));
         if place == Place::Account && buttons.len() != before {
            update_account_profile(&buttons);
         }
         buttons.len() != before
      });
      if account_changed {
         crate::user_panel::redraw();
      }
      if composer_changed {
         invalidate_composers();
      }
   }

   pub(super) fn invalidate_composers() {
      crate::accessories::invalidate_discord_windows();
   }

   /// Hooks the chat bar's button row from [`crate::prepare`].
   pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
      let func = match crate::located::get("composer::composer_buttons", || {
         composer::composer_buttons(ix)
      }) {
         Ok(func) => func,
         Err(err) => {
            log::warn!("composer buttons: {err}, plugin buttons stay off");
            return;
         },
      };
      // SAFETY: runs from `prepare` before Discord's threads, and `detour` has
      // the render's signature on every desktop, five arguments and an
      // `AnyElement` returned through the return slot.
      let Some(orig) = (unsafe {
         crate::hook::<RenderFn>(
            image,
            func,
            detour as *const () as usize,
            "composer buttons: hook failed",
         )
      }) else {
         return;
      };
      let _ = ORIG.set(orig);
      log::info!("composer buttons: hooked the button row @ {func:#x}");
      let emoji =
         crate::located::get("composer::composer_emoji", || composer::composer_emoji(ix, func));
      match emoji {
         Ok(Some(emoji)) => install_emoji(image, emoji),
         Ok(None) => {},
         Err(err) => log::warn!("composer buttons: {err}, plugin buttons stay off"),
      }
      install_ids(image);
      install_account(image, ix);
      #[cfg(any(x86_desktop, arm64_desktop))]
      if ids_hooked() {
         super::input::install(image, ix);
      }
      install_tooltips(ix);
   }

   type ChildNodeFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
   type NodeNewFn = unsafe extern "C" fn() -> *mut c_void;
   type NodeComponentFn = unsafe extern "C" fn(
      *mut u8,
      *const u8,
      usize,
      *mut gpui::RcInner,
      *const RcFnVtbl,
      *mut c_void,
   ) -> *mut u8;
   type NodePushFn = unsafe extern "C" fn(*mut c_void, *mut u8) -> *mut c_void;

   struct AccountNodeFns {
      node_new:  NodeNewFn,
      component: NodeComponentFn,
      push:      NodePushFn,
   }

   const ACCOUNT_NODE_CAP: usize = 0x400;
   const ACCOUNT_NODE_KEY: &str = "sunbird-account-actions";

   static ACCOUNT_DIV_ID: AtomicBool = AtomicBool::new(false);
   static ACCOUNT_NODE_HOOKED: AtomicBool = AtomicBool::new(false);
   static ACCOUNT_NODE_FNS: OnceLock<AccountNodeFns> = OnceLock::new();
   static ORIG_ACCOUNT_CHILD: OnceLock<ChildNodeFn> = OnceLock::new();

   #[cfg(arm64_desktop)]
   type PairFn =
      unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize) -> *mut c_void;

   #[cfg(arm64_desktop)]
   static ORIG_ACCOUNT_PAIR: OnceLock<PairFn> = OnceLock::new();

   #[cfg(arm64_desktop)]
   thread_local! {
      /// The `account-input-pair` node just returned by the pair builder.
      static LAST_INPUT_PAIR: Cell<usize> = const { Cell::new(0) };
   }

   fn install_account(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
      let found = match crate::located::get("user_panel::account_actions", || {
         user_panel::account_actions(ix)
      }) {
         Ok(found) => found,
         Err(err) => {
            log::warn!("account buttons: {err}, account row buttons stay off");
            return;
         },
      };
      let AccountActions::Node {
         pair,
         append,
         child_node,
         component,
      } = found
      else {
         ACCOUNT_DIV_ID.store(true, Ordering::Release);
         return;
      };
      let ctor = match crate::sret_wrap(component.component) {
         Ok(ctor) => ctor,
         Err(err) => {
            log::warn!("account buttons: {err}, account row buttons stay off");
            return;
         },
      };
      // SAFETY: the locator checked each function's signature and ABI against
      // Discord's `row-ring` component builder.
      let fns = unsafe {
         AccountNodeFns {
            node_new:  std::mem::transmute::<usize, NodeNewFn>(component.node_new),
            component: std::mem::transmute::<usize, NodeComponentFn>(ctor),
            push:      std::mem::transmute::<usize, NodePushFn>(component.push),
         }
      };
      let _ = ACCOUNT_NODE_FNS.set(fns);

      #[cfg(not(arm64_desktop))]
      {
         let _ = (pair, child_node);
         // SAFETY: runs from `prepare` before Discord's threads; `append` is
         // the single `child_node(actions_row, input_pair)` call site.
         if let Some(orig) = unsafe {
            crate::hook_call::<ChildNodeFn>(
               image,
               append,
               account_append_detour as *const () as usize,
               "account buttons: append hook failed",
            )
         } {
            let _ = ORIG_ACCOUNT_CHILD.set(orig);
            ACCOUNT_NODE_HOOKED.store(true, Ordering::Release);
            log::info!("account buttons: hooked actions row append @ {append:#x}");
         }
      }

      #[cfg(arm64_desktop)]
      {
         let _ = append;
         // SAFETY: runs from `prepare` before Discord's threads; `pair` takes
         // `kind: u8` first (`0` for input pair) and returns the pair `Node`.
         let Some(orig_pair) = (unsafe {
            crate::hook::<PairFn>(
               image,
               pair,
               account_pair_detour as *const () as usize,
               "account buttons: pair hook failed",
            )
         }) else {
            return;
         };
         let _ = ORIG_ACCOUNT_PAIR.set(orig_pair);
         if child_node == crate::headers::arm64::child_node_addr() {
            ACCOUNT_NODE_HOOKED.store(true, Ordering::Release);
            log::info!("account buttons: hooked pair @ {pair:#x} (sharing header child_node)");
         } else if let Some(orig_child) = unsafe {
            crate::hook::<ChildNodeFn>(
               image,
               child_node,
               arm64_account_child_detour as *const () as usize,
               "account buttons: child_node hook failed",
            )
         } {
            let _ = ORIG_ACCOUNT_CHILD.set(orig_child);
            ACCOUNT_NODE_HOOKED.store(true, Ordering::Release);
            log::info!(
               "account buttons: hooked pair @ {pair:#x} and child_node @ {child_node:#x}"
            );
         }
      }
   }

   #[cfg(not(arm64_desktop))]
   unsafe extern "C" fn account_append_detour(
      row: *mut c_void,
      input_pair: *mut c_void,
   ) -> *mut c_void {
      let orig = *ORIG_ACCOUNT_CHILD.wait();
      let row = push_account_node(row);
      // SAFETY: forwards Discord's own `child_node(actions_row, input_pair)`.
      unsafe { orig(row, input_pair) }
   }

   #[cfg(arm64_desktop)]
   #[allow(clippy::too_many_arguments)]
   unsafe extern "C" fn account_pair_detour(
      a0: usize,
      a1: usize,
      a2: usize,
      a3: usize,
      a4: usize,
      a5: usize,
      a6: usize,
      a7: usize,
   ) -> *mut c_void {
      let orig = *ORIG_ACCOUNT_PAIR.wait();
      // SAFETY: forwards the pair builder's own arguments.
      let ret = unsafe { orig(a0, a1, a2, a3, a4, a5, a6, a7) };
      if a0 & 1 == 0 && !ret.is_null() {
         LAST_INPUT_PAIR.set(ret as usize);
      }
      ret
   }

   #[cfg(arm64_desktop)]
   unsafe extern "C" fn arm64_account_child_detour(
      node: *mut c_void,
      child: *mut c_void,
   ) -> *mut c_void {
      let orig = *ORIG_ACCOUNT_CHILD.wait();
      let node = arm64_before_child_node(node, child);
      // SAFETY: forwards `child_node`'s own arguments.
      unsafe { orig(node, child) }
   }

   /// Runs ahead of `child_node`: when `child` is the input pair recorded by
   /// `account_pair_detour`, swaps in the account actions row.
   #[cfg(arm64_desktop)]
   pub fn arm64_before_child_node(node: *mut c_void, child: *mut c_void) -> *mut c_void {
      let last = LAST_INPUT_PAIR.get();
      if last != 0 && child as usize == last {
         LAST_INPUT_PAIR.set(0);
         return push_account_node(node);
      }
      node
   }

   /// Pushes a GPUI component leaf holding the account buttons onto the
   /// actions row `node`, right ahead of the input pair.
   fn push_account_node(node: *mut c_void) -> *mut c_void {
      if node.is_null() || !gpui::located() {
         return node;
      }
      let empty = ACCOUNT
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .is_empty();
      if empty {
         return node;
      }
      let Some(fns) = ACCOUNT_NODE_FNS.get() else {
         return node;
      };
      let Some(rc) = gpui::alloc_rc_u64(1) else {
         return node;
      };
      let mut element = gpui::Scratch::<ACCOUNT_NODE_CAP>::zeroed();
      // SAFETY: `fns` was located and ABI-checked from Discord's `row-ring`
      // builder; `element` holds the component struct, `rc` is owned by the
      // component and freed by Discord using `ACCOUNT_NODE_VTBL`, and `push`
      // moves `element` into `node`.
      unsafe {
         let fallback = (fns.node_new)();
         (fns.component)(
            element.as_mut_ptr(),
            ACCOUNT_NODE_KEY.as_ptr(),
            ACCOUNT_NODE_KEY.len(),
            rc,
            &raw const ACCOUNT_NODE_VTBL,
            fallback,
         );
         (fns.push)(node, element.as_mut_ptr())
      }
   }

   static ACCOUNT_NODE_VTBL: RcFnVtbl = RcFnVtbl {
      drop_in_place: noop_drop as *const c_void,
      ..RcFnVtbl::for_u64(call_account_node as *const c_void)
   };

   fn render_account_element(app: usize) -> Option<RawAnyElement> {
      let element = panic::catch_unwind(AssertUnwindSafe(|| {
         gpui::with_app(ptr::with_exposed_provenance_mut(app), || {
            let row = build_account_row(false)?;
            gpui::div_any(row)
         })
      }))
      .ok()
      .flatten();
      element.or_else(|| gpui::div_any(raw_div()?))
   }

   /// `Fn::call(&self, (&mut Window, &mut App)) -> AnyElement` on x86-64.
   #[cfg(not(arm64_desktop))]
   unsafe extern "C" fn call_account_node(
      out: *mut RawAnyElement,
      _data: *const u64,
      _window: usize,
      app: usize,
   ) -> *mut RawAnyElement {
      if let Some(element) = render_account_element(app) {
         // SAFETY: `out` is Discord's `AnyElement` return slot.
         unsafe { out.write(element) };
      }
      out
   }

   /// `Fn::call(&self, (&mut Window, &mut App)) -> AnyElement` on arm64
   /// (`RawAnyElement` exceeds 16 bytes so `extern "C"` returns it via `x8`).
   #[cfg(arm64_desktop)]
   unsafe extern "C" fn call_account_node(
      _data: *const u64,
      _window: usize,
      app: usize,
   ) -> RawAnyElement {
      render_account_element(app).unwrap_or_else(RawAnyElement::zeroed)
   }

   static ORIG_EMOJI: OnceLock<RenderFn> = OnceLock::new();

   /// Hooks the emoji button's own render, where the bar names its wrapper
   /// once the button is a component of its own.
   fn install_emoji(image: &Image<'static>, func: usize) {
      // SAFETY: runs from `prepare` before Discord's threads, and the emoji
      // button's render has the bar's signature.
      if let Some(orig) = unsafe {
         crate::hook::<RenderFn>(
            image,
            func,
            emoji_detour as *const () as usize,
            "composer buttons: emoji button hook failed",
         )
      } {
         let _ = ORIG_EMOJI.set(orig);
         log::info!("composer buttons: hooked the emoji button @ {func:#x}");
      }
   }

   unsafe extern "C" fn emoji_detour(
      a0: usize,
      a1: usize,
      a2: usize,
      a3: usize,
      a4: usize,
   ) -> RawAnyElement {
      let orig = *ORIG_EMOJI
         .get()
         .expect("the detour only runs once ORIG_EMOJI is set");
      let in_bar = IN_BAR.replace(true);
      // SAFETY: forwards every argument to the render.
      let out = unsafe { orig(a0, a1, a2, a3, a4) };
      IN_BAR.set(in_bar);
      out
   }

   type DivIdFn = unsafe extern "C" fn(*mut RawDiv, *mut RawDiv, *const u8, usize) -> *mut RawDiv;

   static ORIG_ID: OnceLock<DivIdFn> = OnceLock::new();

   thread_local! {
      /// Whether this thread is inside the chat bar's render.
      static IN_BAR: Cell<bool> = const { Cell::new(false) };
   }

   /// The emoji button's wrapper, which the plugin buttons join.
   const ANCHOR: &[u8] = b"emoji-tooltip";
   /// The account row's microphone button and its menu chevron, which the
   /// account buttons go ahead of.
   const ACCOUNT_ANCHOR: &[u8] = b"account-input-pair";
   /// The account row's buttons are 2rem boxes around 1.25rem icons.
   const ACCOUNT_PAD_REMS: f32 = 0.375;
   const ACCOUNT_GAP_REMS: f32 = 0.5;
   /// The chat bar's icons sit 2.5rem apart, so they follow Discord's zoom:
   /// 1.25rem boxes with 1.25rem between ours, and less before the emoji
   /// button, whose element is wider than its icon.
   pub const ICON_REMS: f32 = 1.25;
   const GAP_REMS: f32 = 1.25;
   const EMOJI_GAP_REMS: f32 = 0.875;
   /// The bar puts less before the emoji button's wrapper than between its
   /// other buttons, measured 0.375rem short.
   const LEAD_REMS: f32 = 0.375;
   /// `CursorStyle::PointingHand`.
   const CURSOR_POINTING_HAND: u8 = 5;

   /// Hooks `Div::id`, where the chat bar names the emoji button's wrapper.
   /// arm64 returns the div through `x8`, which `hook_sret` adapts.
   fn install_ids(image: &Image<'static>) {
      let addr = crate::modal::DIV_ID.load(Ordering::Acquire);
      if addr == 0 {
         return;
      }
      // SAFETY: runs from `prepare` before Discord's threads, and `id_detour`
      // has `Div::id`'s signature with the return slot first.
      if let Some(orig) = unsafe {
         crate::hook_sret::<DivIdFn>(
            image,
            addr,
            id_detour as *const () as usize,
            "composer buttons: Div::id hook failed",
         )
      } {
         let _ = ORIG_ID.set(orig);
      }
   }

   unsafe extern "C" fn id_detour(
      out: *mut RawDiv,
      div: *mut RawDiv,
      id: *const u8,
      len: usize,
   ) -> *mut RawDiv {
      const DISPLAY_NONE: u8 = 3;
      let orig = *ORIG_ID
         .get()
         .expect("the detour only runs once ORIG_ID is set");
      // SAFETY: forwards `Div::id`'s own arguments.
      let out = unsafe { orig(out, div, id, len) };
      if out.is_null() || id.is_null() {
         return out;
      }
      // SAFETY: the id, `len` bytes.
      let id = unsafe { std::slice::from_raw_parts(id, len) };
      if super::row_hidden(id) {
         // SAFETY: `out` holds the div `Div::id` just returned.
         style_div(unsafe { &mut *out }, |s| s.set(s.at.display, DISPLAY_NONE));
      }
      #[cfg(x86_desktop)]
      crate::voice_panel::note(id, out);
      #[cfg(x86_desktop)]
      crate::panel_fit::named(id, out, crate::panel_fit::account_row());
      crate::modal::note_body(id, out);
      let in_bar = IN_BAR.get();
      let in_panel = crate::user_panel::inside();
      #[cfg(any(x86_desktop, arm64_desktop))]
      let in_box = in_bar || super::input::in_field();
      #[cfg(any(x86_desktop, arm64_desktop))]
      if in_box && id == b"composer-field" {
         super::input::FIELD_DRAWN.set(true);
      }
      #[cfg(any(x86_desktop, target_os = "macos"))]
      if in_box && id == b"autocomplete-listbox" {
         super::input::LIST_DRAWN.set(true);
      }
      if in_bar && id == ANCHOR {
         let _ = panic::catch_unwind(AssertUnwindSafe(|| join(out)));
      } else if in_panel && crate::user_panel::is_anchor(id) {
         crate::user_panel::join(out);
      } else if in_panel && id == ACCOUNT_ANCHOR {
         let _ = panic::catch_unwind(AssertUnwindSafe(|| join_account(out)));
      } else {
         if in_panel {
            crate::user_panel::note_panel_div(id, out);
         }
         crate::user_panel::clear_under(id, out);
      }
      out
   }

   /// Whether the arrows beside Mute and Deafen stay hidden. `voice_panel`
   /// hooks the `Div::id` that names them.
   #[cfg(x86_desktop)]
   pub fn chevrons_hidden() -> bool {
      layout()
         .and_then(|layout| layout.hide_chevrons)
         .unwrap_or_else(|| CHEVRONS_HIDDEN.load(Ordering::Acquire))
   }

   /// Whether `Div::id` is hooked, which `phoenix.ui.addUserPanel` draws
   /// through too.
   pub fn ids_hooked() -> bool {
      ORIG_ID.get().is_some()
   }

   /// Lays the emoji button's wrapper out as a row and puts the plugin buttons
   /// in it, ahead of the emoji button Discord adds next.
   fn join(wrapper: *mut RawDiv) {
      const ALIGN_CENTER: u8 = 4;
      let buttons = BUTTONS.lock().unwrap_or_else(PoisonError::into_inner);
      if buttons.is_empty() {
         return;
      }
      // SAFETY: `wrapper` holds the div `Div::id` just returned, and gets back
      // the div it becomes.
      let div = unsafe { ptr::read(wrapper) };
      let Some(mut div) = flex(div) else {
         return;
      };
      style_div(&mut div, |s| {
         s.lengths(&s.at.gap, gpui_rems(EMOJI_GAP_REMS));
         s.set(s.at.align_items, ALIGN_CENTER);
      });
      let Some(mut ours) = h_row(0.0, false) else {
         return;
      };
      style_div(&mut ours, |s| {
         s.lengths(&s.at.gap, gpui_rems(GAP_REMS));
         s.length(s.at.padding[3], gpui_rems(LEAD_REMS));
      });
      for button in buttons.iter() {
         if let Some(cell) = icon_button(button, gpui_rems(ICON_REMS), gpui_rems(0.0)) {
            ours = push_cell(ours, cell, button, "sunbird-composer");
         }
      }
      drop(buttons);
      div = push_div(div, ours);
      // SAFETY: as above.
      unsafe { ptr::write(wrapper, div) };
      crate::health::slot_drawn(phoenix_runtime::MountSlot::ComposerActions);
   }

   /// Builds the row of account buttons, with right padding when nested inside
   /// `account-input-pair` on pre-2.0.101321 builds. With the rest above the
   /// row in the user panel stack, only the inline plugins' buttons (fake
   /// mute and deafen) stay here beside Mute.
   fn build_account_row(pad_right: bool) -> Option<RawDiv> {
      const ALIGN_CENTER: u8 = 4;
      let split = above_on(layout().as_ref()) && crate::user_panel::hooked();
      let mut ours = row_where(|owner| !split || inline(owner))?;
      // Apart from Mute, so a boxed button reads as its own.
      style_div(&mut ours, |s| {
         s.set(s.at.align_items, ALIGN_CENTER);
         if pad_right {
            s.length(s.at.padding[1], gpui_rems(ACCOUNT_GAP_REMS));
         }
      });
      crate::health::slot_drawn(phoenix_runtime::MountSlot::AccountActions);
      Some(ours)
   }

   /// Puts the account buttons first in the microphone pair, so they sit
   /// ahead of Mute, in boxes the size of the row's own buttons.
   fn join_account(pair: *mut RawDiv) {
      let Some(ours) = build_account_row(true) else {
         return;
      };
      // SAFETY: `pair` holds the div `Div::id` just returned, and gets back the
      // div it becomes.
      let div = unsafe { ptr::read(pair) };
      // SAFETY: as above.
      unsafe { ptr::write(pair, push_div(div, ours)) };
   }

   /// The account buttons in a row, apart from each other, in boxes the size
   /// of the account row's own buttons; none without any.
   /// These are the ones above the account row, so the inline plugins'
   /// buttons are left for the row itself.
   pub fn account_row() -> Option<RawDiv> {
      row_where(|owner| !inline(owner))
   }

   /// [`account_row`] for the buttons of the owners `keep` takes.
   fn row_where(keep: impl Fn(&str) -> bool) -> Option<RawDiv> {
      let layout = layout().unwrap_or_default();
      let buttons = ACCOUNT.lock().unwrap_or_else(PoisonError::into_inner);
      let mut shown: Vec<&Button> = buttons
         .iter()
         .filter(|button| !layout.hidden.contains(&button.owner) && keep(&button.owner))
         .collect();
      if shown.is_empty() {
         return None;
      }
      if !layout.order.is_empty() {
         // Stable, so buttons the layout doesn't name stay after the named
         // ones in the order they had.
         shown.sort_by_key(|button| rank(&layout.order, &button.owner));
      }
      let sizes = AccountSizes::of(&layout);
      let mut ours = h_row(0.0, false)?;
      style_div(&mut ours, |s| {
         s.lengths(&s.at.gap, gpui_rems(sizes.gap));
      });
      for button in shown {
         let look = Look {
            radius:      sizes.radius,
            fill:        layout.fill,
            active_fill: layout
               .active_fill
               .filter(|_| layout.colorful.contains(&button.owner)),
            hover:       layout.hover,
            account:     true,
         };
         if let Some(cell) =
            icon_button_with(button, gpui_rems(sizes.icon), gpui_rems(sizes.pad), &look)
         {
            // With the panel menu's hover tracking found, its own tooltip
            // shows, solid like Discord's, so Mana's would only double it.
            ours = if crate::panel_menu::ready() {
               push_div(ours, cell)
            } else {
               push_cell(ours, cell, button, "sunbird-account")
            };
         }
      }
      drop(buttons);
      Some(ours)
   }

   /// The account row's sizes in rems, which follow Discord's zoom.
   #[derive(Debug, PartialEq)]
   struct AccountSizes {
      icon:   f32,
      pad:    f32,
      gap:    f32,
      radius: f32,
   }

   impl AccountSizes {
      /// The layout's px sizes at 100% zoom (16px a rem), else the account
      /// row's own: 1.25rem icons in 2rem boxes, 0.5rem apart.
      fn of(layout: &phoenix_runtime::AccountLayoutSpec) -> Self {
         const PX_PER_REM: f32 = 16.0;
         let icon = layout.icon_size.map_or(ICON_REMS, |px| px / PX_PER_REM);
         let pad = layout
            .button_size
            .map_or(ACCOUNT_PAD_REMS, |px| ((px / PX_PER_REM - icon) / 2.0).max(0.0));
         Self {
            icon,
            pad,
            gap: layout.gap.map_or(ACCOUNT_GAP_REMS, |px| px / PX_PER_REM),
            radius: layout.radius.map_or(BUTTON_RADIUS_REMS, |px| px / PX_PER_REM),
         }
      }
   }

   /// How a plugin button's box looks beyond its icon.
   struct Look {
      radius:      f32,
      /// ARGB behind the button while it is off, unless the button has a
      /// background of its own.
      fill:        Option<u32>,
      /// ARGB behind the button while it is on, with a white icon.
      active_fill: Option<u32>,
      /// ARGB of the hover box, else the theme's.
      hover:       Option<u32>,
      /// An account row button: a right click opens its plugin's menu
      /// instead of pressing it.
      account:     bool,
   }

   /// A sounding button's background is rounded 0.5rem.
   const BUTTON_RADIUS_REMS: f32 = 0.5;

   const PLAIN: Look = Look {
      radius:      BUTTON_RADIUS_REMS,
      fill:        None,
      active_fill: None,
      hover:       None,
      account:     false,
   };

   /// `row` with `cell` added, inside a tooltip of `button`'s label when
   /// tooltips were found. `prefix` names the tooltip's element.
   fn push_cell(mut row: RawDiv, cell: RawDiv, button: &Button, prefix: &str) -> RawDiv {
      match CLICKABLE.get() {
         Some(found) => {
            let id = format!("{prefix}-{}", button.id);
            push_any(&mut row, &mut tooltipped(cell, &id, &button.label, found, TOOLTIP_ABOVE));
            row
         },
         None => push_div(row, cell),
      }
   }

   /// Mana's `Clickable`, which the buttons sit in for their tooltips.
   static CLICKABLE: OnceLock<clickable::Clickable> = OnceLock::new();
   /// Bytes a `Clickable` is built in.
   const CLICKABLE_CAP: usize = 0x400;
   /// `TooltipPlacement::Above` and `Below`.
   const TOOLTIP_ABOVE: u8 = 0;
   const TOOLTIP_BELOW: u8 = 1;

   fn install_tooltips(ix: &crate::located::LazyIndex<'_>) {
      let found = crate::located::get("clickable::clickable", || clickable::clickable(ix))
         .and_then(callable)
         .and_then(|found| {
            let div = gpui::layout().map(|layout| layout.div.size);
            if found.size > CLICKABLE_CAP
               || found.inner + found.inner_size > found.size
               || div != Some(found.inner_size)
            {
               return Err(format!(
                  "Clickable is {:#x} bytes with a {:#x}-byte Div, not {div:x?}",
                  found.size, found.inner_size
               ));
            }
            Ok(found)
         });
      match found {
         Ok(found) => {
            let _ = CLICKABLE.set(found);
         },
         Err(err) => log::warn!("composer buttons: {err}, buttons have no tooltips"),
      }
   }

   /// `found` with `new` and `into_any` callable with the return slot first,
   /// as arm64 takes it in `x8`.
   fn callable(found: clickable::Clickable) -> Result<clickable::Clickable, String> {
      if crate::X86_CODE {
         return Ok(found);
      }
      let thunk = |func: usize| {
         phoenix_hook::image::sret_caller(func)
            .ok_or_else(|| format!("no memory for a Clickable thunk to {func:#x}"))
      };
      Ok(clickable::Clickable {
         new: thunk(found.new)?,
         into_any: thunk(found.into_any)?,
         ..found
      })
   }

   /// `cell` inside a Mana `Clickable` with element id `id`, which shows
   /// `label` as its tooltip on the `placement` side of it.
   fn tooltipped(
      cell: RawDiv,
      id: &str,
      label: &str,
      found: &clickable::Clickable,
      placement: u8,
   ) -> RawAnyElement {
      type NewFn =
         unsafe extern "C" fn(*mut u8, *const u8, usize, *mut gpui::SharedString) -> *mut u8;
      #[repr(C)]
      struct NamedInteger {
         name: *const u8,
         len:  usize,
         key:  u64,
      }
      type NewByIdFn =
         unsafe extern "C" fn(*mut u8, *const NamedInteger, *mut gpui::SharedString) -> *mut u8;
      type IntoAnyFn = unsafe extern "C" fn(*mut RawAnyElement, *mut u8) -> *mut RawAnyElement;
      let mut inner = std::mem::MaybeUninit::<RawAnyElement>::uninit();
      write_any(cell, inner.as_mut_ptr());
      let id = gpui::intern_str(id);
      let mut label = gpui::SharedString::from_str(label);
      let mut built = gpui::Scratch::<CLICKABLE_CAP>::zeroed();
      let mut out = std::mem::MaybeUninit::<RawAnyElement>::uninit();
      // SAFETY: `found` was located and checked at install: `new` builds a
      // `found.size`-byte `Clickable`, which `built` holds, taking the label
      // and the string or string/key pair `found.id` describes; the name is interned;
      // its `Div`, as large as ours, sits in it at `found.inner`, the
      // placement byte at `found.tooltip`; and `into_any` consumes it.
      unsafe {
         let mut inner = inner.assume_init();
         let into_any = std::mem::transmute::<usize, IntoAnyFn>(found.into_any);
         match found.id {
            IdArg::Str => {
               let new = std::mem::transmute::<usize, NewFn>(found.new);
               new(built.as_mut_ptr(), id.as_ptr(), id.len(), &raw mut label);
            },
            IdArg::NamedInteger => {
               let new = std::mem::transmute::<usize, NewByIdFn>(found.new);
               let element = NamedInteger { name: id.as_ptr(), len: id.len(), key: 0 };
               new(built.as_mut_ptr(), &raw const element, &raw mut label);
            },
         }
         // The inner `Div` need not sit aligned, so it moves out and back.
         let at = built.as_mut_ptr().add(found.inner);
         let mut div = RawDiv::zeroed();
         ptr::copy_nonoverlapping(at, div.as_mut_ptr(), found.inner_size);
         push_any(&mut div, &mut inner);
         ptr::copy_nonoverlapping(div.as_mut_ptr(), at, found.inner_size);
         built.put(found.tooltip, placement);
         into_any(out.as_mut_ptr(), built.as_mut_ptr());
         out.assume_init()
      }
   }
   /// `button` drawn like the chat bar's own, with its label as a tooltip
   /// where Mana's `Clickable` was found.
   pub fn element(button: &Button) -> Option<RawAnyElement> {
      let cell = icon_button(button, gpui_rems(ICON_REMS), gpui_rems(0.0))?;
      match CLICKABLE.get() {
         Some(found) => {
            let id = format!("sunbird-gif-{}", button.id);
            Some(tooltipped(cell, &id, &button.label, found, TOOLTIP_ABOVE))
         },
         None => gpui::div_any(cell),
      }
   }

   /// `button` for the title bar row: its icon `icon_px` wide with `pad_px`
   /// around it, and its tooltip below, as nothing shows above the row.
   pub fn title_cell(button: &Button, icon_px: f32, pad_px: f32) -> Option<RawAnyElement> {
      let cell = icon_button(button, gpui_px(icon_px), gpui_px(pad_px))?;
      match CLICKABLE.get() {
         Some(found) => {
            let id = format!("sunbird-title-bar-{}", button.id);
            Some(tooltipped(cell, &id, &button.label, found, TOOLTIP_BELOW))
         },
         None => gpui::div_any(cell),
      }
   }

   /// `cell` with `label` as its tooltip above it where Mana's `Clickable`
   /// was found, `id` naming the tooltip's element.
   pub fn with_tooltip(cell: RawDiv, id: &str, label: &str) -> Option<RawAnyElement> {
      match CLICKABLE.get() {
         Some(found) => Some(tooltipped(cell, id, label, found, TOOLTIP_ABOVE)),
         None => gpui::div_any(cell),
      }
   }

   /// Whether button tooltips were found in this build.
   pub fn tooltips_ready() -> bool {
      CLICKABLE.get().is_some()
   }

   /// `cell` in a tooltip labeled `label`, where Mana's `Clickable` was
   /// found, for buttons other modules draw themselves.
   pub fn wrap_tooltip(
      cell: RawDiv,
      id: u64,
      label: &str,
      prefix: &str,
   ) -> Option<RawAnyElement> {
      let found = CLICKABLE.get()?;
      let id = format!("{prefix}-{id}");
      Some(tooltipped(cell, &id, label, found, TOOLTIP_ABOVE))
   }

   /// A button drawn like the chat bar's own: its icon in Discord's
   /// interactive icon color, or the plugin's tint while it has one, with
   /// `pad` around it.
   fn icon_button(button: &Button, icon_size: u64, pad: u64) -> Option<RawDiv> {
      icon_button_with(button, icon_size, pad, &PLAIN)
   }

   fn icon_button_with(button: &Button, icon_size: u64, pad: u64, look: &Look) -> Option<RawDiv> {
      const WHITE: u32 = 0xFFFF_FFFF;
      let active_fill = look.active_fill.filter(|_| button.active);
      let color = if active_fill.is_some() {
         gpui::argb_to_hsla(WHITE)
      } else {
         button.tint.map_or_else(
            || crate::mana_theme::color_to_hsla(crate::mana_theme::sunbird_palette().icon, None),
            gpui::argb_to_hsla,
         )
      };
      let background = active_fill.or(button.background).or(look.fill);
      let mut cell = h_row(0.0, false)?;
      style_div(&mut cell, |s| {
         s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
         // The hover box is rounded like a sounding button's background.
         s.lengths(&s.at.corner_radii, gpui_rems(look.radius));
         s.lengths(&s.at.padding, pad);
         if let Some(background) = background {
            s.solid_background(gpui::argb_to_hsla(background));
         }
      });
      #[cfg(all(windows, x86_desktop))]
      {
         let palette = crate::mana_theme::sunbird_palette();
         crate::gpui::hover_background(
            &mut cell,
            &format!("sunbird-icon-button-{}", button.id),
            look.hover.map_or_else(
               || {
                  crate::mana_theme::color_to_hsla(palette.bg_surface.mix(palette.text, 0.10), None)
               },
               gpui::argb_to_hsla,
            ),
         );
      }
      if let Some(mut icon) = button
         .icon
         .and_then(|path| svg_any(path, icon_size, color))
      {
         push_any(&mut cell, &mut icon);
      } else {
         let mut label = raw_div()?;
         style_div(&mut label, |s| {
            s.length(s.at.font_size, gpui_px(13.0));
            s.length(s.at.line_height, gpui_px(18.0));
            s.hsla(s.at.text_color, color);
         });
         let mut text = str_to_any(&button.label)?;
         push_any(&mut label, &mut text);
         cell = push_div(cell, label);
      }
      // The id is never 0, so the data pointer is never null.
      if look.account {
         modal::listen_mouse_down(&mut cell, button.id as *mut u8, &ACCOUNT_MOUSE_VTBL);
         crate::panel_menu::track(&mut cell, button.id, &button.owner, &button.label);
      } else {
         modal::listen_mouse_down(&mut cell, button.id as *mut u8, &MOUSE_VTBL);
      }
      Some(cell)
   }

   /// A press on a plugin button. It is zero-sized, so the button's id rides in
   /// its data pointer, which GPUI never reads or frees.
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

   /// A press on an account row button, which carries its id like
   /// [`MOUSE_VTBL`].
   static ACCOUNT_MOUSE_VTBL: RcFnVtbl = RcFnVtbl::zst(account_press as *const c_void);

   /// Where a `MouseDownEvent` keeps its button, and a right click's.
   const EVENT_BUTTON: usize = 0x10;
   const RIGHT_BUTTON: u8 = 3;

   static PROFILE_MOUSE_VTBL: RcFnVtbl = RcFnVtbl::zst(account_profile_press as *const c_void);

   /// The account stack owns the hit target. The avatar itself is an image
   /// on some builds and never reaches the named Div listener.
   pub fn profile_mounted() -> bool {
      ACCOUNT_PROFILE.load(Ordering::Acquire) != 0
   }

   pub fn listen_profile(target: &mut RawDiv) -> bool {
      modal::listen_mouse_down(target, ptr::dangling_mut::<u8>(), &PROFILE_MOUSE_VTBL)
   }

   /// Routes a right-click on Discord's own account avatar to the mounted
   /// Profiles action. If the mount disappeared after render, pass through.
   unsafe fn account_profile_press(
      _data: *const u8,
      event: *mut u8,
      phase: u8,
      hitbox: *const c_void,
      window: *const c_void,
      app: *mut u8,
   ) {
      let _ = panic::catch_unwind(|| {
         if phase != modal::PHASE_CAPTURE || event.is_null() || app.is_null() {
            return;
         }
         // SAFETY: GPUI passes the live MouseDownEvent.
         if unsafe { event.add(EVENT_BUTTON).read() } != RIGHT_BUTTON
            || !modal::hovered(hitbox, window)
         {
            return;
         }
         let id = ACCOUNT_PROFILE.load(Ordering::Acquire);
         if id != 0 && worker().send(id).is_ok() {
            // SAFETY: GPUI passes its live app during dispatch.
            unsafe { modal::stop_propagation(app) };
         }
      });
   }

   /// A right click opens the button's plugin menu, as TestCord's panel
   /// buttons do; any other press works as on any plugin button.
   ///
   /// Rust ABI like [`mouse_press`].
   unsafe fn account_press(
      data: *const u8,
      event: *mut u8,
      phase: u8,
      hitbox: *const c_void,
      window: *const c_void,
      app: *mut u8,
   ) {
      // SAFETY: GPUI passes the live `MouseDownEvent`.
      let right = !event.is_null() && unsafe { event.add(EVENT_BUTTON).read() } == RIGHT_BUTTON;
      if !right {
         if phase == modal::PHASE_BUBBLE && modal::hovered(hitbox, window) {
            crate::panel_menu::hide_tooltip();
         }
         // SAFETY: the same arguments, as GPUI passed them.
         unsafe { mouse_press(data, event, phase, hitbox, window, app) };
         return;
      }
      let _ = panic::catch_unwind(|| {
         if phase != modal::PHASE_BUBBLE || !modal::hovered(hitbox, window) {
            return;
         }
         // SAFETY: GPUI passes the live hitbox of the hovered button.
         if let Some(bounds) = unsafe { crate::panel_menu::bounds_of(hitbox) } {
            crate::panel_menu::open(data as u64, bounds);
         }
         // SAFETY: GPUI's live app, during its dispatch.
         unsafe { modal::stop_propagation(app) };
      });
   }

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
            let id = data as u64;
            // GPUI draws the picker over the toast a press may raise, so it
            // closes through Discord's own Ctrl+G, as `gif_menu` does.
            #[cfg(any(x86_desktop, target_os = "macos"))]
            if crate::gif_picker::holds(id) {
               crate::gpui_shortcuts::press_after_input(&[b"g"]);
            }
            let _ = worker().send(id);
         }
      });
   }

   unsafe extern "C" fn detour(
      a0: usize,
      a1: usize,
      a2: usize,
      a3: usize,
      a4: usize,
   ) -> RawAnyElement {
      let orig = *ORIG.get().expect("the detour only runs once ORIG is set");
      // The emoji button's wrapper is named while the bar renders.
      let in_bar = IN_BAR.replace(true);
      #[cfg(any(x86_desktop, arm64_desktop))]
      let previous_field = super::input::FIELD_DRAWN.replace(false);
      #[cfg(any(x86_desktop, target_os = "macos"))]
      let previous_list = super::input::LIST_DRAWN.replace(false);
      #[cfg(any(x86_desktop, target_os = "macos"))]
      // SAFETY: these are the original arguments in the slots checked by view_notify.
      unsafe {
         observe_app([a0, a1, a2, a3, a4]);
      }
      // SAFETY: forwards every argument to the render.
      let mut out = unsafe { orig(a0, a1, a2, a3, a4) };
      IN_BAR.set(in_bar);
      #[cfg(any(x86_desktop, arm64_desktop))]
      if super::input::FIELD_DRAWN.replace(previous_field) && super::input::bar_draws_field() {
         // SAFETY: the render has released its child borrows. Its pane,
         // Window and Context stay live until this detour returns.
         unsafe { super::input::apply(a0, a1, a3, a4) };
      }
      #[cfg(any(x86_desktop, target_os = "macos"))]
      super::input::LIST_DRAWN.set(previous_list);
      let _ = panic::catch_unwind(AssertUnwindSafe(|| decorate(&raw mut out)));
      out
   }

   #[cfg(any(x86_desktop, target_os = "macos"))]
   unsafe fn observe_app(args: [usize; 5]) {
      let Some(&cx) = crate::redraw::composer_window()
         .and_then(|slot| args.get(slot + 1))
         .filter(|&&cx| cx != 0)
      else {
         return;
      };
      // SAFETY: the locator verifies the hidden result slot, the Window,
      // and that this UI-thread render reads the App at the start of Context.
      unsafe {
         crate::redraw::observe_app(ptr::with_exposed_provenance::<*mut c_void>(cx).read());
      }
   }

   /// Puts the plugin buttons in a row ahead of the element `sret` holds, on
   /// desktops without the `Div::id` hook.
   fn decorate(sret: *mut RawAnyElement) {
      // Where the buttons join the emoji button, the bar is left as is.
      if ORIG_ID.get().is_some() {
         return;
      }
      let buttons = BUTTONS.lock().unwrap_or_else(PoisonError::into_inner);
      if buttons.is_empty() {
         return;
      }
      let Some(mut row) = h_row(4.0, false) else {
         return;
      };
      for button in buttons.iter() {
         let variant = if button.tint.is_some() {
            BtnVariant::Primary
         } else {
            BtnVariant::Secondary
         };
         let id = format!("sunbird-composer-{}", button.id);
         if let Some(built) = build_raw_button(
            &id,
            &button.label,
            variant,
            BtnSize::Small,
            &raw const PRESS_VTBL,
            button.id,
         ) {
            row = push_raw_button(row, built);
         }
      }
      drop(buttons);
      let Some(mut bar) = raw_div() else {
         return;
      };
      // The bar fills its parent, so it shrinks to the width the buttons leave.
      style_div(&mut row, |style| style.length(style.at.size[0], W_FULL));
      style_div(&mut bar, |style| {
         style.length(style.at.size[0], W_FULL);
         style.length(style.at.min_size[0], gpui_px(0.0));
         style.float(style.at.flex_shrink, 1.0);
      });
      // SAFETY: moves the rendered element out of `sret`, which gets it back or
      // the row holding it.
      let mut orig = unsafe { ptr::read(sret) };
      if !push_any(&mut bar, &mut orig) {
         // SAFETY: puts back the element read above, which nothing took.
         unsafe { ptr::write(sret, orig) };
         return;
      }
      write_any(push_div(row, bar), sret);
      crate::health::slot_drawn(phoenix_runtime::MountSlot::ComposerActions);
   }

   static PRESS_VTBL: RcFnVtbl = RcFnVtbl {
      drop_in_place: ptr::null(),
      size:          size_of::<u64>(),
      align:         align_of::<u64>(),
      call_once:     press as *const c_void,
      call_mut:      press as *const c_void,
      call:          press as *const c_void,
      extra:         ptr::null(),
   };

   unsafe extern "C" fn press(
      id: *const u64,
      _event: *const c_void,
      _window: *mut c_void,
      _app: *mut c_void,
   ) {
      if id.is_null() {
         return;
      }
      // SAFETY: GPUI passes a pointer to the `u64` payload of the `Rc` that
      // `build_raw_button` allocated.
      let id = unsafe { *id };
      let _ = worker().send(id);
   }

   fn worker() -> &'static mpsc::Sender<u64> {
      static WORKER: OnceLock<mpsc::Sender<u64>> = OnceLock::new();
      WORKER.get_or_init(|| {
         let (tx, rx) = mpsc::channel::<u64>();
         let _ = std::thread::Builder::new()
            .name("sunbird-composer".to_owned())
            .spawn(move || {
               while let Ok(id) = rx.recv() {
                  if id & OWNED != 0 {
                     imports::pressed(id);
                  } else if let Some(engine) = phoenix_runtime::engine() {
                     js::ui::press_composer_button(&engine, id);
                  }
               }
            });
         tx
      })
   }

   #[cfg(test)]
   mod tests {
      use super::{
         AccountSizes,
         parse_inline,
         parse_order,
         rank,
      };

      #[test]
      fn the_layout_orders_account_buttons() {
         let order = parse_order("above=1\norder=hc-random-voice, hc-solo-audio,\nchevrons=hide\n");
         assert_eq!(order, ["hc-random-voice", "hc-solo-audio"]);
         let mut row = ["other", "hc-solo-audio", "another", "hc-random-voice"];
         row.sort_by_key(|name| rank(&order, name));
         assert_eq!(row, ["hc-random-voice", "hc-solo-audio", "other", "another"]);
      }

      #[test]
      fn panel_layout_sizes_turn_into_rems() {
         // Halo's old layout: 22px icons in 34px boxes, 10px apart.
         let layout = phoenix_runtime::AccountLayoutSpec {
            icon_size: Some(22.0),
            button_size: Some(34.0),
            gap: Some(10.0),
            radius: Some(8.0),
            ..Default::default()
         };
         let sizes = AccountSizes::of(&layout);
         assert_eq!(sizes, AccountSizes { icon: 1.375, pad: 0.375, gap: 0.625, radius: 0.5 });
         // A box smaller than its icon gets no padding, never a negative one.
         let small = phoenix_runtime::AccountLayoutSpec {
            icon_size: Some(28.0),
            button_size: Some(24.0),
            ..Default::default()
         };
         assert!(AccountSizes::of(&small).pad.abs() < f32::EPSILON);
         let plain = AccountSizes::of(&phoenix_runtime::AccountLayoutSpec::default());
         assert_eq!(plain, AccountSizes { icon: 1.25, pad: 0.375, gap: 0.5, radius: 0.5 });
      }

      #[test]
      fn no_order_line_keeps_the_mount_order() {
         assert!(parse_order("above=1\n").is_empty());
      }

      #[test]
      fn no_plugins_stay_inline_by_default() {
         assert!(parse_inline("above=1\nchevrons=hide\n").is_empty());
         assert_eq!(
            parse_inline("above=1\ninline= hc-fake-voice, hc-solo-audio ,\n"),
            ["hc-fake-voice", "hc-solo-audio"]
         );
         assert!(parse_inline("above=1\ninline=\n").is_empty());
      }
   }
}
