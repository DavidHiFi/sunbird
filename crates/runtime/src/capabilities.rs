use crate::{
   MenuSide,
   MenuTarget,
   MountSlot,
   PageControl,
   Tweak,
   UiRefusal,
   codecs::Preferences,
};

pub enum MobileSlot {
   Composer,
   Header,
   GifPicker,
}

impl TryFrom<MountSlot> for MobileSlot {
   type Error = UiRefusal;

   fn try_from(slot: MountSlot) -> Result<Self, UiRefusal> {
      match slot {
         MountSlot::ComposerActions => Ok(Self::Composer),
         MountSlot::HeaderActions => Ok(Self::Header),
         MountSlot::GifPicker => Ok(Self::GifPicker),
         MountSlot::ServerList | MountSlot::AccountActions | MountSlot::TitleBar => {
            Err(UiRefusal::NotOnThisPlatform)
         },
      }
   }
}

impl MenuTarget {
   /// Phones open a profile where Desktop has a person's menu.
   pub const fn on_mobile(self) -> Result<(), UiRefusal> {
      match self {
         Self::Message | Self::Channel | Self::Guild => Ok(()),
         Self::User | Self::SearchResult | Self::MessageToolbar => Err(UiRefusal::NotOnThisPlatform),
      }
   }
}

impl MenuSide {
   /// Phones place a row at the top of the message menu or leave it above
   /// Delete.
   pub fn on_mobile(self, row: &str) -> Result<(), UiRefusal> {
      (self == Self::Before && row == "first")
         .then_some(())
         .ok_or(UiRefusal::NotOnThisPlatform)
   }
}

impl PageControl {
   /// Phoenix's settings rows stand in for a radio group and a checkbox, and
   /// it has nothing like the others.
   pub const fn on_mobile(self) -> Result<(), UiRefusal> {
      match self {
         Self::Radio | Self::Checkbox => Ok(()),
         Self::Segmented
         | Self::Progress
         | Self::Slider
         | Self::Range
         | Self::Badge
         | Self::Markup
         | Self::HoverRow
         | Self::Panes
         | Self::ContextMenu
         | Self::ServerIcon
         | Self::Tabs => Err(UiRefusal::NotOnThisPlatform),
      }
   }
}

pub enum MobileTweak {
   StreamCodecs(Preferences),
   NoHaptics,
   OpenUnloadedUsers,
   NoDeleteConfirm,
   FavoriteMedia,
}

impl TryFrom<Tweak> for MobileTweak {
   type Error = UiRefusal;

   fn try_from(tweak: Tweak) -> Result<Self, UiRefusal> {
      match tweak {
         Tweak::StreamCodecs(options) => Ok(Self::StreamCodecs(options)),
         Tweak::NoHaptics => Ok(Self::NoHaptics),
         Tweak::OpenUnloadedUsers => Ok(Self::OpenUnloadedUsers),
         Tweak::NoDeleteConfirm => Ok(Self::NoDeleteConfirm),
         Tweak::FavoriteMedia => Ok(Self::FavoriteMedia),
         Tweak::HideFriendRequestCount
         | Tweak::HideMessageRequestCount
         | Tweak::KeepDmCalls
         | Tweak::NoAfkMove
         | Tweak::SaveAvatars
         | Tweak::CollapseChannels
         | Tweak::ExpandProfileRoles
         | Tweak::StayAfterForward
         | Tweak::NoF1
         | Tweak::SuperReactions
         | Tweak::NativeTitlebar
         | Tweak::QuickReactions(_)
         | Tweak::SoundVolume(_)
         | Tweak::IdleTimeout(_)
         | Tweak::SpotifyKeepPlayingInVoice
         | Tweak::SpotifyKeepActivityWhenIdle
         | Tweak::SpotifyFreeListenAlong
         | Tweak::UnlockStreamQuality
         | Tweak::WheelLineHeight
         | Tweak::NoAnimationMessageFade
         | Tweak::NoAnimationTypingDots
         | Tweak::CtrlEnterSend
         | Tweak::GifPaste
         | Tweak::CommandsInRuntime
         | Tweak::StreamerMode
         | Tweak::AppLinks
         | Tweak::VolumeBoost
         | Tweak::AlwaysTrust
         | Tweak::TrustDomains
         | Tweak::TrustDownloads
         | Tweak::OriginalImages
         | Tweak::FullImages
         | Tweak::GifFavoritesFirst
         | Tweak::BlockKrisp
         | Tweak::AdvancedPermissions
         | Tweak::UploadButton
         | Tweak::ViewerWheelZoom
         | Tweak::NoMosaic
         | Tweak::HideFromCapture
         | Tweak::SearchMessageActions
         | Tweak::GpuPreference(_)
         | Tweak::ViewerZoomSpeed(_)
         | Tweak::GifQuality(_)
         | Tweak::FolderColumn
         | Tweak::HorizontalServers(_)
         | Tweak::PlainFolderIcons
         | Tweak::Folders(_) => Err(UiRefusal::NotOnThisPlatform),
      }
   }
}

