//! Tells plugins when the chat on screen moves to another channel
//! (`place-handler`), from the message box Discord draws: sampled a few times
//! a second, told once it stays on a new channel, at most once a second, so
//! two message boxes drawn in turn never flood plugins.

use std::{
   thread,
   time::{
      Duration,
      Instant,
   },
};

const SAMPLE: Duration = Duration::from_millis(250);
const MOST_OFTEN: Duration = Duration::from_secs(1);

pub fn start() {
   let started = thread::Builder::new()
      .name("sunbird-place-watch".to_owned())
      .spawn(|| {
         let mut told = 0;
         let mut seen = 0;
         let mut last = Instant::now().checked_sub(MOST_OFTEN).unwrap_or_else(Instant::now);
         loop {
            thread::sleep(SAMPLE);
            let now = crate::composer::input::drawn_channel().unwrap_or(0);
            let settled = now == seen;
            seen = now;
            if now == 0 || now == told || !settled || last.elapsed() < MOST_OFTEN {
               continue;
            }
            told = now;
            last = Instant::now();
            phoenix_runtime::place_changed(now);
         }
      });
   if let Err(err) = started {
      log::warn!("place watch: {err}");
   }
}
