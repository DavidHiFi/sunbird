//! The switches plugins of either engine hold on. Each stays on while any
//! plugin holds it.

use std::sync::{
   Mutex,
   PoisonError,
   atomic::{
      AtomicU64,
      Ordering,
   },
};

use phoenix_runtime::{
   FolderAct,
   RowLook,
};

#[cfg(all(target_os = "linux", x86_desktop))] use crate::wheel;
use crate::{
   avatar_viewer,
   call_buttons,
   call_idle::{
      self,
      Timer,
   },
   composer,
   custom_sounds::Clip,
   counts::{
      self,
      Count,
   },
   folder_icons,
   forward,
   idle_timeout,
   reactions,
   roles,
   sidebar,
   sound_volume,
   spotify::{
      self,
      Tweak,
   },
   stream,
   super_reactions,
   user_link,
};

#[derive(Clone, PartialEq, Eq)]
pub enum Hold {
   HiddenCount(Count),
   CallIdleOff(Timer),
   AvatarViewer,
   FavoriteMedia,
   StreamQuality,
   CollapsedChannels,
   FolderColumn,
   /// The server list across the window.
   HorizontalServers(RowLook),
   ExpandRoles,
   StayAfterForward,
   NoDeleteConfirm,
   OpenUnloadedUsers,
   SuperReactions,
   QuickReactions(u8),
   SoundVolume(u8),
   GifQuality(u8),
   GpuPreference(u8),
   ViewerZoomSpeed(i16),
   GifFavoritesFirst,
   BlockKrisp,
   Sound(u16, Clip),
   IdleTimeout(u16),
   HiddenGift,
   HiddenCalls,
   HiddenRow(composer::Row),
   NoF1,
   Spotify(Tweak),
   SpotifyPremium,
   WheelLineHeight,
   NativeTitlebar,
   NoMessageFade,
   NoTypingDots,
   CtrlEnterSend,
   GifPaste,
   CommandsInRuntime,
   StreamerMode,
   AppLinks,
   VolumeBoost,
   AlwaysTrust,
   TrustDomains,
   TrustDownloads,
   OriginalImages,
   FullImages,
   AdvancedPermissions,
   UploadButton,
   ViewerWheelZoom,
   NoMosaic,
   HideFromCapture,
   SearchMessageActions,
   PlainFolders,
   Folders(FolderAct),
}

struct Held {
   id:    u64,
   owner: String,
   hold:  Hold,
}

impl Hold {
   /// What the hold patches, for a plugin whose hold this build lacks.
   const fn what(&self) -> &'static str {
      match self {
         Self::HiddenCount(_) => "request counts",
         Self::CallIdleOff(_) => "call idle timers",
         Self::AvatarViewer => "avatar viewer",
         Self::FavoriteMedia => "favorite media",
         Self::StreamQuality => "stream quality",
         Self::CollapsedChannels => "channel sidebar",
         Self::FolderColumn => "server folder column",
         Self::HorizontalServers(_) => "horizontal server list",
         Self::ExpandRoles => "profile roles",
         Self::StayAfterForward => "forwarding",
         Self::NoDeleteConfirm => "delete confirmation",
         Self::OpenUnloadedUsers => "user links",
         Self::SuperReactions => "super reactions",
         Self::QuickReactions(_) => "quick reactions",
         Self::SoundVolume(_) => "sound volume",
         Self::GifQuality(_) => "GIF requests",
         Self::GpuPreference(_) => "graphics preference",
         Self::ViewerZoomSpeed(_) => "media viewer zoom speed",
         Self::GifFavoritesFirst => "GIF picker favorites",
         Self::BlockKrisp => "Krisp",
         Self::Sound(..) => "sounds",
         Self::IdleTimeout(_) => "idle timeout",
         Self::HiddenGift => "gift button",
         Self::HiddenCalls => "DM call buttons",
         Self::HiddenRow(_) => "DM list rows",
         Self::NoF1 => "F1 key",
         Self::Spotify(_) => "Spotify",
         Self::SpotifyPremium => "Spotify profile",
         Self::WheelLineHeight => "scroll wheel",
         Self::NativeTitlebar => "titlebar",
         Self::NoMessageFade => "message fade",
         Self::NoTypingDots => "typing dots",
         Self::CtrlEnterSend => "message box keys",
         Self::GifPaste => "GIF picker",
         Self::CommandsInRuntime => "command runner",
         Self::StreamerMode => "Streamer Mode",
         Self::AppLinks => "app links",
         Self::VolumeBoost => "user volume",
         Self::AlwaysTrust | Self::TrustDomains | Self::TrustDownloads => "link prompts",
         Self::OriginalImages | Self::FullImages => "image size",
         Self::AdvancedPermissions => "permissions view",
         Self::UploadButton => "upload button",
         Self::ViewerWheelZoom => "media viewer wheel",
         Self::NoMosaic => "picture mosaic",
         Self::HideFromCapture => "screen capture",
         Self::SearchMessageActions => "search result menu",
         Self::PlainFolders => "server folders",
         Self::Folders(_) => "server folder toggles",
      }
   }
}

