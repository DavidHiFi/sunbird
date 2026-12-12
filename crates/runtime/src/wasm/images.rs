//! `ui.add-image-rewrite`: what wasm plugins load in place of Discord's image
//! URLs, asked by the platforms where GPUI builds an image.

use std::sync::{
   Mutex,
   Weak,
   atomic::{
      AtomicU64,
      Ordering,
   },
};

use wasmtime::component::Resource;

use crate::wasm::{
   Guest,
   bindings::sunbird::plugin::ui,
   lock,
   session::Session,
};

struct Registration {
   id:      u64,
   session: Weak<Session>,
   tag:     u32,
}

static REGISTRATIONS: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

/// A plugin's image URL rewriter, which it takes down when dropped.
pub struct Rewrite(u64);

impl Drop for Rewrite {
   fn drop(&mut self) {
      lock(&REGISTRATIONS).retain(|registration| registration.id != self.0);
      if let Some(platform) = crate::platform() {
         platform.image_rewrites_changed();
      }
   }
}

impl ui::HostImageRewrite for Guest {
   fn drop(&mut self, rewrite: Resource<Rewrite>) -> wasmtime::Result<()> {
      self.table.delete(rewrite)?;
      Ok(())
   }
}

impl Guest {
   pub(crate) fn register_image_rewrite(
      &mut self,
      tag: u32,
   ) -> Result<Resource<Rewrite>, ui::UiError> {
      static NEXT: AtomicU64 = AtomicU64::new(1);
      let id = NEXT.fetch_add(1, Ordering::Relaxed);
      let resource = self.table.push(Rewrite(id)).map_err(|_| ui::UiError::Failed)?;
      lock(&REGISTRATIONS).push(Registration {
         id,
         session: self.session.clone(),
         tag,
      });
      if let Some(platform) = crate::platform() {
         platform.image_rewrites_changed();
      }
      Ok(resource)
   }
}

/// Whether a plugin rewrites image URLs.
#[must_use]
pub fn active() -> bool {
   !lock(&REGISTRATIONS).is_empty()
}

/// What the plugins load in place of `url`: the first rewrite a plugin answers,
/// or none.
///
/// Blocks on each plugin, so call it off Discord's UI threads.
#[must_use]
pub fn rewrite(url: &str) -> Option<String> {
   let registrations = lock(&REGISTRATIONS)
      .iter()
      .map(|registration| (registration.session.clone(), registration.tag))
      .collect::<Vec<_>>();
   for (session, tag) in registrations {
      let Some(session) = session.upgrade() else {
         continue;
      };
      let rewritten = session
         .blocking(async |accessor, exports| {
            match exports.image.as_ref() {
               Some(handler) => handler.call_rewrite(accessor, tag, url).await,
               None => Ok(None),
            }
         })
         .and_then(Result::ok)
         .flatten();
      if rewritten.is_some() {
         return rewritten;
      }
   }
   None
}

#[cfg(test)]
mod tests {
   use super::{
      active,
      rewrite,
   };

   #[test]
   fn nothing_is_rewritten_without_a_rewriter() {
      assert!(!active());
      assert_eq!(
         rewrite("https://cdn.discordapp.com/attachments/1/2/a.png"),
         None
      );
   }
}
