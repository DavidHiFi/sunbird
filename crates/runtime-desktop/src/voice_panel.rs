//! The voice connected panel's HaloCord layout: resting docks on the noise
//! suppression and disconnect buttons, a hover ring on them and on the ping
//! chip, and the camera, stream, activities and soundboard buttons sharing
//! the row's width evenly, as TestCord's panel lays them out.
//!
//! Discord builds the whole panel in one render and sets each button's style
//! after naming it, so a style written when `Div::id` runs would be
//! overwritten. The detour on the render only marks the thread while it runs;
//! both `Div::id` detours hand the named buttons to [`note`], which keeps where
//! their styles live, and the styles go in once the render returns.
//!
//! `voice-panel.conf` in the Sunbird home tunes it live, one `key=value` per
//! line: `enabled`, `stretch` (off puts the call buttons on fixed `box`
//! squares), `box` and `radius` in px at 100% zoom, `ring` in whole
//! pixels, `docks`, and the ids each part is drawn for (`ping`, `noise`,
//! `disconnect`, and a comma list for `call`). Deleting the file restores the
//! defaults.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::HashSet,
   panic::{
      self,
      AssertUnwindSafe,
   },
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Arc,
      Mutex,
      OnceLock,
      PoisonError,
   },
   time::{
      Duration,
      Instant,
      SystemTime,
   },
};

use phoenix_hook::image::Image;

use crate::{
   gpui::{
      self,
      RawDiv,
      Style,
      Styled,
      gpui_px,
      zoomed,
   },
   mana_theme,
};

type RenderFn = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;
/// `Div::id::<ElementId>(out, div, &id)`.
type ElementIdFn = unsafe extern "C" fn(*mut RawDiv, *mut RawDiv, *const u8) -> *mut RawDiv;

static RENDER: OnceLock<RenderFn> = OnceLock::new();
static ELEMENT_ID: OnceLock<ElementIdFn> = OnceLock::new();
static CONF: OnceLock<PathBuf> = OnceLock::new();
static LIVE: Mutex<Option<Live>> = Mutex::new(None);
/// Ids already logged from inside the render, so the log names each once.
static LOGGED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// How many distinct ids the log names at most.
const LOG_CAP: usize = 96;
/// How often the render looks at the conf file's modified time.
const RECHECK: Duration = Duration::from_secs(1);
/// `ElementId::Name`'s tag, whose `SharedString` follows at `+8`.
const ELEMENT_NAME: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
   Ping,
   Noise,
   Disconnect,
   Call,
}

#[derive(Debug)]
struct Settings {
   enabled: bool,
   /// The call buttons share the row's width evenly instead of sitting on
   /// fixed `box_px` squares.
   stretch: bool,
   box_px:  f32,
   radius:  f32,
   ring:    f32,
   docks:   bool,
   ids:     Vec<(String, Part)>,
}

impl Default for Settings {
   fn default() -> Self {
      let call = ["rtc-camera", "rtc-stream", "rtc-activities", "rtc-soundboard"];
      let mut ids = vec![
         ("rtc-ping-chip".to_owned(), Part::Ping),
         ("rtc-noise".to_owned(), Part::Noise),
         ("rtc-disconnect".to_owned(), Part::Disconnect),
      ];
      ids.extend(call.iter().map(|id| ((*id).to_owned(), Part::Call)));
      Self {
         enabled: true,
         stretch: true,
         box_px: 48.0,
         radius: 8.0,
         ring: 1.0,
         docks: true,
         ids,
      }
   }
}

impl Settings {
   fn parse(text: &str) -> Self {
      let mut settings = Self::default();
      for line in text.lines() {
         let line = line.trim();
         if line.starts_with('#') {
            continue;
         }
         let Some((key, value)) = line.split_once('=') else { continue };
         let (key, value) = (key.trim(), value.trim());
         let flag = matches!(value, "1" | "true" | "on" | "yes");
         let px = value.parse::<f32>().ok().filter(|px| px.is_finite() && *px >= 0.0);
         match key {
            "enabled" => settings.enabled = flag,
            "docks" => settings.docks = flag,
            "stretch" => settings.stretch = flag,
            "box" => settings.box_px = px.map_or(settings.box_px, |px| px.clamp(16.0, 160.0)),
            "radius" => settings.radius = px.map_or(settings.radius, |px| px.min(80.0)),
            "ring" => settings.ring = px.map_or(settings.ring, |px| px.round().min(4.0)),
            "ping" => settings.set_ids(Part::Ping, value),
            "noise" => settings.set_ids(Part::Noise, value),
            "disconnect" => settings.set_ids(Part::Disconnect, value),
            "call" => settings.set_ids(Part::Call, value),
            _ => log::warn!("voice panel: unknown setting {key}"),
         }
      }
      settings
   }