static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);
/// Each plugin and what it tried to hold that this build lacks. One entry
/// per plugin and label, so it stays as small as the plugin list.
static MISSING: Mutex<Vec<(String, &'static str)>> = Mutex::new(Vec::new());

/// What plugin `owner` tried to hold on this Discord build and could not, or
/// holds and lost since.
pub fn missing(owner: &str) -> Vec<&'static str> {
   let mut missing = MISSING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .filter_map(|(known, what)| (known == owner).then_some(*what))
      .collect::<Vec<_>>();
   let held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   // The row's layout hook goes in at the flush after `take`, so it can still
   // fail once the hold is taken.
   let lost = held.iter().filter(|entry| {
      entry.owner == owner
         && matches!(entry.hold, Hold::HorizontalServers(_))
         && !crate::rail_row::ready()
   });
   for what in lost.map(|entry| entry.hold.what()) {
      // A retake that failed noted the same feature already.
      if !missing.contains(&what) {
         missing.push(what);
      }
   }
   drop(held);
   missing
}

fn note(owner: &str, hold: &Hold, taken: bool) {
   let what = hold.what();
   let mut missing = MISSING.lock().unwrap_or_else(PoisonError::into_inner);
   let at = missing
      .iter()
      .position(|(known, label)| known == owner && *label == what);
   match (at, taken) {
      (Some(at), true) => {
         missing.remove(at);
      },
      (None, false) => missing.push((owner.to_owned(), what)),
      _ => {},
   }
}

