//! Window glass: which colour tokens paint the window's own surfaces, and how
//! they draw when the window has a blurred, tinted backdrop behind it.
//!
//! The backdrop carries the whole tint, so the titlebar and the body read as
//! one sheet. Surfaces that sit only on the window (the server rail, channel
//! list, chat, cards) draw at most `shade` over it; the window's lowest
//! background draws nothing. Floating surfaces (menus, pop-ups, modals) keep
//! their colours, so text behind them never reads through.

use crate::{
   Color,
   spec::LOWEST_BACKGROUND,
};

/// Where a token's surface sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
   /// The window's own background, under everything else.
   Base,
   /// A panel laid on the window, with only the window behind it.
   InFlow,
   /// A menu, pop-up or modal with other content behind it.
   Floating,
}

/// Panels laid straight on the window.
const IN_FLOW: &[&str] = &[
   "background-base-lower",
   "background-base-low",
   "bg-base-tertiary",
   "bg-base-secondary",
   "bg-base-primary",
   "background-tertiary",
   "background-secondary",
   "background-secondary-alt",
   "background-primary",
   "chat-background-default",
   "home-background",
   "card-background-default",
   "card-primary-bg",
   "card-secondary-bg",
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
];

/// The layer of `token`, or `None` for one glass leaves alone (hover fills,
/// text, borders).
#[must_use]
pub fn layer(token: &str) -> Option<Layer> {
   if token == LOWEST_BACKGROUND {
      Some(Layer::Base)
   } else if IN_FLOW.contains(&token) {
      Some(Layer::InFlow)
   } else if FLOATING.contains(&token) {
      Some(Layer::Floating)
   } else {
      None
   }
}

/// Every token [`glaze`] may change, for callers that walk a colour table.
pub fn tokens() -> impl Iterator<Item = &'static str> {
   std::iter::once(LOWEST_BACKGROUND).chain(IN_FLOW.iter().copied())
}

/// `color` for `token` on a glass window.
///
/// Panels draw at most `shade` alpha (0 to 255) over the backdrop. Floating
/// surfaces and tokens outside [`layer`] come back unchanged, and a panel
/// already lighter than `shade` keeps its own alpha.
#[must_use]
pub fn glaze(token: &str, color: Color, shade: u8) -> Color {
   match layer(token) {
      Some(Layer::Base) => color.with_alpha(0),
      Some(Layer::InFlow) => color.with_alpha(color.a.min(shade)),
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
      assert_eq!(layer("chat-background-default"), Some(Layer::InFlow));
      assert_eq!(layer("background-floating"), Some(Layer::Floating));
      assert_eq!(layer("modal-background"), Some(Layer::Floating));
      assert_eq!(layer("background-modifier-hover"), None);
      assert_eq!(layer("text-normal"), None);
   }

   #[test]
   fn glazes_by_layer() {
      let mocha = Color::rgb(0x1e, 0x1e, 0x2e);
      assert_eq!(glaze("background-base-lowest", mocha, 120).a, 0);
      assert_eq!(glaze("background-primary", mocha, 120).a, 120);
      assert_eq!(glaze("background-primary", mocha.with_alpha(40), 120).a, 40);
      assert_eq!(glaze("background-floating", mocha, 0), mocha);
      assert_eq!(glaze("text-normal", mocha, 0), mocha);
      assert_eq!(glaze("background-primary", mocha, 0).a, 0);
   }

   #[test]
   fn tokens_never_include_floating() {
      assert!(tokens().all(|token| layer(token) != Some(Layer::Floating)));
      assert_eq!(tokens().count(), 15);
   }

   #[test]
   fn packs_accent_tint() {
      let crust = Color::rgb(0x11, 0x11, 0x1b);
      assert_eq!(accent_tint(crust, 55), 0x8c1b_1111);
      assert_eq!(accent_tint(crust, 0), 0x001b_1111);
      assert_eq!(accent_tint(crust, 250), 0xff1b_1111);
   }
}
