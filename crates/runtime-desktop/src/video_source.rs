//! `set_video_source {id, kind}` for plugins (hc-deck's screen keys).
//!
//! The client command that starts a stream (`start_stream`) takes no
//! source, so a screen key has to choose one first. Discord keeps the
//! choice in its client state: a pick struct whose source string sits at
//! state `+0x1fb8` (a length word, a pointer, a length), read by the
//! stream-start pick function located as
//! [`phoenix_sigs::locate::stream::pick_apply`] when a stream starts.
//! This module intercepts the plugin command here instead of handing
//! Discord a name it does not know, remembers the asked source, and the
//! detour on that pick function writes the asked id and kind into the
//! pick just before Discord reads them. The next stream start then
//! shares the asked source; a start with nothing asked shares the pick
//! Discord already held, exactly as a UI pick would leave it.
//!
//! The offsets and the two tag words that guard them were read live from
//! the running client (2026-12-15, the build locators run against): the
//! detour refuses to write when either tag is not `1`, so a Discord
//! build that reshapes the pick keeps sharing its own choice instead of
//! a guessed one.

use std::sync::{
   Mutex,
   OnceLock,
   PoisonError,
   atomic::{
      AtomicBool,
      Ordering,
   },
};

use phoenix_hook::image::Image;
use serde::Deserialize;

use crate::client_commands::Error;

/// A request to choose what a stream shares: one screen from Discord's own
/// source list, by the id that list gave it.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
   pub id:   String,
   pub kind: String,
}

/// The longest source id a screen list entry carries, in chars. Longer than
/// that is not a source id any list hands out.
const MAX_ID: usize = 256;
/// The longest kind name (`screen`, `window`, ..), in chars.
const MAX_KIND: usize = 64;

/// Pick struct offsets inside the client state, measured live: lock byte,
/// the two variant tags, the source string triple and the kind byte.
const PICK_LOCK: usize = 0x1F90;
const PICK_TAG_A: usize = 0x1F98;
const PICK_TAG_B: usize = 0x1FA8;
const PICK_SOURCE_Q0: usize = 0x1FB8;
const PICK_SOURCE_PTR: usize = 0x1FC0;
const PICK_SOURCE_LEN: usize = 0x1FC8;
const PICK_KIND: usize = 0x1FD2;