   fn set_ids(&mut self, part: Part, list: &str) {
      self.ids.retain(|(_, had)| *had != part);
      self.ids.extend(
         list
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| (id.to_owned(), part)),
      );
   }

   fn part_of(&self, id: &[u8]) -> Option<Part> {
      self
         .ids
         .iter()
         .find(|(named, _)| named.as_bytes() == id)
         .map(|(_, part)| *part)
   }
}

/// The settings in force and when the conf file was last looked at.
struct Live {
   settings: Arc<Settings>,
   modified: Option<SystemTime>,
   checked:  Instant,
}

thread_local! {
   /// The settings of the render running on this thread, while it runs.
   static INSIDE: RefCell<Option<Arc<Settings>>> = const { RefCell::new(None) };
   /// The buttons the running render named, in order.
   static NOTED: RefCell<Vec<(Part, Styled)>> = const { RefCell::new(Vec::new()) };
   static DEPTH: Cell<u32> = const { Cell::new(0) };
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>, home: &Path) {
   if !crate::composer::buttons::ids_hooked() {
      log::warn!("voice panel: Div::id is not hooked, the voice panel keeps its look");
      return;
   }
   let found = match crate::located::VOICE_PANEL.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("voice panel: {err}, the voice panel keeps its look");
         return;
      },
   };
   let _ = CONF.set(home.join("voice-panel.conf"));
   // SAFETY: runs from `prepare` before Discord's threads, and
   // `element_id_detour` has `Div::id::<ElementId>`'s signature with the
   // return slot first.
   let Some(element_id) = (unsafe {
      crate::hook_sret::<ElementIdFn>(
         image,
         found.element_id,
         element_id_detour as *const () as usize,
         "voice panel: Div::id::<ElementId> hook failed",
      )
   }) else {
      return;
   };
   let _ = ELEMENT_ID.set(element_id);
   if !gpui::supports_hover_style() {
      log::warn!("voice panel: hover styles are not supported, the voice panel keeps its look");
      return;
   }
   // SAFETY: as above, and `render_detour` passes the render's four arguments
   // through and returns what it returns.
   if let Some(orig) = unsafe {
      crate::hook::<RenderFn>(
         image,
         found.render,
         render_detour as *const () as usize,
         "voice panel: render hook failed",
      )
   } {
      let _ = RENDER.set(orig);
      log::info!(
         "voice panel: render {:#x}, Div::id::<ElementId> {:#x}",
         found.render,
         found.element_id
      );
   }
}

/// The settings in force, read again when the conf file changed.
fn settings() -> Arc<Settings> {
   let mut live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(live) = live.as_ref()
      && live.checked.elapsed() < RECHECK
   {
      return Arc::clone(&live.settings);
   }
   let path = CONF.get();
   let modified = path
      .and_then(|path| std::fs::metadata(path).ok())
      .and_then(|meta| meta.modified().ok());
   let changed = live.as_ref().is_none_or(|live| live.modified != modified);
   let settings = if changed {
      let settings = Arc::new(
         path
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map_or_else(Settings::default, |text| Settings::parse(&text)),
      );
      log::info!("voice panel: {settings:?}");
      if live.is_some() {
         crate::accessories::invalidate_discord_windows();
      }
      settings
   } else {
      live.as_ref().map_or_else(Arc::default, |live| Arc::clone(&live.settings))
   };
   *live = Some(Live {
      settings: Arc::clone(&settings),
      modified,
      checked: Instant::now(),
   });
   settings
}

/// Leaves the render on unwind as well as on return.
struct Leave;

impl Drop for Leave {
   fn drop(&mut self) {
      DEPTH.set(DEPTH.get().saturating_sub(1));
      if DEPTH.get() == 0 {
         INSIDE.set(None);
      }
   }
}

