//! Window glass: which colour tokens paint the window's own surfaces, and how
//! they draw when the window has a blurred, tinted backdrop behind it.
//!
//! The backdrop carries the window tint, so the titlebar and the window's main
//! surface read as one sheet. The main surface draws nothing over it; panels
//! (side bars, cards) draw at most `shade` over it; floating surfaces (menus,
//! pop-ups, modals) keep their colours, so text behind them never reads
//! through.

use crate::{
   Color,
   spec::LOWEST_BACKGROUND,
};

/// Where a token's surface sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
   /// The window's own background, under everything else.
   Base,
   /// The window's main surface, which the titlebar joins.
   Main,
   /// A panel laid on the window, with only the window behind it.
   Panel,
   /// A menu, pop-up or modal with other content behind it.
   Floating,
}

/// The window's own background under everything, which goes fully clear.
/// `app-frame-background` is the frame the window root paints.
const BASE: &[&str] = &[LOWEST_BACKGROUND, "app-frame-background"];

/// The window's main surface: the area under the titlebar, which must stay as
/// clear as the titlebar itself or the join shows as a step.
const MAIN: &[&str] = &[
   "background-primary",
   "background-base-low",
   "bg-base-primary",
   "chat-background-default",
   "home-background",
];

/// Panels laid on the window: side bars, lists and cards. They keep a share of
/// their own colour (`shade`) so text over them stays readable.
const PANEL: &[&str] = &[
   "background-base-lower",
   "bg-base-secondary",
   "bg-base-tertiary",
   "background-tertiary",
   "background-secondary",
   "background-secondary-alt",
   "card-background-default",
   "card-primary-bg",
   "card-secondary-bg",
];

/// Surfaces drawn over other content. They stay opaque whatever the shade.
const FLOATING: &[&str] = &[
   "background-surface-high",
   "background-surface-higher",
   "background-surface-highest",
   "background-floating",
   "bg-surface-overlay",
   "bg-surface-raised",
   "modal-background",
   "modal-footer-background",
];

/// Name pieces that mark a surface drawn over other content, so a token a
/// Discord update adds is never glazed into a see-through menu.
const FLOATING_NAMES: &[&str] = &[
   "floating",
   "surface",
   "overlay",
   "popover",
   "tooltip",
   "toast",
   "modal",
   "popout",
   "dialog",
   "menu",
];

fn floats(token: &str) -> bool {
   FLOATING_NAMES.iter().any(|piece| token.contains(piece))
}

/// The layer of `token`, or `None` for one glass leaves alone (hover fills,
/// text, borders).
#[must_use]
pub fn layer(token: &str) -> Option<Layer> {
   if BASE.contains(&token) {
      Some(Layer::Base)
   } else if FLOATING.contains(&token) || floats(token) {
      Some(Layer::Floating)
   } else if MAIN.contains(&token) {
      Some(Layer::Main)
   } else if PANEL.contains(&token) {
      Some(Layer::Panel)
   } else {
      None
   }
}

/// Every token [`glaze`] may change, for callers that walk a colour table.
pub fn tokens() -> impl Iterator<Item = &'static str> {
   BASE.iter()
      .copied()
      .chain(MAIN.iter().copied())
      .chain(PANEL.iter().copied())
      .filter(|token| layer(token) != Some(Layer::Floating))
}

/// `color` for `token` on a glass window.
///
/// The window's main surface goes fully clear, so the one tinted backdrop
/// shows from the titlebar down. Panels draw at most `shade` alpha (0 to 255)
/// over the backdrop. Floating surfaces and tokens outside [`layer`] come back
/// unchanged, and a panel already lighter than `shade` keeps its own alpha.
#[must_use]
pub fn glaze(token: &str, color: Color, shade: u8) -> Color {
   match layer(token) {
      Some(Layer::Base | Layer::Main) => color.with_alpha(0),
      Some(Layer::Panel) => color.with_alpha(color.a.min(shade)),
      Some(Layer::Floating) | None => color,
   }
}

/// A `#RRGGBB` colour and a 0 to 100 percent strength packed the way
/// Windows' accent policy takes its tint: `0xAABBGGRR`.
#[must_use]
pub fn accent_tint(color: Color, percent: u8) -> u32 {
   let alpha = u32::from(percent.min(100)) * 255 / 100;
   (alpha << 24) | (u32::from(color.b) << 16) | (u32::from(color.g) << 8) | u32::from(color.r)
}

#[cfg(test)]
mod tests {
   use super::{
      Layer,
      accent_tint,
      glaze,
      layer,
      tokens,
   };
   use crate::Color;

   #[test]
   fn classifies_tokens() {
      assert_eq!(layer("background-base-lowest"), Some(Layer::Base));
      assert_eq!(layer("app-frame-background"), Some(Layer::Base));
      assert_eq!(layer("chat-background-default"), Some(Layer::Main));
      assert_eq!(layer("background-secondary"), Some(Layer::Panel));
      assert_eq!(layer("background-floating"), Some(Layer::Floating));
      assert_eq!(layer("modal-background"), Some(Layer::Floating));
      // A token a Discord update adds is treated as floating by its name.
      assert_eq!(layer("bg-surface-new-thing"), Some(Layer::Floating));
      assert_eq!(layer("background-modifier-hover"), None);
      assert_eq!(layer("text-normal"), None);
   }

   #[test]
   fn glazes_by_layer() {
      let mocha = Color::rgb(0x1e, 0x1e, 0x2e);
      assert_eq!(glaze("background-base-lowest", mocha, 120).a, 0);
      assert_eq!(glaze("background-primary", mocha, 120).a, 0);
      assert_eq!(glaze("background-secondary", mocha, 120).a, 120);
      assert_eq!(glaze("background-secondary", mocha.with_alpha(40), 120).a, 40);
      assert_eq!(glaze("background-floating", mocha, 0), mocha);
      assert_eq!(glaze("text-normal", mocha, 0), mocha);
      assert_eq!(glaze("background-secondary", mocha, 0).a, 0);
   }

   #[test]
   fn tokens_never_include_floating() {
      assert!(tokens().all(|token| layer(token) != Some(Layer::Floating)));
      assert_eq!(tokens().count(), 16);
   }

   #[test]
   fn packs_accent_tint() {
      let crust = Color::rgb(0x11, 0x11, 0x1b);
      assert_eq!(accent_tint(crust, 55), 0x8c1b_1111);
      assert_eq!(accent_tint(crust, 0), 0x001b_1111);
      assert_eq!(accent_tint(crust, 250), 0xff1b_1111);
   }
}