/// The client state's shape as the running build holds it: both pick tags
/// are `1` for a guild stream pick.
const PICK_TAGS: u64 = 1;

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Command {
   #[serde(rename = "set_video_source")]
   SetVideoSource { id: Id, kind: Option<String> },
   #[serde(rename = "set_stream_source")]
   SetStreamSource { id: Id, kind: Option<String> },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Id {
   Text(String),
   Number(serde_json::Number),
}

impl Id {
   fn into_string(self) -> String {
      match self {
         Id::Text(text) => text,
         Id::Number(number) => number.to_string(),
      }
   }
}

/// Parses `request` as a video source ask. `None` when the request is not
/// one (every other command runs as before); `Some(Err(_))` when it is one
/// but malformed, which refuses like a not-yet-landed hook instead of
/// handing Discord a name it does not know.
#[must_use]
pub fn parse(request: &str) -> Option<Result<Request, Error>> {
   #[derive(Deserialize)]
   struct Kind {
      #[serde(rename = "type")]
      kind: String,
   }
   let kind = serde_json::from_str::<Kind>(request).ok()?.kind;
   if kind != "set_video_source" && kind != "set_stream_source" {
      return None;
   }
   let asked = match serde_json::from_str::<Command>(request) {
      Ok(Command::SetVideoSource { id, kind } | Command::SetStreamSource { id, kind }) => {
         Request {
            id:   id.into_string(),
            kind: kind.unwrap_or_else(|| "screen".to_owned()),
         }
      },
      Err(_) => return Some(Err(Error::Unavailable)),
   };
   Some(validate(asked))
}

fn validate(asked: Request) -> Result<Request, Error> {
   let clean = |value: &str, max: usize| {
      !value.is_empty()
         && value.chars().count() <= max
         && value.chars().all(|c| !c.is_control())
   };
   let kind_clean = clean(&asked.kind, MAX_KIND)
      && asked
         .kind
         .chars()
         .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
   if clean(&asked.id, MAX_ID) && kind_clean {
      Ok(asked)
   } else {
      Err(Error::Unavailable)
   }
}

/// The kind byte Discord stores for a source kind: window, camera and
/// activity beside the screen default.
fn kind_byte(kind: &str) -> u8 {
   match kind {
      "window" => 1,
      "camera" => 2,
      "activity" => 3,
      _ => 0,
   }
}

/// An asked source waiting for the next stream start. The id text is
/// leaked per ask so the pick can point at it: asks land on key presses,
/// a handful of short strings a run, never a growing store.
struct Pending {
   id:   &'static str,
   kind: u8,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static INSTALLED: AtomicBool = AtomicBool::new(false);

type PickFn = unsafe extern "C" fn(*mut usize) -> usize;

static ORIG_PICK: OnceLock<PickFn> = OnceLock::new();

/// Hooks the stream-start pick function so an asked source lands in the
/// pick just before Discord reads it. Without the hook (no locator match)
/// asks refuse, and callers fall back to sharing the held pick.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   match crate::located::VIDEO_PICK.get(ix) {
      Ok(addr) => {
         // SAFETY: the located pick function, whose signature `PickFn`
         // spells (the state cell pointer in, a value back).
         if let Some(orig) = unsafe {
            crate::hook::<PickFn>(
               image,
               addr,
               pick_detour as *const () as usize,
               "video_source: pick hook failed",
            )
         } {
            let _ = ORIG_PICK.set(orig);
            INSTALLED.store(true, Ordering::Release);
            log::info!("video_source: pick @ {addr:#x}");
         }
      },
      Err(err) => log::warn!("video_source: {err}"),
   }
}

/// Sets the video source to `asked` for the next stream start and answers
/// as a command reply would. Refuses until the pick hook is installed:
/// the caller then starts the stream with no source set, as it always did.
pub fn set(asked: &Request) -> Result<String, Error> {
   if !INSTALLED.load(Ordering::Acquire) {
      return Err(Error::Unavailable);
   }
   let text: &'static str = Box::leak(asked.id.clone().into_boxed_str());
   let mut pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
   *pending = Some(Pending {
      id:   text,
      kind: kind_byte(&asked.kind),
   });
   Ok("{}".to_owned())
}

/// Runs before the pick function copies the pick: writes an asked source
/// into the pick under its own lock, then runs the original.
unsafe fn pick_detour(cell: *mut usize) -> usize {
   let orig = *ORIG_PICK
      .get()
      .expect("the detour only runs once ORIG_PICK is set");
   let asked = PENDING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .take();
   if let Some(asked) = asked {
      // SAFETY: `cell` is the pick function's own argument, a live pointer
      // to the client state cell it is about to read.
      unsafe { apply_pick(*cell, &asked) };
   }
   // SAFETY: forwards the pick function's argument.
   unsafe { orig(cell) }
}