/// Takes `hold` for plugin `owner`, or `None` where this build lacks it.
pub fn take(owner: &str, hold: Hold) -> Option<u64> {
   let taken = match hold {
      Hold::CollapsedChannels => sidebar::collapse(true),
      Hold::FolderColumn => crate::folder_column::ready(),
      Hold::HorizontalServers(_) => crate::rail_row::ready(),
      Hold::ExpandRoles => roles::acquire(),
      Hold::StayAfterForward => forward::acquire(),
      Hold::NoDeleteConfirm => crate::delete_confirm::ready(),
      Hold::OpenUnloadedUsers => user_link::acquire(),
      #[cfg(all(target_os = "linux", x86_desktop))]
      Hold::WheelLineHeight => wheel::acquire(),
      #[cfg(not(all(target_os = "linux", x86_desktop)))]
      Hold::WheelLineHeight => false,
      #[cfg(target_os = "linux")]
      Hold::NativeTitlebar => crate::titlebar::ready(),
      #[cfg(not(target_os = "linux"))]
      Hold::NativeTitlebar => false,
      #[cfg(x86_desktop)]
      Hold::NoMessageFade => crate::message_fade::ready(),
      #[cfg(not(x86_desktop))]
      Hold::NoMessageFade => false,
      #[cfg(all(windows, x86_desktop))]
      Hold::NoTypingDots => crate::typing_dots::ready(),
      #[cfg(not(all(windows, x86_desktop)))]
      Hold::NoTypingDots => false,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      Hold::CtrlEnterSend => crate::ctrl_enter::ready(),
      #[cfg(not(any(x86_desktop, target_os = "macos")))]
      Hold::CtrlEnterSend => false,
      #[cfg(any(x86_desktop, arm64_desktop))]
      Hold::GifPaste => crate::gif_paste::ready(),
      #[cfg(not(any(x86_desktop, arm64_desktop)))]
      Hold::GifPaste => false,
      Hold::CommandsInRuntime => crate::client_commands::in_runtime(),
      #[cfg(all(target_os = "linux", x86_desktop))]
      Hold::StreamerMode => crate::streamer_mode::ready(),
      #[cfg(not(all(target_os = "linux", x86_desktop)))]
      Hold::StreamerMode => false,
      Hold::AppLinks => true,
      Hold::VolumeBoost => crate::user_volume::ready(),
      #[cfg(all(windows, x86_desktop))]
      Hold::AlwaysTrust | Hold::TrustDomains | Hold::TrustDownloads => {
         crate::link_trust::ready()
      },
      #[cfg(not(all(windows, x86_desktop)))]
      Hold::AlwaysTrust | Hold::TrustDomains | Hold::TrustDownloads => false,
      #[cfg(all(windows, x86_desktop))]
      Hold::OriginalImages | Hold::FullImages => crate::image_size::ready(),
      #[cfg(not(all(windows, x86_desktop)))]
      Hold::OriginalImages | Hold::FullImages => false,
      #[cfg(all(windows, x86_desktop))]
      Hold::AdvancedPermissions => crate::advanced_permissions::ready(),
      #[cfg(not(all(windows, x86_desktop)))]
      Hold::AdvancedPermissions => false,
      #[cfg(all(windows, x86_desktop))]
      Hold::UploadButton => crate::upload_button::ready(),
      #[cfg(not(all(windows, x86_desktop)))]
      Hold::UploadButton => false,
      #[cfg(all(windows, x86_desktop))]
      Hold::ViewerWheelZoom | Hold::ViewerZoomSpeed(_) => crate::viewer_wheel::ready(),
      #[cfg(not(all(windows, x86_desktop)))]
      Hold::ViewerWheelZoom | Hold::ViewerZoomSpeed(_) => false,
      #[cfg(all(windows, x86_desktop))]
      Hold::NoMosaic => crate::mosaic::ready(),
      #[cfg(not(all(windows, x86_desktop)))]
      Hold::NoMosaic => false,
      Hold::HideFromCapture => cfg!(windows),
      Hold::SearchMessageActions => crate::context_menu::supports_search(),
      Hold::PlainFolders => folder_icons::plain_ready(),
      Hold::Folders(_) => crate::folder_toggle::ready(),
      Hold::QuickReactions(_) => reactions::ready(),
      Hold::SoundVolume(_) => sound_volume::ready(),
      #[cfg(all(windows, x86_desktop))]
      Hold::GifQuality(_) => crate::gif_quality::ready(),
      #[cfg(not(all(windows, x86_desktop)))]
      Hold::GifQuality(_) => false,
      #[cfg(windows)]
      Hold::GpuPreference(level) => {
         phoenix_ui_desktop::set_gpu_preference(level)
            .inspect_err(|err| log::warn!("graphics preference: {err}"))
            .is_ok()
      },
      #[cfg(not(windows))]
      Hold::GpuPreference(_) => false,
      #[cfg(all(windows, x86_desktop))]
      Hold::GifFavoritesFirst => crate::gif_favorites::ready(),
      #[cfg(all(windows, x86_desktop))]
      Hold::BlockKrisp => crate::krisp_block::ready(),
      #[cfg(not(all(windows, x86_desktop)))]
      Hold::GifFavoritesFirst | Hold::BlockKrisp => false,
      Hold::Sound(..) => crate::custom_sounds::ready(),
      Hold::IdleTimeout(_) => idle_timeout::ready(),
      Hold::HiddenGift => composer::hide_gift(true),
      Hold::Spotify(tweak) => spotify::acquire(tweak),
      Hold::SpotifyPremium => crate::discord::rewrites_responses(),
      Hold::AvatarViewer => avatar_viewer::ready(),
      #[cfg(x86_desktop)]
      Hold::FavoriteMedia => crate::favorite_media::ready(),
      #[cfg(not(x86_desktop))]
      Hold::FavoriteMedia => false,
      Hold::StreamQuality => stream::ready(),
      Hold::SuperReactions => super_reactions::ready(),
      Hold::HiddenCalls => call_buttons::ready(),
      Hold::HiddenRow(_) => composer::buttons::ids_hooked(),
      Hold::HiddenCount(_) | Hold::CallIdleOff(_) | Hold::NoF1 => true,
   };
   note(owner, &hold, taken);
   if !taken {
      return None;
   }
   let id = NEXT.fetch_add(1, Ordering::Relaxed);
   let mut holds = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   // The newest hold wins, so its count is the one to show.
   if let Hold::QuickReactions(count) = hold
      && !reactions::set(Some(count))
   {
      return None;
   }
   holds.push(Held {
      id,
      owner: owner.to_owned(),
      hold,
   });
   apply(&holds);
   drop(holds);
   Some(id)
}

