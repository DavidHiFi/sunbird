//! The user whose profile popout is open, for wasm profile decorations.
//!
//! Each profile popout fetches `/users/{id}/profile` when it opens, so the
//! request's user id is the one the popout draws. The views profile
//! decorations render in are hooked through [`crate::views`].

use std::sync::atomic::{
   AtomicU64,
   Ordering,
};

use phoenix_runtime::Decoration;

use crate::views;

/// The user of the last profile fetched, whose popout the hooked views draw.
static VIEWED: AtomicU64 = AtomicU64::new(0);

/// The user whose profile popout is open, or 0 before one opened.
#[must_use]
pub fn viewed_user() -> u64 {
   VIEWED.load(Ordering::Acquire)
}

/// Notes the user of a `GET /users/{id}/profile` request.
pub fn note_request(method: &str, url: &str) {
   if !method.eq_ignore_ascii_case("GET") {
      return;
   }
   let Some(path) = phoenix_runtime::discord::api_path(url) else {
      return;
   };
   let path = path.split(['?', '#']).next().unwrap_or(path);
   let Some(rest) = path.strip_prefix("/users/") else {
      return;
   };
   let Some(id) = rest.strip_suffix("/profile") else {
      return;
   };
   if let Ok(id) = id.parse::<u64>() {
      VIEWED.store(id, Ordering::Release);
   }
}

/// The view each profile decoration draws in, by the view's Rust type name,
/// and whether what draws replaces the view.
const PLACES: &[(&str, Decoration, bool)] = &[
   (
      "discord_desktop_profile::nav::profile::ProfileView",
      Decoration::ProfileSection,
      false,
   ),
   (
      "discord_desktop_profile::features_ui::profile_info_embed::UserProfileInfoEmbed",
      Decoration::ProfileJoined,
      false,
   ),
   (
      "discord_desktop_profile::nav::profile::about::AddConnectionGrid",
      Decoration::ProfileConnections,
      false,
   ),
   (
      "discord_desktop_features_ui::features_ui::profile_banner::BaseUserProfileBanner",
      Decoration::ProfileBanner,
      true,
   ),
];

/// Hooks the profile popout's views so wasm profile decorations draw in them.
/// A view this build lacks leaves that decoration off, the rest working.
pub fn install() {
   for &(name, slot, hidden) in PLACES {
      if let Err(err) = views::add_slots("sunbird-profile", name, slot, hidden) {
         log::warn!("profile decorations: {err}");
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn a_profile_request_names_its_user() {
      note_request(
         "GET",
         "https://discord.com/api/v9/users/123456789012345678/profile?with_mutual=true",
      );
      assert_eq!(viewed_user(), 123_456_789_012_345_678);
      note_request("POST", "https://discord.com/api/v9/users/999/profile");
      note_request("GET", "https://discord.com/api/v9/channels/5/messages");
      note_request("GET", "https://discord.com/api/v9/users/abc/profile");
      assert_eq!(viewed_user(), 123_456_789_012_345_678);
   }
}
