//! `ui.decorate`: what wasm plugins draw beside Discord's messages, names,
//! channels and server tooltips, asked for per item by the platforms'
//! drawing workers.

use std::{
   collections::HashMap,
   hash::{
      BuildHasher,
      RandomState,
   },
   sync::{
      Arc,
      LazyLock,
      Mutex,
      Weak,
      atomic::{
         AtomicU64,
         AtomicUsize,
         Ordering,
      },
   },
   thread,
   time::{
      Duration,
      Instant,
   },
};

use wasmtime::component::Resource;

use crate::{
   Decoration,
   Glyph,
   Piece,
   Rendered,
   WasmDecorator,
   wasm::{
      Guest,
      bindings::sunbird::plugin::ui,
      imports::refusal,
      lock,
      session::{
         self,
         Busy,
         Session,
      },
   },
};

struct Registration {
   decorator: WasmDecorator,
   session:   Weak<Session>,
   tag:       u32,
   /// Whether its icons take clicks.
   presses:   bool,
}

/// An icon that takes clicks: its decorator, the item it was drawn for and its
/// place among the item's icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Pressed {
   decorator: u64,
   id:        u64,
   icon:      u32,
}

/// The icons behind [`Glyph::press`].
#[derive(Default)]
struct Presses {
   hasher: RandomState,
   icons:  HashMap<u64, Pressed>,
}

impl Presses {
   const LIMIT: usize = 8192;

   /// A nonzero key for `icon`, the same each time it is drawn.
   fn key(&mut self, icon: Pressed) -> u64 {
      let key = self.hasher.hash_one(icon) | 1;
      if self.icons.len() >= Self::LIMIT && !self.icons.contains_key(&key) {
         self.icons.clear();
      }
      self.icons.insert(key, icon);
      key
   }
}

static PRESSES: LazyLock<Mutex<Presses>> = LazyLock::new(Mutex::default);

static REGISTRATIONS: Mutex<Vec<Registration>> = Mutex::new(Vec::new());
/// Registrations per [`Decoration`], read on Discord's render paths without
/// the lock.
static COUNTS: [AtomicUsize; 18] = [const { AtomicUsize::new(0) }; 18];

const fn slot(decoration: Decoration) -> usize {
   match decoration {
      Decoration::MessageContent => 0,
      Decoration::MessageHeader => 1,
      Decoration::MemberName => 2,
      Decoration::AuthorName => 3,
      Decoration::ChannelStart => 4,
      Decoration::ChannelEnd => 5,
      Decoration::ServerTooltip => 6,
      Decoration::ProfileSection => 7,
      Decoration::MessageContentMarkup => 8,
      Decoration::MessageText => 9,
      Decoration::SettingsPage => 10,
      Decoration::VoiceUser => 11,
      Decoration::CallTile => 12,
      Decoration::StreamTile => 13,
      Decoration::MessageEdits => 14,
      Decoration::MessageRow => 15,
      Decoration::MessageToolbar => 16,
      Decoration::MessageMedia => 17,
   }
}

/// The places `ui.decorate` takes by name. Profile sections come through
/// `add-profile-section` instead.
#[must_use]
pub fn named(name: &str) -> Option<Decoration> {
   Some(match name {
      "message-content" => Decoration::MessageContent,
      "message-content-markup" => Decoration::MessageContentMarkup,
      "message-header" => Decoration::MessageHeader,
      "message-text" => Decoration::MessageText,
      "member-name" => Decoration::MemberName,
      "author-name" => Decoration::AuthorName,
      "channel-start" => Decoration::ChannelStart,
      "channel-end" => Decoration::ChannelEnd,
      "server-tooltip" => Decoration::ServerTooltip,
      "settings-page" => Decoration::SettingsPage,
      "voice-user" => Decoration::VoiceUser,
      "call-tile" => Decoration::CallTile,
      "stream-tile" => Decoration::StreamTile,
      "message-edits" => Decoration::MessageEdits,
      "message-row" => Decoration::MessageRow,
      "message-toolbar" => Decoration::MessageToolbar,
      "message-media" => Decoration::MessageMedia,
      _ => return None,
   })
}

/// A plugin's registration, which it takes down when dropped.
pub struct Decorator(WasmDecorator);

impl Drop for Decorator {
   fn drop(&mut self) {
      lock(&REGISTRATIONS).retain(|registration| registration.decorator.id != self.0.id);
      COUNTS[slot(self.0.decoration)].fetch_sub(1, Ordering::AcqRel);
      if let Some(platform) = crate::platform() {
         platform.decorator_removed(&self.0);
      }
   }
}