unsafe extern "C" fn render_detour(a: usize, b: usize, c: usize, d: usize) -> usize {
   let orig = *RENDER
      .get()
      .expect("the detour only runs once RENDER is set");
   let settings = panic::catch_unwind(settings).ok().filter(|settings| settings.enabled);
   let Some(settings) = settings else {
      // SAFETY: forwards the render's own arguments.
      return unsafe { orig(a, b, c, d) };
   };
   let outer = DEPTH.get() > 0;
   if !outer {
      NOTED.with_borrow_mut(Vec::clear);
      INSIDE.set(Some(Arc::clone(&settings)));
   }
   DEPTH.set(DEPTH.get() + 1);
   let leave = Leave;
   // SAFETY: as above.
   let out = unsafe { orig(a, b, c, d) };
   drop(leave);
   if !outer {
      let noted = NOTED.take();
      let _ = panic::catch_unwind(AssertUnwindSafe(|| apply(&settings, &noted)));
   }
   out
}

unsafe extern "C" fn element_id_detour(
   out: *mut RawDiv,
   div: *mut RawDiv,
   id: *const u8,
) -> *mut RawDiv {
   let orig = *ELEMENT_ID
      .get()
      .expect("the detour only runs once ELEMENT_ID is set");
   let inside = INSIDE.with_borrow(Option::is_some);
   let in_panel = crate::user_panel::inside();
   let account = crate::panel_fit::account_row();
   // SAFETY: the caller's `ElementId`, read before `Div::id` takes it.
   let bytes = (!id.is_null()).then(|| unsafe { element_bytes(id) }).flatten();
   let fit = bytes.and_then(|bytes| crate::panel_fit::fit_for(bytes, account));
   let name = bytes
      .filter(|_| inside || account || in_panel)
      .and_then(|bytes| std::str::from_utf8(bytes).ok())
      .map(str::to_owned);
   // SAFETY: forwards `Div::id`'s own arguments.
   let out = unsafe { orig(out, div, id) };
   if out.is_null() {
      return out;
   }
   if let Some(fit) = fit {
      crate::panel_fit::apply(fit, out);
   }
   if let Some(name) = name {
      if account && name.ends_with(CHEVRON) {
         // SAFETY: `out` holds the div `Div::id` just returned.
         hide(unsafe { &mut *out });
      }
      if in_panel {
         crate::user_panel::note_panel_div(name.as_bytes(), out);
      }
      note(name.as_bytes(), out);
   }
   out
}

/// The end of the name Discord gives the device menu arrow beside Mute and
/// Deafen.
const CHEVRON: &str = "-chevron";

/// Takes `div` out of its row. The button around it may set its own display
/// when it draws, so it also leaves the layout and draws clear.
fn hide(div: &mut RawDiv) {
   const DISPLAY_NONE: u8 = 3;
   const POSITION_ABSOLUTE: u8 = 1;
   const OVERFLOW_HIDDEN: u8 = 2;
   static TOLD: std::sync::Once = std::sync::Once::new();
   gpui::style_div(div, |s| {
      s.set(s.at.display, DISPLAY_NONE);
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
      s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
      s.lengths(&s.at.max_size, gpui_px(0.0));
      s.float(s.at.opacity, 0.0);
   });
   TOLD.call_once(|| log::info!("user panel: device menu arrows hidden"));
}

/// The name of an `ElementId::Name`, uncopied.
///
/// # Safety
///
/// `id` points to a live `ElementId` that outlives `'a`.
unsafe fn element_bytes<'a>(id: *const u8) -> Option<&'a [u8]> {
   // SAFETY: the caller's `ElementId`, whose name sits after its tag.
   unsafe { (id.read() == ELEMENT_NAME).then(|| gpui::shared_bytes(id.add(8).cast())).flatten() }
}

/// Keeps the styles of the div `Div::id` just named `id` when it is a voice
/// panel button the running render draws.
pub fn note(id: &[u8], div: *mut RawDiv) {
   let Some(part) = INSIDE.with_borrow(|inside| {
      inside.as_ref().map(|settings| {
         log_once(id);
         settings.part_of(id)
      })
   }) else {
      return;
   };
   let Some(part) = part else { return };
   // SAFETY: `div` is the live div `Div::id` just returned.
   if let Some(styled) = unsafe { gpui::styled(div) } {
      NOTED.with_borrow_mut(|noted| noted.push((part, styled)));
   }
}

fn log_once(id: &[u8]) {
   let mut logged = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
   let logged = logged.get_or_insert_with(HashSet::new);
   if logged.len() < LOG_CAP {
      let id = String::from_utf8_lossy(id).into_owned();
      if !logged.contains(&id) {
         log::info!("voice panel: id {id}");
         logged.insert(id);
      }
   }
}

