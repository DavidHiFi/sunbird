//! Sizes for the user panel and the top of the server rail, from
//! `panel-tune.conf` in Sunbird's home: one `key=value` a line, px at 100%
//! zoom unless said otherwise. A missing key keeps its default, and deleting
//! the file resets them all. The file is read again within a second of it
//! changing, so a size can be tried without restarting Discord.

use std::{
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
   time::{
      Instant,
      SystemTime,
   },
};

const FILE: &str = "panel-tune.conf";

/// What the file sets, each with its default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tune {
   /// The room the Quest bar takes at the top of the panel stack.
   pub quest_room:     f32,
   /// How far down the room the Quest bar starts.
   pub quest_top:      f32,
   /// Extra clearance for the expiry line above the collapsed card's body.
   pub quest_header:   f32,
   /// Extra space at the top and left of the completed collapsed body.
   pub quest_indent: f32,
   pub quest_shift: f32,
   pub quest_outer: f32,
   /// Draws an opaque card behind the Quest bar, so nothing reads through.
   pub quest_card:     bool,
   /// The card's corner radius.
   pub quest_radius:   f32,
   /// The side of the mic, headset and gear boxes in the account row, as
   /// TestCord's Panel Layout draws them. `pair_width` is its old name. 0
   /// leaves Discord's.
   pub account_box:    f32,
   /// The room between those boxes.
   pub account_gap:    f32,
   /// The room Discord already leaves between them, taken off `account_gap`.
   pub account_own_gap: f32,
   /// Moves the three boxes right, closer to the panel's right edge.
   pub account_shift:  f32,
   /// Room between the end of the channel list and the top of the panel
   /// stack, on top of the stack's own gutter.
   pub list_gap:       f32,
   /// The row under the account row with the ping, memory and uptime.
   pub footer:         bool,
   pub footer_ping:    bool,
   pub footer_memory:  bool,
   pub footer_uptime:  bool,
   /// The ping, as a dot and `42ms`, on the line under the account name.
   pub name_ping:      bool,
   /// Plugin cards that are only a title and a line, like the call timer and
   /// voice quality, share one short line.
   pub compact_panels: bool,
   /// Every plugin card gets an opaque fill, so the channel list never reads
   /// through it.
   pub panel_fill:     bool,
   /// The Quest bar sits in the stack's flow, so opening it pushes the stack
   /// up instead of drawing over the cards and the channel list.
   pub quest_flow:     bool,
   /// The room an open Quest card takes above its bar, when Discord does not
   /// size it itself.
   pub quest_open:     f32,
   /// Seconds between ping readings outside a call.
   pub ping_every:     f32,
   /// The side of each button at the top of the server rail, like a folder.
   pub rail_blob:      f32,
   /// Their corner radius at rest.
   pub rail_radius:    f32,
   /// The icon in a button that has no count.
   pub rail_icon:      f32,
   /// A plugin's counts, like online friends and servers, share one button.
   pub rail_stack:     bool,
   /// Settings sits on the window's own blur, with the chat under it hidden
   /// while it is open. Off lays it on the theme's main colour made solid.
   pub settings_glass: bool,
   /// Milliseconds the pointer rests on an account button before its
   /// tooltip shows, up to 5000.
   pub tooltip_delay:  u16,
}

const DEFAULT: Tune = Tune {
   quest_room:    96.0,
   quest_top:     0.0,
   // The deadline ends 22 px from the top. Leave a gap before the progress ring.
   quest_header:  32.0,
   quest_indent:  0.0,
   quest_shift:   0.0,
   quest_outer:   0.0,
   quest_card:    true,
   quest_radius:  8.0,
   account_box:   36.0,
   account_gap:   6.0,
   account_own_gap: 0.0,
   account_shift: 0.0,
   list_gap:      0.0,
   footer:        true,
   footer_ping:   true,
   footer_memory: true,
   footer_uptime: true,
   name_ping:     true,
   compact_panels: true,
   panel_fill:    true,
   quest_flow:    true,
   quest_open:    260.0,
   ping_every:    30.0,
   rail_blob:     48.0,
   rail_radius:   16.0,
   rail_icon:     22.0,
   rail_stack:    true,
   settings_glass: true,
   tooltip_delay: 250,
};