impl Guest {
   pub(crate) fn add_decorator(
      &mut self,
      tag: u32,
      decoration: Decoration,
      priority: i32,
      title: String,
   ) -> Result<Resource<Decorator>, ui::UiError> {
      static NEXT: AtomicU64 = AtomicU64::new(1);
      if let Some(platform) = crate::platform() {
         platform.supports_decoration(decoration).map_err(refusal)?;
      }
      let id = NEXT.fetch_add(1, Ordering::Relaxed);
      let decorator = WasmDecorator {
         id,
         plugin: self.plugin.name.clone(),
         decoration,
         priority,
         title,
      };
      let resource = self
         .table
         .push(Decorator(decorator.clone()))
         .map_err(|_| ui::UiError::Failed)?;
      COUNTS[slot(decorator.decoration)].fetch_add(1, Ordering::AcqRel);
      lock(&REGISTRATIONS).push(Registration {
         decorator: decorator.clone(),
         session: self.session.clone(),
         tag,
         presses: false,
      });
      if let Some(platform) = crate::platform() {
         platform.decorator_added(&decorator);
      }
      Ok(resource)
   }
}

impl ui::HostDecorator for Guest {
   fn invalidate(&mut self, decorator: Resource<Decorator>, id: Option<u64>) {
      self.plugin.usage.invalidated.add(1);
      if let Ok(decorator) = self.table.get(&decorator)
         && !self.plugin.pace.holds(decorator.0.id, Instant::now())
         && let Some(platform) = crate::platform()
      {
         platform.redecorate(&decorator.0, id);
      }
   }

   fn take_presses(&mut self, decorator: Resource<Decorator>) -> Result<(), ui::UiError> {
      let decorator = self
         .table
         .get(&decorator)
         .map_err(|_| ui::UiError::Failed)?;
      if !self.decoration_handler {
         return Err(ui::UiError::Refused);
      }
      for registration in lock(&REGISTRATIONS).iter_mut() {
         if registration.decorator.id == decorator.0.id {
            registration.presses = true;
         }
      }
      if let Some(platform) = crate::platform() {
         platform.redecorate(&decorator.0, None);
      }
      Ok(())
   }

   fn drop(&mut self, decorator: Resource<Decorator>) -> wasmtime::Result<()> {
      self.table.delete(decorator)?;
      Ok(())
   }
}

#[must_use]
pub fn active(decoration: Decoration) -> bool {
   COUNTS[slot(decoration)].load(Ordering::Acquire) > 0
}

/// What each plugin decorating at `decoration` draws for `id`, by priority.
#[must_use]
#[expect(
   clippy::needless_collect,
   reason = "plugins may register or drop decorators, so the lock goes before calling them"
)]
pub fn render(decoration: Decoration, id: u64) -> Vec<Rendered> {
   let decorators = lock(&REGISTRATIONS)
      .iter()
      .filter(|registration| registration.decorator.decoration == decoration)
      .map(|registration| registration.decorator.id)
      .collect::<Vec<_>>();
   let mut drawn = decorators
      .into_iter()
      .filter_map(|decorator| render_one(decorator, id).ok().flatten())
      .collect::<Vec<_>>();
   drawn.sort_by_key(|rendered| rendered.priority);
   drawn
}

/// Non-blocking variant of [`render`]: returns `None` if any active decorator's
/// plugin store is currently busy so the caller can fall back to a worker.
#[must_use]
pub fn try_render(decoration: Decoration, id: u64) -> Option<Vec<Rendered>> {
   if !active(decoration) {
      return Some(Vec::new());
   }
   let decorators = lock(&REGISTRATIONS)
      .iter()
      .filter(|registration| registration.decorator.decoration == decoration)
      .map(|registration| registration.decorator.id)
      .collect::<Vec<_>>();
   let mut drawn = Vec::new();
   for decorator in decorators {
      if let Some(rendered) = render_one_with(decorator, id, false).ok()? {
         drawn.push(rendered);
      }
   }
   drawn.sort_by_key(|rendered| rendered.priority);
   Some(drawn)
}

/// What `decorator` draws for `id`, or [`Busy`] when another step held its
/// store too long.
///
/// `None` when it draws nothing or its plugin is gone, stopped or trapped.
/// Plugins may register or drop decorators, so the lock goes before calling
/// them.
pub fn render_one(decorator: u64, id: u64) -> Result<Option<Rendered>, Busy> {
   render_one_with(decorator, id, true)
}

