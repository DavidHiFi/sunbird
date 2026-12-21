//! The row under the account row, as HaloCord had it: the ping, the memory
//! Discord holds, and how long it has been open.
//!
//! In a call the ping is the voice server's, from `voice_state`. Outside one
//! Phoenix has no gateway ping to read, so it is the time a connection to
//! Discord's gateway takes to open, measured every `ping_every` seconds. A
//! thread of its own reads both, since the command runner takes the store
//! lock, and redraws the panel when what it shows changes.

use std::{
   net::{
      TcpStream,
      ToSocketAddrs,
   },
   sync::{
      Mutex,
      Once,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicI32,
         Ordering,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

use crate::{
   gpui::{
      RawDiv,
      W_FULL,
      gpui_px,
      h_row,
      push_any,
      push_div,
      raw_div,
      str_to_any,
      style_div,
      svg_any,
      zoomed,
   },
   mana_theme,
   os::DesktopOs as _,
   panel_tune,
};

const GATEWAY: &str = "gateway.discord.gg:443";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// How often the thread looks at the call and the clock.
const TICK: Duration = Duration::from_secs(5);
const FONT_PX: f32 = 12.0;
const LINE_PX: f32 = 16.0;
const ICON_PX: f32 = 12.0;
const PAD_X_PX: f32 = 12.0;
const PAD_Y_PX: f32 = 6.0;
/// Height of the optional footer, excluding its one-pixel rule.
pub const CONTENT_HEIGHT: f32 = LINE_PX + 2.0 * PAD_Y_PX;
const CELL_GAP_PX: f32 = 4.0;
const ALIGN_CENTER: u8 = 4;
/// Pings under this are good and under [`SLOW_MS`] fair, as TestCord's
/// System & Ping Monitor colours them.
const GOOD_MS: i32 = 160;
const SLOW_MS: i32 = 260;
/// The room after the ping under the account name, before Discord's status.
const NAME_GAP_PX: f32 = 6.0;
/// Mocha yellow, for a fair ping.
const FAIR_ARGB: u32 = 0xFFF9_E2AF;

const DOT_SVG: &str =
   r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="4.5"/></svg>"#;
const CHIP_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path fill-rule="evenodd" d="M4 3.5h8a.5.5 0 0 1 .5.5v8a.5.5 0 0 1-.5.5H4a.5.5 0 0 1-.5-.5V4a.5.5 0 0 1 .5-.5zM5 5v6h6V5z"/><path d="M6 6.5h4v3H6zM5.5 1h1.25v2h-1.25zM9.25 1h1.25v2H9.25zM5.5 13h1.25v2h-1.25zM9.25 13h1.25v2H9.25zM1 5.5h2v1.25H1zM1 9.25h2v1.25H1zM13 5.5h2v1.25h-2zM13 9.25h2v1.25h-2z"/></svg>"#;
const CLOCK_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path fill-rule="evenodd" d="M8 1a7 7 0 1 1 0 14A7 7 0 0 1 8 1zm0 1.5a5.5 5.5 0 1 0 0 11 5.5 5.5 0 0 0 0-11z"/><path d="M7.25 4h1.5v3.6l2.4 1.4-.75 1.3-3.15-1.85z"/></svg>"#;

/// The last ping in ms, or -1 before the first reading.
static PING_MS: AtomicI32 = AtomicI32::new(-1);
static STARTED: OnceLock<Instant> = OnceLock::new();
static THREAD: Once = Once::new();
/// What the row showed last, so the thread redraws only on a change.
static SHOWN: Mutex<String> = Mutex::new(String::new());

/// The row, or none while it is off. Starts the reading thread the first
/// time.
pub fn row() -> Option<RawDiv> {
   let tune = panel_tune::get();
   if !tune.footer || !(tune.footer_ping || tune.footer_memory || tune.footer_uptime) {
      return None;
   }
   start();
   let palette = mana_theme::sunbird_palette();
   let muted = mana_theme::color_to_hsla(palette.text_muted, None);
   let line = mana_theme::color_to_hsla(palette.border, None);
   let mut row = h_row(0.0, true)?;
   style_div(&mut row, |s| {
      s.length(s.at.size[0], W_FULL);
      s.float(s.at.flex_shrink, 0.0);
      s.set(s.at.align_items, ALIGN_CENTER);
      s.length(s.at.padding[0], zoomed(PAD_Y_PX));
      s.length(s.at.padding[2], zoomed(PAD_Y_PX));
      s.length(s.at.padding[1], zoomed(PAD_X_PX));
      s.length(s.at.padding[3], zoomed(PAD_X_PX));
      s.length(s.at.border_widths[0], gpui_px(1.0));
      s.hsla(s.at.border_color, line);
   });
   let texts = texts(&tune);
   if tune.footer_ping {
      row = push_div(row, cell(DOT_SVG, dot_color(), &texts.ping, muted)?);
   }
   if tune.footer_memory {
      row = push_div(row, cell(CHIP_SVG, muted, &texts.memory, muted)?);
   }
   if tune.footer_uptime {
      row = push_div(row, cell(CLOCK_SVG, muted, &texts.uptime, muted)?);
   }
   *SHOWN.lock().unwrap_or_else(PoisonError::into_inner) = texts.joined();
   Some(row)
}

/// The ping as a dot and `42ms`, for the line under the account name, or
/// none while `name_ping` is off. Starts the reading thread the first time.
pub fn name_ping() -> Option<RawDiv> {
   let tune = panel_tune::get();
   if !tune.name_ping {
      return None;
   }
   start();
   let palette = mana_theme::sunbird_palette();
   let muted = mana_theme::color_to_hsla(palette.text_muted, None);
   let texts = texts(&tune);
   let mut cell = cell(DOT_SVG, dot_color(), &texts.ping, muted)?;
   style_div(&mut cell, |s| {
      s.float(s.at.flex_shrink, 0.0);
      s.length(s.at.padding[1], zoomed(NAME_GAP_PX));
   });
   *SHOWN.lock().unwrap_or_else(PoisonError::into_inner) = texts.joined();
   Some(cell)
}

/// How good a ping is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
   None,
   Good,
   Fair,
   Slow,
}

fn level(ping: i32) -> Level {
   if ping < 0 {
      Level::None
   } else if ping < GOOD_MS {
      Level::Good
   } else if ping < SLOW_MS {
      Level::Fair
   } else {
      Level::Slow
   }
}

/// The ping dot's colour now.
fn dot_color() -> [f32; 4] {
   let palette = mana_theme::sunbird_palette();
   match level(PING_MS.load(Ordering::Acquire)) {
      Level::None => mana_theme::color_to_hsla(palette.text_muted, None),
      Level::Good => mana_theme::color_to_hsla(palette.positive, None),
      Level::Fair => crate::gpui::argb_to_hsla(FAIR_ARGB),
      Level::Slow => mana_theme::color_to_hsla(palette.danger, None),
   }
}

/// An icon before its text.
fn cell(svg: &str, icon: [f32; 4], text: &str, color: [f32; 4]) -> Option<RawDiv> {
   let mut cell = h_row(CELL_GAP_PX, false)?;
   style_div(&mut cell, |s| {
      s.set(s.at.align_items, ALIGN_CENTER);
      s.length(s.at.font_size, zoomed(FONT_PX));
      s.length(s.at.line_height, zoomed(LINE_PX));
      s.hsla(s.at.text_color, color);
   });
   if let Some(mut icon) =
      crate::icons::register(svg).and_then(|path| svg_any(path, zoomed(ICON_PX), icon))
   {
      push_any(&mut cell, &mut icon);
   }
   let mut label = raw_div()?;
   let mut text = str_to_any(text)?;
   push_any(&mut label, &mut text);
   Some(push_div(cell, label))
}

struct Texts {
   ping:   String,
   memory: String,
   uptime: String,
}

impl Texts {
   fn joined(&self) -> String {
      format!("{}|{}|{}", self.ping, self.memory, self.uptime)
   }
}

fn texts(tune: &panel_tune::Tune) -> Texts {
   let ping = PING_MS.load(Ordering::Acquire);
   let memory = tune
      .footer_memory
      .then(|| crate::os::Os::memory_in_use().ok())
      .flatten();
   Texts {
      ping:   if ping < 0 { "-- ms".to_owned() } else { format!("{ping}ms") },
      memory: memory.map_or_else(|| "-- MB".to_owned(), |bytes| format!("{} MB", bytes >> 20)),
      uptime: uptime(STARTED.get().map_or(0, |at| at.elapsed().as_secs())),
   }
}

/// `secs` as "42s", "12m", "1h 5m" or "2d 3h".
fn uptime(secs: u64) -> String {
   let (mins, hours, days) = (secs / 60, secs / 3600, secs / 86_400);
   if days > 0 {
      format!("{days}d {}h", hours % 24)
   } else if hours > 0 {
      format!("{hours}h {}m", mins % 60)
   } else if mins > 0 {
      format!("{mins}m")
   } else {
      format!("{secs}s")
   }
}

/// Notes when Discord started, from [`crate::prepare`].
pub fn note_start() {
   let _ = STARTED.set(Instant::now());
}

fn start() {
   THREAD.call_once(|| {
      let spawned = std::thread::Builder::new()
         .name("sunbird-panel-footer".to_owned())
         .spawn(run);
      if let Err(err) = spawned {
         log::warn!("panel footer: {err}");
      }
   });
}

fn run() {
   let mut measured: Option<Instant> = None;
   loop {
      let tune = panel_tune::get();
      if (tune.footer && tune.footer_ping) || tune.name_ping {
         if let Some(ms) = call_ping() {
            PING_MS.store(ms, Ordering::Release);
         } else if measured.is_none_or(|at| at.elapsed().as_secs_f32() >= tune.ping_every) {
            measured = Some(Instant::now());
            PING_MS.store(gateway_ping().unwrap_or(-1), Ordering::Release);
         }
      }
      let now = texts(&tune).joined();
      let changed = *SHOWN.lock().unwrap_or_else(PoisonError::into_inner) != now;
      if changed && (tune.footer || tune.name_ping) {
         crate::user_panel::redraw();
      }
      std::thread::sleep(TICK);
   }
}

/// The voice server's ping while in a call.
fn call_ping() -> Option<i32> {
   let reply = phoenix_runtime::discord::command("voice_state", "{}").ok()?;
   parse_call_ping(&reply)
}

fn parse_call_ping(reply: &str) -> Option<i32> {
   let state: serde_json::Value = serde_json::from_str(reply).ok()?;
   if !state.get("connected")?.as_bool()? {
      return None;
   }
   let ms = state.get("ping_ms")?.as_f64()?;
   if ms < 0.0 {
      return None;
   }
   #[expect(clippy::cast_possible_truncation, reason = "a ping in ms fits an i32")]
   let ms = ms.round().min(f64::from(i32::MAX)) as i32;
   Some(ms)
}

/// How long a connection to Discord's gateway takes to open, in ms.
fn gateway_ping() -> Option<i32> {
   let addr = GATEWAY.to_socket_addrs().ok()?.next()?;
   let at = Instant::now();
   let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).ok()?;
   let ms = at.elapsed().as_millis();
   drop(stream);
   i32::try_from(ms).ok()
}

