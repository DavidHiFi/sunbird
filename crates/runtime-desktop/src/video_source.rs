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

use std::{
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   time::{
      Duration,
      Instant,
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

/// How long an ask waits for its stream start. A key press starts the
/// stream right after asking, so an older ask belongs to a start that never
/// came and must not steer a share picked by hand later.
const ASK_LIFE: Duration = Duration::from_secs(10);

/// The largest capacity a real pick string holds; anything above it (bar the
/// empty `Option` niche) means the fields are not where this build put them.
const MAX_CAP: u64 = 4096;
/// The capacity word Rust stores for `Option<String>::None`.
const NO_STRING: u64 = 1 << 63;

/// An asked source waiting for the next stream start.
struct Pending {
   id:   String,
   kind: u8,
   at:   Instant,
}

impl Pending {
   fn fresh(&self, now: Instant) -> bool {
      now.saturating_duration_since(self.at) <= ASK_LIFE
   }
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
   let mut pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
   *pending = Some(Pending {
      id:   asked.id.clone(),
      kind: kind_byte(&asked.kind),
      at:   Instant::now(),
   });
   Ok(r#"{"ok":null}"#.to_owned())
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
      .take()
      .filter(|asked| asked.fresh(Instant::now()));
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
   let written = unsafe { write_source(base, asked) };
   lock.store(0, Ordering::Release);
   if written {
      log::info!("video_source: pick source set to {} (kind {})", asked.id, asked.kind);
   } else {
      log::warn!("video_source: pick string has an unknown shape, not writing the asked source");
   }
}

/// Puts `asked` in the pick's `String` (capacity, pointer, length). Text that
/// fits goes into the buffer Discord already owns. Longer text is leaked and
/// stored with capacity 0: Discord frees its strings with an allocator of its
/// own, and a `String` of capacity 0 frees nothing, so memory of ours never
/// reaches it. Returns whether the fields looked like a `String` and were
/// written.
///
/// # Safety
///
/// `base` is a pick whose tags matched, with its lock held.
unsafe fn write_source(base: *mut u8, asked: &Pending) -> bool {
   // SAFETY: the caller's contract.
   unsafe {
      let cap = base.add(PICK_SOURCE_Q0).cast::<u64>();
      let ptr = base.add(PICK_SOURCE_PTR).cast::<*mut u8>();
      let len = base.add(PICK_SOURCE_LEN).cast::<u64>();
      let new_len = asked.id.len() as u64;
      let held = *cap;
      if held != NO_STRING && (held > MAX_CAP || *len > MAX_CAP || (*ptr).is_null()) {
         return false;
      }
      if held != NO_STRING && new_len <= held {
         std::ptr::copy_nonoverlapping(asked.id.as_ptr(), *ptr, asked.id.len());
      } else {
         *ptr = Box::leak(asked.id.clone().into_boxed_str()).as_mut_ptr();
         *cap = 0;
      }
      *len = new_len;
      *base.add(PICK_KIND) = asked.kind;
   }
   true
}

#[cfg(test)]
mod tests {
   use super::*;

   /// A pick as Discord holds it: tags set, unlocked, sharing `id`.
   fn pick(cap: u64, ptr: *mut u8, len: u64) -> Vec<u64> {
      let mut state = vec![0_u64; 0x2000 / 8];
      state[PICK_TAG_A / 8] = PICK_TAGS;
      state[PICK_TAG_B / 8] = PICK_TAGS;
      state[PICK_SOURCE_Q0 / 8] = cap;
      state[PICK_SOURCE_PTR / 8] = ptr as u64;
      state[PICK_SOURCE_LEN / 8] = len;
      state
   }

   fn ask(id: &str) -> Pending {
      Pending {
         id:   id.to_owned(),
         kind: 0,
         at:   Instant::now(),
      }
   }

   fn source(state: &[u64]) -> &str {
      let ptr = state[PICK_SOURCE_PTR / 8] as *const u8;
      let len = state[PICK_SOURCE_LEN / 8] as usize;
      // SAFETY: the test wrote both words from live strings.
      unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) }
   }

   #[test]
   fn a_source_that_fits_reuses_discords_buffer() {
      let mut held = b"screen-1111".to_vec();
      let mut state = pick(11, held.as_mut_ptr(), 11);
      unsafe { apply_pick(state.as_mut_ptr() as usize, &ask("screen-22")) };
      assert_eq!(source(&state), "screen-22");
      assert_eq!(state[PICK_SOURCE_PTR / 8], held.as_ptr() as u64);
      assert_eq!(state[PICK_SOURCE_Q0 / 8], 11, "capacity stays Discord's");
   }

   #[test]
   fn a_longer_source_is_stored_so_discord_never_frees_it() {
      let mut held = b"s-1".to_vec();
      let mut state = pick(3, held.as_mut_ptr(), 3);
      unsafe { apply_pick(state.as_mut_ptr() as usize, &ask("screen-222222")) };
      assert_eq!(source(&state), "screen-222222");
      assert_eq!(state[PICK_SOURCE_Q0 / 8], 0);
   }

   #[test]
   fn a_pick_of_another_shape_is_left_alone() {
      let mut held = b"screen-1111".to_vec();
      let mut wrong_tag = pick(11, held.as_mut_ptr(), 11);
      wrong_tag[PICK_TAG_B / 8] = 2;
      let mut wrong_cap = pick(u64::from(u32::MAX), held.as_mut_ptr(), 11);
      for state in [&mut wrong_tag, &mut wrong_cap] {
         let before = state.clone();
         unsafe { apply_pick(state.as_mut_ptr() as usize, &ask("screen-22")) };
         assert_eq!(*state, before);
      }
      assert_eq!(held, b"screen-1111");
   }

   #[test]
   fn an_old_ask_does_not_steer_a_later_share() {
      let asked = ask("screen-22");
      assert!(asked.fresh(asked.at + Duration::from_secs(1)));
      assert!(!asked.fresh(asked.at + ASK_LIFE + Duration::from_secs(1)));
   }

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
