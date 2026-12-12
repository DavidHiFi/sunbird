//! Window glass: which colour tokens paint the window's own surfaces, and how
//! they draw when the window has a blurred, tinted backdrop behind it.
//!
//! The backdrop carries the whole tint, so the titlebar and the body read as
//! one sheet. The window's lowest background and its main surface (the chat
//! and home pages) draw nothing over it; side bars and lists draw at most
//! `shade` over it. Floating surfaces (menus, pop-ups, tooltips, modals and the
//! cards they are built from) are never glazed: [`solid`] lays any see-through
//! one on a solid backing, so text behind them never reads through.

use crate::{
   Color,
   spec::LOWEST_BACKGROUND,
};

/// Where a token's surface sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
   /// The window's own background, under everything else.
   Base,
   /// The window's main surface under the titlebar, which the titlebar joins.
   Main,
   /// A side bar or list laid on the window, with only the window behind it.
   Panel,
   /// A menu, pop-up or modal with other content behind it.
   Floating,
}

/// The window's own background under everything, which goes fully clear.
const BASE: &[&str] = &[LOWEST_BACKGROUND, "app-frame-background"];

/// The window's main surface: the chat and home pages under the titlebar,
/// which stay as clear as the titlebar so the join shows no step.
const MAIN: &[&str] = &[
   "background-base-low",
   "bg-base-primary",
   "background-primary",
   "chat-background-default",
   "home-background",
];

/// Side bars and lists laid on the window. They keep `shade` of their own
/// colour so text over them stays easy to read.
const PANEL: &[&str] = &[
   "background-base-lower",
   "bg-base-tertiary",
   "bg-base-secondary",
   "background-tertiary",
   "background-secondary",
   "background-secondary-alt",
];

/// Surfaces drawn over other content.
const FLOATING: &[&str] = &[
   "background-surface-high",
   "background-surface-higher",
   "background-surface-highest",
   "background-floating",
   "bg-surface-overlay",
   "bg-surface-raised",
   "modal-background",
   "modal-footer-background",
   "card-background-default",
   "card-primary-bg",
   "card-secondary-bg",
   "card-secondary-background-default",
   "card-muted-bg",
];

/// Name pieces that mark a surface drawn over other content, so a token
/// listed by mistake, or added by a Discord update, is never glazed into a
/// see-through menu.
const FLOATING_NAMES: &[&str] = &[
   "floating", "surface", "overlay", "popover", "popout", "tooltip", "toast", "modal", "dialog",
   "menu", "card",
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
      .chain(MAIN)
      .chain(PANEL)
      .copied()
      .filter(|token| layer(token) != Some(Layer::Floating))
}

/// Every floating token, for callers that make them solid with [`solid`].
pub fn floating() -> impl Iterator<Item = &'static str> {
   FLOATING.iter().copied()
}

/// A floating surface's `color` laid on `backing`: a see-through colour is
/// mixed onto the backing's colour, then the result takes the backing's
/// alpha. An opaque backing makes every floating surface solid.
#[must_use]
pub fn solid(color: Color, backing: Color) -> Color {
   let laid = if color.a == u8::MAX {
      color
   } else {
      backing
         .with_alpha(u8::MAX)
         .mix(color.with_alpha(u8::MAX), f32::from(color.a) / 255.0)
   };
   laid.with_alpha(backing.a)
}

/// `color` for `token` on a glass window.
///
/// The window's own background and main surface go clear, so one tinted
/// backdrop shows from the titlebar down. Panels draw at most `shade` alpha
/// (0 to 255) over it, and a panel already lighter keeps its own alpha.
/// Floating surfaces and tokens outside [`layer`] come back unchanged.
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
      floating,
      glaze,
      layer,
      solid,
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
      assert_eq!(layer("card-background-default"), Some(Layer::Floating));
      // A token a Discord update adds is floating by its name alone.
      assert_eq!(layer("bg-surface-new-thing"), Some(Layer::Floating));
      assert_eq!(layer("context-menu-background"), Some(Layer::Floating));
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
      assert_eq!(tokens().count(), 13);
      assert!(floating().all(|token| layer(token) == Some(Layer::Floating)));
   }

   #[test]
   fn solid_never_leaves_floating_see_through() {
      let base = Color::rgb(0x1e, 0x1e, 0x2e);
      let surface = Color::rgb(0x31, 0x32, 0x44);
      assert_eq!(solid(surface, base), surface);
      assert_eq!(solid(Color::TRANSPARENT, base), base);
      let half = solid(surface.with_alpha(128), base);
      assert_eq!(half.a, u8::MAX);
      assert!(half.r > base.r && half.r < surface.r);
      assert_eq!(solid(surface, base.with_alpha(230)).a, 230);
   }

   #[test]
   fn packs_accent_tint() {
      let crust = Color::rgb(0x11, 0x11, 0x1b);
      assert_eq!(accent_tint(crust, 55), 0x8c1b_1111);
      assert_eq!(accent_tint(crust, 0), 0x001b_1111);
      assert_eq!(accent_tint(crust, 250), 0xff1b_1111);
   }
}
