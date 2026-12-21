//! Keeps the channel list where it is unless you asked to go somewhere.
//!
//! Discord brings the channel you join into view with an animated scroll. In a
//! long list the target it works out can be far past a row that is already on
//! screen, so the list runs away to the bottom. It also runs that scroll again
//! by itself while you sit in a call in a big server, as the voice rows under
//! the channel change, with nobody touching anything.
//!
//! So a long scroll goes ahead only when something just asked for it: a click
//! outside the list, such as a link, a server icon or the quick switcher, or a
//! channel keybind or Enter. A click or wheel turn in the list holds it, as the
//! channel you picked there is already on screen, and so does no input at all.
//! Short scrolls always go ahead.

use std::{
   ffi::c_void,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::channel::{
   self,
   ChannelReveal,
};

type ScrollFn =
   unsafe extern "C" fn(*mut c_void, *const *const u8, f64, *mut c_void, *mut c_void);

/// How long after a click elsewhere or a keybind a long scroll still counts
/// as asked for: a big server can take a few seconds to show its channels.
const ASKED: Duration = Duration::from_millis(5_000);

/// What the last input in the window was.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Input {
   /// A click at `x, y`, in window pixels.
   Click(f32, f32),
   /// A wheel turn at `x, y`, in window pixels.
   Wheel(f32, f32),
   /// A key that moves between channels: Enter, or one held with Ctrl or Alt.
   Key,
}

static REVEAL: OnceLock<ChannelReveal> = OnceLock::new();
static LAST: Mutex<Option<(Instant, Input)>> = Mutex::new(None);

fn note(input: Input) {
   *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), input));
}

/// A click or wheel turn landed at `x, y`, in window pixels.
pub fn touched(x: f32, y: f32, wheel: bool) {
   note(if wheel { Input::Wheel(x, y) } else { Input::Click(x, y) });
}

/// A key that can move between channels went down.
pub fn keyed() {
   note(Input::Key);
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("channel::channel_reveal", || channel::channel_reveal(ix))
   {
      Ok(found) => found,
      Err(err) => {
         log::warn!("channel hold: {err}");
         return;
      },
   };
   let _ = REVEAL.set(found);
   // SAFETY: the locator matched this call and its arguments, and it runs
   // before Discord draws.
   match unsafe { image.hook_call(found.site, &[], scroll as *const () as usize) } {
      Ok(_) => log::info!("channel hold: installed"),
      Err(err) => log::warn!("channel hold: {err}"),
   }
}

/// Whether to drop a scroll from `current` to `target` in a list at `bounds`,
/// `x, y, width, height`, given the last input and how long ago it was.
fn holds(bounds: [f32; 4], current: f64, target: f64, last: Option<(Duration, Input)>) -> bool {
   let [x, y, width, height] = bounds;
   if !bounds.iter().all(|side| side.is_finite()) || width <= 0.0 || height <= 0.0 {
      return false;
   }
   if (target - current).abs() <= f64::from(height) / 2.0 {
      return false;
   }
   let inside = |px: f32, py: f32| (x..x + width).contains(&px) && (y..y + height).contains(&py);
   match last {
      Some((ago, Input::Key)) => ago >= ASKED,
      Some((ago, Input::Click(px, py))) if !inside(px, py) => ago >= ASKED,
      // A click or wheel turn in the list, a wheel turn elsewhere, or nothing.
      _ => true,
   }
}

unsafe extern "C" fn scroll(
   id: *mut c_void,
   handle: *const *const u8,
   target: f64,
   window: *mut c_void,
   app: *mut c_void,
) {
   let found = REVEAL.wait();
   let last = LAST
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .map(|(when, input)| (when.elapsed(), input));
   // SAFETY: the native routine read both fields through this handle just
   // before this call, on this thread.
   let (current, bounds) = unsafe {
      let list = *handle;
      (
         list.add(found.offset).cast::<f64>().read_unaligned(),
         list.add(found.bounds).cast::<[f32; 4]>().read_unaligned(),
      )
   };
   if holds(bounds, current, target, last) {
      log::info!("channel hold: kept the list at {current:.0}, Discord wanted {target:.0}");
      return;
   }
   // SAFETY: the native call with its own arguments.
   unsafe {
      std::mem::transmute::<usize, ScrollFn>(found.scroll)(id, handle, target, window, app);
   }
}

#[cfg(test)]
mod tests {
   use std::time::Duration;

   use super::{
      Input,
      holds,
   };

   const LIST: [f32; 4] = [72.0, 100.0, 240.0, 800.0];
   const NOW: Duration = Duration::from_millis(200);
   const LATER: Duration = Duration::from_secs(8);

   #[test]
   fn a_long_jump_after_a_click_in_the_list_is_dropped() {
      let click = Some((NOW, Input::Click(150.0, 400.0)));
      assert!(holds(LIST, 900.0, 9000.0, click));
      assert!(holds(LIST, 9000.0, 900.0, click));
      let wheel = Some((LATER, Input::Wheel(150.0, 400.0)));
      assert!(holds(LIST, 900.0, 9000.0, wheel));
   }

   #[test]
   fn a_short_nudge_goes_ahead() {
      assert!(!holds(LIST, 900.0, 960.0, Some((NOW, Input::Click(150.0, 400.0)))));
      assert!(!holds(LIST, 900.0, 960.0, None));
   }

   #[test]
   fn a_click_elsewhere_still_brings_the_channel_into_view() {
      assert!(!holds(LIST, 900.0, 9000.0, Some((NOW, Input::Click(600.0, 400.0)))));
      assert!(!holds(LIST, 900.0, 9000.0, Some((NOW, Input::Click(150.0, 950.0)))));
   }

   #[test]
   fn a_channel_keybind_still_brings_the_channel_into_view() {
      assert!(!holds(LIST, 900.0, 9000.0, Some((NOW, Input::Key))));
   }

   #[test]
   fn sitting_in_a_call_with_nobody_touching_keeps_the_list_still() {
      assert!(holds(LIST, 900.0, 9000.0, None));
      assert!(holds(LIST, 900.0, 9000.0, Some((LATER, Input::Click(600.0, 400.0)))));
      assert!(holds(LIST, 900.0, 9000.0, Some((LATER, Input::Key))));
      assert!(holds(LIST, 900.0, 9000.0, Some((Duration::from_secs(600), Input::Click(150.0, 400.0)))));
   }

   #[test]
   fn a_wheel_turn_over_the_chat_does_not_ask_for_a_jump() {
      assert!(holds(LIST, 900.0, 9000.0, Some((NOW, Input::Wheel(600.0, 400.0)))));
   }

   #[test]
   fn an_unmeasured_list_is_left_alone() {
      assert!(!holds([0.0; 4], 0.0, 9000.0, None));
      assert!(!holds([f32::NAN; 4], 0.0, 9000.0, None));
   }
}