fn render_one_with(decorator: u64, id: u64, wait: bool) -> Result<Option<Rendered>, Busy> {
   let Some((session, tag, priority, presses, decoration)) = lock(&REGISTRATIONS)
      .iter()
      .find(|registration| registration.decorator.id == decorator)
      .map(|registration| {
         (
            registration.session.clone(),
            registration.tag,
            registration.decorator.priority,
            registration.presses,
            registration.decorator.decoration,
         )
      })
   else {
      return Ok(None);
   };
   let Some(session) = session.upgrade() else {
      return Ok(None);
   };
   let call = async |accessor: &wasmtime::component::Accessor<crate::wasm::Guest>,
                     exports: &crate::wasm::Exports| match exports.ui.as_ref() {
      Some(handler) => handler.call_render(accessor, tag, id).await,
      None => Ok(None),
   };
   let started = Instant::now();
   let rendered = session.blocking_or_busy(wait, call);
   if let Some(pause) = session.shared.pace.drew(started.elapsed(), Instant::now()) {
      hold_back(&session, pause);
   }
   let Some(Some(rendered)) = rendered? else {
      return Ok(None);
   };
   let mut icons = 0;
   let mut glyph = |glyph: ui::Glyph| {
      let mut glyph = Glyph::from(glyph);
      if glyph
         .uri
         .as_deref()
         .is_some_and(|uri| !session.shared.permissions.image(uri))
      {
         glyph.uri = None;
      }
      if presses {
         glyph.press = Some(lock(&PRESSES).key(Pressed {
            decorator,
            id,
            icon: icons,
         }));
      }
      icons += 1;
      glyph
   };
   let pieces = rendered
      .pieces
      .into_iter()
      .map(|piece| {
         Piece {
            text:  piece.text,
            color: piece.color,
            icons: piece.icons.into_iter().map(&mut glyph).collect(),
         }
      })
      .filter(|piece| !piece.text.is_empty() || !piece.icons.is_empty())
      .collect::<Vec<_>>();
   // Answering at all is what hides a toolbar's buttons and grays pictures.
   let draws = !pieces.is_empty()
      || rendered.tint.is_some()
      || matches!(
         decoration,
         Decoration::MessageToolbar | Decoration::MessageMedia
      );
   Ok(draws.then_some(Rendered {
      priority,
      pieces,
      tint: rendered.tint,
   }))
}

/// Leaves a plugin that draws too slowly as it is on screen for `pause`, then
/// redraws what it asked for meanwhile.
fn hold_back(session: &Arc<Session>, pause: Duration) {
   log::warn!(
      "[{}] draws slowly, its redraws wait {pause:?}",
      session.shared.name
   );
   let shared = Arc::clone(&session.shared);
   session::detach(move || {
      thread::sleep(pause);
      let held = shared.pace.resume();
      let decorators = lock(&REGISTRATIONS)
         .iter()
         .filter(|registration| held.contains(&registration.decorator.id))
         .map(|registration| registration.decorator.clone())
         .collect::<Vec<_>>();
      if let Some(platform) = crate::platform() {
         for decorator in &decorators {
            platform.redecorate(decorator, None);
         }
      }
   });
}

/// Runs the plugin that drew the icon behind `key`.
pub fn press(key: u64) {
   let Some(icon) = lock(&PRESSES).icons.get(&key).copied() else {
      return;
   };
   let found = lock(&REGISTRATIONS)
      .iter()
      .find(|registration| registration.decorator.id == icon.decorator)
      .and_then(|registration| Some((registration.session.upgrade()?, registration.tag)));
   let Some((session, tag)) = found else {
      return;
   };
   session.run(Box::new(move |accessor, instance| {
      Box::pin(async move {
         match instance.decoration.as_ref() {
            Some(handler) => {
               handler
                  .call_on_decoration_press(accessor, tag, icon.id, icon.icon)
                  .await
            },
            None => Ok(()),
         }
      })
   }));
}

impl From<ui::Glyph> for Glyph {
   fn from(glyph: ui::Glyph) -> Self {
      let (frames, frame_ms) = match glyph.art {
         ui::GlyphArt::Svg(svg) => (vec![svg], 100),
         ui::GlyphArt::Frames(frames) => (frames.svgs, frames.frame_ms),
      };
      Self {
         frames,
         frame_ms,
         color: glyph.color,
         uri: glyph.uri,
         press: None,
      }
   }
}

#[cfg(test)]
mod tests {
   use super::{
      Pressed,
      Presses,
      named,
      slot,
   };
   use crate::Decoration;

   #[test]
   fn an_icon_keeps_its_key() {
      let mut presses = Presses::default();
      let icon = |icon| {
         Pressed {
            decorator: 1,
            id: 2,
            icon,
         }
      };
      let key = presses.key(icon(0));
      assert_ne!(key, 0);
      assert_eq!(presses.key(icon(0)), key);
      let other = presses.key(icon(1));
      assert_eq!(presses.icons.get(&other), Some(&icon(1)));
      assert_eq!(presses.icons.len(), 2);
   }

   #[test]
   fn settings_page_is_a_named_place() {
      assert_eq!(named("settings-page"), Some(Decoration::SettingsPage));
      assert_eq!(named("no-such-place"), None);
   }

   #[test]
   fn voice_places_are_named() {
      assert_eq!(named("voice-user"), Some(Decoration::VoiceUser));
      assert_eq!(named("call-tile"), Some(Decoration::CallTile));
      assert_eq!(named("stream-tile"), Some(Decoration::StreamTile));
   }

   #[test]
   fn every_place_has_its_own_slot() {
      let places = [
         Decoration::MessageContent,
         Decoration::MessageHeader,
         Decoration::MemberName,
         Decoration::AuthorName,
         Decoration::ChannelStart,
         Decoration::ChannelEnd,
         Decoration::ServerTooltip,
         Decoration::ProfileSection,
         Decoration::MessageContentMarkup,
         Decoration::MessageText,
         Decoration::SettingsPage,
         Decoration::VoiceUser,
         Decoration::CallTile,
         Decoration::StreamTile,
      ];
      let mut slots = places.map(slot).to_vec();
      slots.sort_unstable();
      slots.dedup();
      assert_eq!(slots.len(), places.len());
   }
}