/// Drops the hold [`take`] returned `id` for.
pub fn release(id: u64) {
   drop_where(|held| held.id == id);
}

/// Drops every hold plugin `owner` took.
pub fn forget(owner: &str) {
   drop_where(|held| held.owner == owner);
}

fn drop_where(gone: impl Fn(&Held) -> bool) {
   let mut holds = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   let mut reactions_gone = false;
   holds.retain(|entry| {
      if !gone(entry) {
         return true;
      }
      match entry.hold {
         Hold::CollapsedChannels => {
            sidebar::collapse(false);
         },
         Hold::StayAfterForward => forward::release(),
         Hold::OpenUnloadedUsers => user_link::release(),
         Hold::ExpandRoles => roles::release(),
         #[cfg(all(target_os = "linux", x86_desktop))]
         Hold::WheelLineHeight => wheel::release(),
         #[cfg(not(all(target_os = "linux", x86_desktop)))]
         Hold::WheelLineHeight => {},
         Hold::HiddenGift => {
            composer::hide_gift(false);
         },
         Hold::Spotify(tweak) => spotify::release(tweak),
         Hold::QuickReactions(_) => reactions_gone = true,
         Hold::AvatarViewer
         | Hold::FavoriteMedia
         | Hold::FolderColumn
         | Hold::HorizontalServers(_)
         | Hold::NoMessageFade
         | Hold::NoTypingDots
         | Hold::NoDeleteConfirm
         | Hold::NativeTitlebar
         | Hold::CtrlEnterSend
         | Hold::GifPaste
         | Hold::CommandsInRuntime
         | Hold::StreamerMode
         | Hold::AppLinks
         | Hold::VolumeBoost
         | Hold::AlwaysTrust
         | Hold::TrustDomains
         | Hold::TrustDownloads
         | Hold::OriginalImages
         | Hold::FullImages
         | Hold::AdvancedPermissions
         | Hold::UploadButton
         | Hold::ViewerWheelZoom
         | Hold::NoMosaic
         | Hold::HideFromCapture
         | Hold::SearchMessageActions
         | Hold::PlainFolders
         | Hold::Folders(_)
         | Hold::StreamQuality
         | Hold::SpotifyPremium
         | Hold::SuperReactions
         | Hold::HiddenCalls
         | Hold::HiddenRow(_)
         | Hold::NoF1
         | Hold::SoundVolume(_)
         | Hold::GifQuality(_)
         | Hold::GpuPreference(_)
         | Hold::ViewerZoomSpeed(_)
         | Hold::GifFavoritesFirst
         | Hold::BlockKrisp
         | Hold::Sound(..)
         | Hold::IdleTimeout(_)
         | Hold::HiddenCount(_)
         | Hold::CallIdleOff(_) => {},
      }
      false
   });
   if reactions_gone {
      reactions::set(quick_reactions(&holds));
   }
   apply(&holds);
   drop(holds);
}

fn quick_reactions(held: &[Held]) -> Option<u8> {
   held.iter().rev().find_map(|entry| {
      if let Hold::QuickReactions(count) = entry.hold { Some(count) } else { None }
   })
}

