//! The voice connected panel above the user area, which the runtime restyles
//! after Discord draws it.
//!
//! One render builds the whole panel: its header with the ping chip and the
//! noise suppression and disconnect buttons, then the camera, stream,
//! activities and soundboard buttons. It names them `rtc-camera`,
//! `rtc-stream` and `rtc-soundboard`, and the helpers it calls name the rest.
//! Most of those names reach the `Div` through `Div::id::<ElementId>`, the
//! other monomorph of the `Div::id` the modal locator finds, which takes the
//! built id by reference instead of a string and length.

use crate::{
   Found,
   index::Index,
};

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct VoicePanel {
   /// The panel render, which takes four arguments.
   pub render:     usize,
   /// `Div::id::<ElementId>(out, div, &ElementId)`.
   pub element_id: usize,
}

pub fn voice_panel(ix: &Index<'_>) -> Found<VoicePanel> {
   let render = ix
      .literal(b"rtc-camera")
      .and(&ix.literal(b"rtc-stream"))
      .and(&ix.literal(b"rtc-soundboard"))
      .one("voice panel render")?;
   Ok(VoicePanel {
      render:     render.start,
      element_id: element_id(ix, super::modal::div_id(ix)?)?,
   })
}

/// The `Div::id` that makes the same three calls as the string one at
/// `by_str` (the `Interactivity` accessor, the old id's drop and the move of
/// the `Div` into the return slot) and is not it. Few functions call that
/// drop, so its callers are the candidates.
fn element_id(ix: &Index<'_>, by_str: usize) -> Found<usize> {
   let calls = ix.func(by_str)?.calls();
   let [_, drop, _] = calls[..] else {
      return Err(format!(
         "Div::id at {by_str:#x} makes {} calls, not 3",
         calls.len()
      ));
   };
   ix.func(drop)?
      .callers()
      .filter(|func| func.start != by_str && func.calls() == calls)
      .one("Div::id::<ElementId>")
      .map(|func| func.start)
}
