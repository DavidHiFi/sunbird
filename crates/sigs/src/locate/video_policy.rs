//! Discord's video policy, which cuts incoming video and Go Live 30 s after
//! the app is hidden (its "hidden-app timer").
//!
//! `set_app_visible(&mut policy, visible, now)` keeps the app's visibility in
//! the policy: hiding starts the timer, showing clears it and resumes video.
//! It opens by comparing `visible` with the flag it keeps and returns early
//! when nothing changed:
//!
//! ```text
//! cmp sil, byte ptr [rdi + flag]
//! je  <return false>
//! ```

use crate::{
   Found,
   index::Index,
};

/// The video policy's `set_app_visible` and the byte it keeps the app's
/// visibility in.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct AppVisible {
   pub func: usize,
   /// Offset of the `bool` in the policy.
   pub flag: usize,
}

/// Loaded only by `set_app_visible`, when the app hides.
const STARTED: &[u8] = b"video policy: hidden-app timer started";
/// Loaded only by `set_app_visible`, when the app shows again.
const SHOWN: &[u8] = b"video policy: app shown: incoming video and Go Live resume";

/// The one function that logs both the timer starting and the app showing.
///
/// It is chosen when it opens with the System V x86-64 compare of `visible`
/// (`sil`) against
/// a byte of the policy (`rdi`). Other ISAs and ABIs are refused.
pub fn set_app_visible(ix: &Index<'_>) -> Found<AppVisible> {
   let func = ix
      .literal(STARTED)
      .and(&ix.literal(SHOWN))
      .one("the video policy's set_app_visible")?;
   let head = ix
      .image
      .read(func.start, 6)
      .ok_or_else(|| format!("{func:?} is outside the image"))?;
   match *head {
      // cmp sil, byte ptr [rdi + disp8]; je rel32 | je rel8
      [0x40, 0x3a, 0x77, flag, 0x0f, 0x84] | [0x40, 0x3a, 0x77, flag, 0x74, _] => {
         Ok(AppVisible {
            func: func.start,
            flag: usize::from(flag),
         })
      },
      _ => Err(format!("{func:?} doesn't open by comparing sil with a byte of rdi")),
   }
}