/// Sets the switches that take the whole set of holds at once.
fn apply(held: &[Held]) {
   counts::hide(held.iter().filter_map(|entry| {
      if let Hold::HiddenCount(count) = entry.hold { Some(count) } else { None }
   }));
   call_idle::turn_off(held.iter().filter_map(|entry| {
      if let Hold::CallIdleOff(timer) = entry.hold { Some(timer) } else { None }
   }));
   sound_volume::set(held.iter().filter_map(|entry| {
      if let Hold::SoundVolume(percent) = entry.hold { Some(percent) } else { None }
   }));
   #[cfg(all(windows, x86_desktop))]
   crate::gif_quality::set(held.iter().filter_map(|entry| {
      if let Hold::GifQuality(level) = entry.hold { Some(level) } else { None }
   }));
   crate::custom_sounds::set(held.iter().filter_map(|entry| {
      match entry.hold {
         Hold::Sound(index, ref clip) => Some((index, clip)),
         _ => None,
      }
   }));
   idle_timeout::set(held.iter().filter_map(|entry| {
      if let Hold::IdleTimeout(minutes) = entry.hold { Some(minutes) } else { None }
   }));
   avatar_viewer::unlock(held.iter().any(|entry| entry.hold == Hold::AvatarViewer));
   crate::folder_column::enable(held.iter().any(|entry| entry.hold == Hold::FolderColumn));
   crate::rail_row::enable(held.iter().rev().find_map(|entry| {
      if let Hold::HorizontalServers(look) = entry.hold {
         Some(look)
      } else {
         None
      }
   }));
   #[cfg(x86_desktop)]
   crate::favorite_media::enable(held.iter().any(|entry| entry.hold == Hold::FavoriteMedia));
   #[cfg(target_os = "linux")]
   crate::titlebar::enable(held.iter().any(|entry| entry.hold == Hold::NativeTitlebar));
   crate::delete_confirm::skip(held.iter().any(|entry| entry.hold == Hold::NoDeleteConfirm));
   #[cfg(x86_desktop)]
   crate::message_fade::enable(held.iter().any(|entry| entry.hold == Hold::NoMessageFade));
   #[cfg(all(windows, x86_desktop))]
   crate::typing_dots::enable(held.iter().any(|entry| entry.hold == Hold::NoTypingDots));
   #[cfg(all(target_os = "linux", x86_desktop))]
   crate::streamer_mode::hold(held.iter().any(|entry| entry.hold == Hold::StreamerMode));
   #[cfg(any(x86_desktop, target_os = "macos"))]
   crate::ctrl_enter::enable(held.iter().any(|entry| entry.hold == Hold::CtrlEnterSend));
   #[cfg(any(x86_desktop, arm64_desktop))]
   crate::gif_paste::enable(held.iter().any(|entry| entry.hold == Hold::GifPaste));
   crate::folder_toggle::set(held.iter().filter_map(|entry| {
      if let Hold::Folders(act) = entry.hold { Some(act) } else { None }
   }));
   folder_icons::show_plain(held.iter().any(|entry| entry.hold == Hold::PlainFolders));
   stream::unlock(held.iter().any(|entry| entry.hold == Hold::StreamQuality));
   phoenix_runtime::discord::premium_spotify(
      held.iter().any(|entry| entry.hold == Hold::SpotifyPremium),
   );
   super_reactions::enable(held.iter().any(|entry| entry.hold == Hold::SuperReactions));
   #[cfg(all(windows, x86_desktop))]
   {
      let holds = |hold| held.iter().any(|entry| entry.hold == hold);
      let both = holds(Hold::AlwaysTrust);
      crate::link_trust::enable(
         both || holds(Hold::TrustDomains),
         both || holds(Hold::TrustDownloads),
      );
      crate::image_size::enable(holds(Hold::OriginalImages), holds(Hold::FullImages));
      crate::gif_favorites::enable(holds(Hold::GifFavoritesFirst));
      crate::krisp_block::enable(holds(Hold::BlockKrisp));
   }
   #[cfg(all(windows, x86_desktop))]
   crate::advanced_permissions::enable(
      held.iter().any(|entry| entry.hold == Hold::AdvancedPermissions),
   );
   #[cfg(all(windows, x86_desktop))]
   crate::upload_button::enable(held.iter().any(|entry| entry.hold == Hold::UploadButton));
   #[cfg(all(windows, x86_desktop))]
   crate::viewer_wheel::enable(held.iter().any(|entry| entry.hold == Hold::ViewerWheelZoom));
   #[cfg(all(windows, x86_desktop))]
   crate::viewer_wheel::set_speed(held.iter().rev().find_map(|entry| {
      if let Hold::ViewerZoomSpeed(percent) = entry.hold { Some(percent) } else { None }
   }));
   #[cfg(all(windows, x86_desktop))]
   crate::mosaic::enable(held.iter().any(|entry| entry.hold == Hold::NoMosaic));
   #[cfg(windows)]
   crate::capture::enable(held.iter().any(|entry| entry.hold == Hold::HideFromCapture));
   crate::context_menu::search_message_rows(
      held.iter().any(|entry| entry.hold == Hold::SearchMessageActions),
   );
   crate::user_volume::boost(held.iter().any(|entry| entry.hold == Hold::VolumeBoost));
   call_buttons::hide(held.iter().any(|entry| entry.hold == Hold::HiddenCalls));
   composer::hide_rows(held.iter().filter_map(|entry| {
      if let Hold::HiddenRow(row) = entry.hold { Some(row) } else { None }
   }));
   phoenix_ui_desktop::take_f1(held.iter().any(|entry| entry.hold == Hold::NoF1));
}