fn apply(settings: &Settings, noted: &[(Part, Styled)]) {
   let palette = mana_theme::sunbird_palette();
   let clear = mana_theme::color_to_hsla(palette.border, Some(0.0));
   let dock = mana_theme::color_to_hsla(palette.bg_surface, None);
   let dock_hover = mana_theme::color_to_hsla(palette.row_hover, None);
   let ring_width = gpui_px(settings.ring);
   let radius = zoomed(settings.radius);
   let ring = |style: &Style| style.lengths(&style.at.border_widths, ring_width);
   let share = call_share(noted.iter().filter(|(part, _)| *part == Part::Call).count());
   for &(part, styled) in noted {
      let accent = match part {
         Part::Ping => palette.positive,
         Part::Disconnect => palette.danger,
         Part::Noise | Part::Call => palette.accent,
      };
      let accent = mana_theme::color_to_hsla(accent, None);
      // SAFETY: the render that named these divs just returned them into the
      // panel it draws on this thread, and nothing touches them until it does.
      unsafe {
         gpui::restyle_hover(
            styled,
            |style| {
               ring(style);
               match part {
                  Part::Ping => style.hsla(style.at.border_color, clear),
                  Part::Noise | Part::Disconnect => {
                     style.hsla(style.at.border_color, clear);
                     if settings.docks {
                        style.solid_background(dock);
                        style.lengths(&style.at.corner_radii, radius);
                     }
                  },
                  Part::Call => {
                     if settings.stretch {
                        // Equal shares that shrink alike past the row's gaps,
                        // so every button ends up the same width.
                        style.length(style.at.size[0], gpui::fraction(share));
                        style.length(style.at.min_size[0], gpui_px(0.0));
                        style.length(style.at.max_size[0], gpui::W_FULL);
                        style.float(style.at.flex_shrink, 1.0);
                     } else {
                        let side = zoomed(settings.box_px);
                        style.length(style.at.size[0], side);
                        style.length(style.at.min_size[0], side);
                        style.length(style.at.max_size[0], side);
                        style.float(style.at.flex_shrink, 0.0);
                     }
                     style.lengths(&style.at.corner_radii, radius);
                  },
               }
            },
            |hover| {
               ring(hover);
               hover.hsla(hover.at.border_color, accent);
               if settings.docks && matches!(part, Part::Noise | Part::Disconnect) {
                  hover.solid_background(dock_hover);
               }
            },
         );
      }
   }
}

/// Each call button's share of the row when `count` of them are drawn.
fn call_share(count: usize) -> f32 {
   1.0 / f32::from(u16::try_from(count).unwrap_or(u16::MAX).max(1))
}

#[cfg(test)]
mod tests {
   use super::{
      Part,
      Settings,
      call_share,
   };

   #[test]
   fn call_buttons_share_the_row_evenly_by_default() {
      assert!(Settings::default().stretch);
      assert!((call_share(4) - 0.25).abs() < f32::EPSILON);
      assert!((call_share(3) * 3.0 - 1.0).abs() < 1e-6);
      assert!((call_share(0) - 1.0).abs() < f32::EPSILON);
      assert!(!Settings::parse("stretch=off").stretch);
   }

   #[test]
   fn defaults_name_every_button() {
      let settings = Settings::default();
      for (id, part) in [
         ("rtc-ping-chip", Part::Ping),
         ("rtc-noise", Part::Noise),
         ("rtc-disconnect", Part::Disconnect),
         ("rtc-camera", Part::Call),
         ("rtc-soundboard", Part::Call),
      ] {
         assert_eq!(settings.part_of(id.as_bytes()), Some(part), "{id}");
      }
      assert_eq!(settings.part_of(b"rtc-noise-tip"), None);
   }

   #[test]
   fn conf_tunes_and_clamps() {
      let settings = Settings::parse(
         "# tuned\nbox = 40\nring=1.6\nradius=-3\ndocks=off\nnoise=rtc-noise-hover\ncall=a, b\n",
      );
      assert!((settings.box_px - 40.0).abs() < f32::EPSILON);
      assert!((settings.ring - 2.0).abs() < f32::EPSILON);
      assert!((settings.radius - 8.0).abs() < f32::EPSILON);
      assert!(!settings.docks);
      assert_eq!(settings.part_of(b"rtc-noise"), None);
      assert_eq!(settings.part_of(b"rtc-noise-hover"), Some(Part::Noise));
      assert_eq!(settings.part_of(b"b"), Some(Part::Call));
      assert_eq!(settings.part_of(b"rtc-camera"), None);
   }
}