#[cfg(test)]
mod tests {
   use super::{
      Level,
      level,
      parse_call_ping,
      uptime,
   };

   #[test]
   fn ping_colours_follow_testcords_monitor() {
      assert_eq!(level(-1), Level::None);
      assert_eq!(level(42), Level::Good);
      assert_eq!(level(159), Level::Good);
      assert_eq!(level(160), Level::Fair);
      assert_eq!(level(259), Level::Fair);
      assert_eq!(level(260), Level::Slow);
   }

   #[test]
   fn uptime_reads_short() {
      assert_eq!(uptime(42), "42s");
      assert_eq!(uptime(12 * 60 + 5), "12m");
      assert_eq!(uptime(3600 + 5 * 60), "1h 5m");
      assert_eq!(uptime(2 * 86_400 + 3 * 3600), "2d 3h");
   }

   #[test]
   fn a_call_ping_needs_a_connection_and_a_reading() {
      assert_eq!(parse_call_ping(r#"{"connected":true,"ping_ms":41.6}"#), Some(42));
      assert_eq!(parse_call_ping(r#"{"connected":false,"ping_ms":41}"#), None);
      assert_eq!(parse_call_ping(r#"{"connected":true,"ping_ms":-1}"#), None);
      assert_eq!(parse_call_ping(r#"{"connected":true}"#), None);
   }
}
