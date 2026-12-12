//! The titlebar's code, on Linux and on Windows.
//!
//! On Linux, GPUI's `request_decorations` for Wayland and X11, which the
//! `native-titlebar` tweak turns to the compositor's own titlebar and frame.
//! On Windows, the client's titlebar strip, its title row and its window
//! buttons, which Sunbird hides when the window keeps Windows' own caption.

use crate::{
   Found,
   index::Index,
};

pub const LINUX_ONLY: &str = "Linux only";
pub const WINDOWS_ONLY: &str = "Windows only";

/// Wayland's warning when the compositor has no server-side decorations.
const WAYLAND: &[u8] = b"Server-side decorations requested, but the Wayland server";
/// X11's error when the window manager hints can't be set.
const X11: &[u8] = b"X11 ChangeProperty for _MOTIF_WM_HINTS failed";

/// Each backend's `request_decorations(&self, WindowDecorations)`, where
/// `WindowDecorations::Server` is 0 and `Client` is 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Decorations {
   pub wayland: usize,
   pub x11:     usize,
}

pub fn decorations(ix: &Index<'_>) -> Found<Decorations> {
   if ix.image.format != phoenix_hook::image::Format::Elf {
      return Err(LINUX_ONLY.to_owned());
   }
   Ok(Decorations {
      wayland: ix
         .literal(WAYLAND)
         .one("Wayland request_decorations")?
         .start,
      x11:     ix.literal(X11).one("X11 request_decorations")?.start,
   })
}

/// The element id of the strip Discord draws across the top of its Windows
/// window: the window buttons, the inbox and the update pill.
const STRIP: &[u8] = b"title-bar-strip";

/// The function that builds the titlebar strip, which writes its
/// `AnyElement` to the slot it is passed, as a view's render does.
pub fn strip(ix: &Index<'_>) -> Found<usize> {
   if ix.image.format != phoenix_hook::image::Format::Pe {
      return Err(WINDOWS_ONLY.to_owned());
   }
   Ok(ix.literal(STRIP).one("titlebar strip")?.start)
}

/// An element id only the title row's render loads: the app icon at its
/// left end.
const ROW: &[u8] = b"app-title-app-icon";

/// `AppTitleBar`'s render, the row under the caption with back and forward,
/// the inbox and help. It writes its `Div` to the slot it is passed and takes
/// the view, a flag, the window and the context after it.
pub fn row(ix: &Index<'_>) -> Found<usize> {
   if ix.image.format != phoenix_hook::image::Format::Pe {
      return Err(WINDOWS_ONLY.to_owned());
   }
   Ok(ix.literal(ROW).one("title row")?.start)
}

/// The element id of Discord's own minimise, maximise and close buttons.
const CONTROLS: &[u8] = b"window-controls";
/// The pop-out window's buttons, whose id ends in [`CONTROLS`].
const POPOUT_CONTROLS: &[u8] = b"popout-window-controls";

/// The frame's window buttons, which write their `AnyElement` to the slot
/// they are passed and take the window and the context after it. Pop-outs
/// keep theirs.
pub fn controls(ix: &Index<'_>) -> Found<usize> {
   if ix.image.format != phoenix_hook::image::Format::Pe {
      return Err(WINDOWS_ONLY.to_owned());
   }
   let popout = ix.literal(POPOUT_CONTROLS);
   Ok(ix
      .literal(CONTROLS)
      .filter(|func| popout.iter().all(|them| them.start != func.start))
      .one("window buttons")?
      .start)
}