impl Tweak {
   /// The highest count a plugin may set. libdiscord keeps 42 frecent emojis
   /// before the take.
   pub const MAX_QUICK_REACTIONS: u8 = 20;

   /// Discord goes idle after this many minutes on its own, and a plugin can
   /// only put that off.
   pub const DISCORD_IDLE_MINUTES: u16 = 10;

   pub fn check_desktop(self, (os, arch): (&str, &str)) -> Result<(), UiRefusal> {
      match self {
         Self::WheelLineHeight if os != "linux" || arch != "x86_64" => {
            Err(UiRefusal::NotOnThisPlatform)
         },
         Self::NativeTitlebar if os != "linux" => Err(UiRefusal::NotOnThisPlatform),
         Self::NoAnimationMessageFade if arch != "x86_64" => Err(UiRefusal::NotOnThisPlatform),
         Self::CtrlEnterSend if arch != "x86_64" && os != "macos" => {
            Err(UiRefusal::NotOnThisPlatform)
         },
         Self::NoHaptics => Err(UiRefusal::NotOnThisPlatform),
         Self::QuickReactions(count) if !(1..=Self::MAX_QUICK_REACTIONS).contains(&count) => {
            Err(UiRefusal::Failed)
         },
         Self::SoundVolume(percent) if percent > 100 => Err(UiRefusal::Failed),
         Self::IdleTimeout(_) if os != "windows" => Err(UiRefusal::NotOnThisPlatform),
         Self::IdleTimeout(minutes) if (1..Self::DISCORD_IDLE_MINUTES).contains(&minutes) => {
            Err(UiRefusal::Failed)
         },
         _ => Ok(()),
      }
   }
}

#[cfg(test)]
mod tests {
   use super::{
      MobileTweak,
      Tweak,
      UiRefusal,
   };

   #[test]
   fn idle_timeout_is_windows_only_and_cannot_shorten_the_default() {
      let windows = ("windows", "x86_64");
      for minutes in [0, 10, u16::MAX] {
         assert!(Tweak::IdleTimeout(minutes).check_desktop(windows).is_ok());
      }
      for minutes in [1, 9] {
         assert!(matches!(
            Tweak::IdleTimeout(minutes).check_desktop(windows),
            Err(UiRefusal::Failed)
         ));
      }
      for os in ["linux", "macos"] {
         assert!(matches!(
            Tweak::IdleTimeout(30).check_desktop((os, "x86_64")),
            Err(UiRefusal::NotOnThisPlatform)
         ));
      }
      assert!(matches!(
         MobileTweak::try_from(Tweak::IdleTimeout(30)),
         Err(UiRefusal::NotOnThisPlatform)
      ));
   }
}