impl Default for Tune {
   fn default() -> Self {
      DEFAULT
   }
}

impl Tune {
   /// `text`'s lines over the defaults. Unknown keys and bad values are
   /// skipped.
   pub fn parse(text: &str) -> Self {
      let mut tune = Self::default();
      for line in text.lines() {
         let line = line.trim();
         if line.starts_with('#') {
            continue;
         }
         let Some((key, value)) = line.split_once('=') else {
            continue;
         };
         let value = value.trim();
         let px = value.parse::<f32>().ok().filter(|px| px.is_finite() && *px >= 0.0);
         let on = match value {
            "1" | "on" | "true" | "yes" => Some(true),
            "0" | "off" | "false" | "no" => Some(false),
            _ => None,
         };
         let set_px = |slot: &mut f32| {
            if let Some(px) = px {
               *slot = px.min(1000.0);
            }
         };
         let set_on = |slot: &mut bool| {
            if let Some(on) = on {
               *slot = on;
            }
         };
         match key.trim() {
            "quest_room" => set_px(&mut tune.quest_room),
            "quest_top" => set_px(&mut tune.quest_top),
            "quest_header" => set_px(&mut tune.quest_header),
            "quest_indent" => set_px(&mut tune.quest_indent),
            "quest_shift" => set_px(&mut tune.quest_shift),
            "quest_outer" => set_px(&mut tune.quest_outer),
            "quest_card" => set_on(&mut tune.quest_card),
            "quest_radius" => set_px(&mut tune.quest_radius),
            "account_box" | "pair_width" => set_px(&mut tune.account_box),
            "account_gap" => set_px(&mut tune.account_gap),
            "account_own_gap" => set_px(&mut tune.account_own_gap),
            "account_shift" => set_px(&mut tune.account_shift),
            "list_gap" => set_px(&mut tune.list_gap),
            "footer" => set_on(&mut tune.footer),
            "footer_ping" => set_on(&mut tune.footer_ping),
            "footer_memory" => set_on(&mut tune.footer_memory),
            "footer_uptime" => set_on(&mut tune.footer_uptime),
            "name_ping" => set_on(&mut tune.name_ping),
            "compact_panels" => set_on(&mut tune.compact_panels),
            "panel_fill" => set_on(&mut tune.panel_fill),
            "quest_flow" => set_on(&mut tune.quest_flow),
            "quest_open" => set_px(&mut tune.quest_open),
            "ping_every" => set_px(&mut tune.ping_every),
            "rail_blob" => set_px(&mut tune.rail_blob),
            "rail_radius" => set_px(&mut tune.rail_radius),
            "rail_icon" => set_px(&mut tune.rail_icon),
            "rail_stack" => set_on(&mut tune.rail_stack),
            "settings_glass" => set_on(&mut tune.settings_glass),
            "tooltip_delay" => {
               if let Ok(ms) = value.parse::<u16>() {
                  tune.tooltip_delay = ms.min(5000);
               }
            },
            _ => {},
         }
      }
      tune.ping_every = tune.ping_every.max(5.0);
      tune.quest_header = tune.quest_header.min(40.0);
      tune.quest_indent = tune.quest_indent.min(64.0);
      tune.quest_shift = tune.quest_shift.min(32.0);
      tune.quest_outer = tune.quest_outer.min(32.0);
      tune.rail_blob = tune.rail_blob.max(24.0);
      tune
   }
}

static HOME: OnceLock<PathBuf> = OnceLock::new();

struct Cached {
   tune:    Tune,
   checked: Option<Instant>,
   stamp:   Option<SystemTime>,
}

static CACHE: Mutex<Cached> = Mutex::new(Cached {
   tune:    DEFAULT,
   checked: None,
   stamp:   None,
});

/// Where the file lives, from [`crate::prepare`].
pub fn set_home(home: &Path) {
   let _ = HOME.set(home.to_path_buf());
}