/// Writes `asked` into the pick at `state`, guarded by the pick's tags and
/// its spinlock so Discord never reads a half-written source string.
unsafe fn apply_pick(state: usize, asked: &Pending) {
   if state == 0 {
      return;
   }
   let base = state as *mut u8;
   // SAFETY: the tag offsets ride on the located pick function's state;
   // the guards below refuse any other shape before writing deeper.
   let (tag_a, tag_b) = unsafe {
      (
         *(base.add(PICK_TAG_A) as *const u64),
         *(base.add(PICK_TAG_B) as *const u64),
      )
   };
   if tag_a != PICK_TAGS || tag_b != PICK_TAGS {
      log::warn!(
         "video_source: pick tags {tag_a:#x}/{tag_b:#x}, not writing the asked source"
      );
      return;
   }
   let lock = unsafe { &*(base.add(PICK_LOCK) as *const std::sync::atomic::AtomicU8) };
   let mut held = false;
   for _ in 0..100_000 {
      if lock
         .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
         .is_ok()
      {
         held = true;
         break;
      }
      std::hint::spin_loop();
   }
   if !held {
      log::warn!("video_source: pick lock busy, not writing the asked source");
      return;
   }
   // SAFETY: the lock is held and the tags matched, so the string triple
   // and kind byte below are the pick's own fields.
   unsafe {
      *(base.add(PICK_SOURCE_Q0) as *mut u64) = asked.id.len() as u64;
      *(base.add(PICK_SOURCE_PTR) as *mut usize) = asked.id.as_ptr() as usize;
      *(base.add(PICK_SOURCE_LEN) as *mut u64) = asked.id.len() as u64;
      *base.add(PICK_KIND) = asked.kind;
   }
   lock.store(0, Ordering::Release);
   log::info!("video_source: pick source set to {} (kind {})", asked.id, asked.kind);
}

#[cfg(test)]
mod tests {
   use super::*;

   fn asked(request: &str) -> Option<Result<Request, Error>> {
      parse(request)
   }

   fn ok(request: &str) -> Request {
      asked(request)
         .expect("the request is a video source ask")
         .expect("the ask is well formed")
   }

   #[test]
   fn parses_set_video_source_with_a_screen_kind() {
      assert_eq!(
         ok(r#"{"type":"set_video_source","id":"screen:left","kind":"screen"}"#),
         Request {
            id:   "screen:left".to_owned(),
            kind: "screen".to_owned(),
         }
      );
   }

   #[test]
   fn parses_the_older_name_and_defaults_the_kind_to_screen() {
      assert_eq!(
         ok(r#"{"type":"set_stream_source","id":"screen:main"}"#),
         Request {
            id:   "screen:main".to_owned(),
            kind: "screen".to_owned(),
         }
      );
   }

   #[test]
   fn a_numeric_id_becomes_its_text() {
      assert_eq!(
         ok(r#"{"type":"set_video_source","id":7,"kind":"window"}"#),
         Request {
            id:   "7".to_owned(),
            kind: "window".to_owned(),
         }
      );
   }

   #[test]
   fn other_commands_are_not_ours() {
      assert!(asked(r#"{"type":"start_stream"}"#).is_none());
      assert!(asked(r#"{"type":"voice_screens"}"#).is_none());
      assert!(asked("not json").is_none());
   }

   #[test]
   fn a_malformed_ask_refuses_instead_of_reaching_discord() {
      for request in [
         r#"{"type":"set_video_source"}"#,
         r#"{"type":"set_video_source","id":""}"#,
         r#"{"type":"set_video_source","id":true}"#,
         r#"{"type":"set_video_source","id":"screen:left","kind":"scr een"}"#,
         r#"{"type":"set_video_source","id":"screen:left","kind":3}"#,
      ] {
         assert!(
            matches!(asked(request), Some(Err(Error::Unavailable))),
            "{request}"
         );
      }
      let long_id = format!(r#"{{"type":"set_video_source","id":"{}"}}"#, "x".repeat(MAX_ID + 1));
      assert!(matches!(asked(&long_id), Some(Err(Error::Unavailable))));
   }

   #[test]
   fn setting_a_source_refuses_until_the_pick_hook_is_installed() {
      let asked = Request {
         id:   "screen:left".to_owned(),
         kind: "screen".to_owned(),
      };
      assert!(matches!(set(&asked), Err(Error::Unavailable)));
   }

   #[test]
   fn kind_bytes_match_discord_kinds() {
      assert_eq!(kind_byte("screen"), 0);
      assert_eq!(kind_byte("screen-handle"), 0);
      assert_eq!(kind_byte("window"), 1);
      assert_eq!(kind_byte("camera"), 2);
      assert_eq!(kind_byte("activity"), 3);
      assert_eq!(kind_byte("anything-else"), 0);
   }
}