/// The sizes now, read again at most once a second when the file changed.
pub fn get() -> Tune {
   let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
   if cache.checked.is_some_and(|at| at.elapsed().as_secs_f32() < 1.0) {
      return cache.tune;
   }
   cache.checked = Some(Instant::now());
   let Some(home) = HOME.get() else {
      return cache.tune;
   };
   let path = home.join(FILE);
   let stamp = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok();
   if stamp != cache.stamp {
      cache.stamp = stamp;
      let text = std::fs::read_to_string(&path).unwrap_or_default();
      let tune = Tune::parse(&text);
      if tune != cache.tune {
         log::info!("panel tune: {tune:?}");
         cache.tune = tune;
      }
   }
   cache.tune
}

#[cfg(test)]
mod tests {
   use super::Tune;

   #[test]
   fn collapsed_quest_offsets_are_bounded() {
      let tune = Tune::parse("quest_shift=300\nquest_indent=900\nquest_outer=-12");
      assert_eq!((tune.quest_shift, tune.quest_indent, tune.quest_outer), (32.0, 64.0, 0.0));
   }

   #[test]
   fn quest_header_is_bounded_and_resettable() {
      assert_eq!(Tune::parse("quest_header=0").quest_header, 0.0);
      assert_eq!(Tune::parse("quest_header=90").quest_header, 40.0);
      assert_eq!(Tune::parse("quest_header=NaN").quest_header, 32.0);
   }

   #[test]
   fn the_static_cache_starts_at_the_defaults() {
      assert_eq!(super::CACHE.lock().unwrap().tune, Tune::default());
   }

   #[test]
   fn an_empty_file_keeps_every_default() {
      assert_eq!(Tune::parse(""), Tune::default());
   }

   #[test]
   fn lines_override_only_their_key() {
      let tune = Tune::parse("# sizes\nquest_room = 110\nfooter_memory=off\nrail_blob=x\nnope=3");
      assert!((tune.quest_room - 110.0).abs() < f32::EPSILON);
      assert!(!tune.footer_memory);
      assert!((tune.rail_blob - 48.0).abs() < f32::EPSILON);
      assert!(tune.footer_ping);
   }

   #[test]
   fn settings_glass_is_on_by_default_and_can_be_turned_off() {
      assert!(Tune::default().settings_glass);
      assert!(!Tune::parse("settings_glass=off").settings_glass);
   }

   #[test]
   fn the_old_pair_width_name_still_sizes_the_account_boxes() {
      assert!((Tune::parse("pair_width=32").account_box - 32.0).abs() < f32::EPSILON);
      assert!((Tune::parse("account_box=40").account_box - 40.0).abs() < f32::EPSILON);
   }

   #[test]
   fn the_account_row_defaults_to_testcords_panel_layout() {
      let tune = Tune::default();
      assert!((tune.account_box - 36.0).abs() < f32::EPSILON);
      assert!((tune.account_gap - 6.0).abs() < f32::EPSILON);
      assert!(tune.list_gap.abs() < f32::EPSILON);
   }

   #[test]
   fn the_tooltip_delay_reads_whole_milliseconds_up_to_five_seconds() {
      assert_eq!(Tune::default().tooltip_delay, 250);
      assert_eq!(Tune::parse("tooltip_delay=0").tooltip_delay, 0);
      assert_eq!(Tune::parse("tooltip_delay = 600").tooltip_delay, 600);
      assert_eq!(Tune::parse("tooltip_delay=60000").tooltip_delay, 5000);
      assert_eq!(Tune::parse("tooltip_delay=fast").tooltip_delay, 250);
   }

   #[test]
   fn the_stack_switches_default_on_and_turn_off_by_line() {
      let tune = Tune::default();
      assert!(tune.name_ping && tune.compact_panels && tune.panel_fill && tune.quest_flow);
      let off = Tune::parse("name_ping=off\ncompact_panels=0\npanel_fill=no\nquest_flow=false");
      assert!(!off.name_ping && !off.compact_panels && !off.panel_fill && !off.quest_flow);
   }

   #[test]
   fn ping_never_runs_faster_than_every_five_seconds() {
      assert!((Tune::parse("ping_every=1").ping_every - 5.0).abs() < f32::EPSILON);
   }
}
