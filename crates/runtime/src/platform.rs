//! What a platform crate gives the core: its HTTP stack, its view of
//! Phoenix's cache, its share of the `phoenix` API and its way of telling the
//! user things. `phoenix-runtime-mobile` and `phoenix-runtime-desktop`
//! implement it and pass it to [`crate::start`].

use std::{
   ffi::c_void,
   path::Path,
   str::FromStr,
   sync::Arc,
   time::{
      Duration,
      Instant,
   },
};

use phoenix_hook::image::Image;
use serde::{
   Deserialize,
   Serialize,
};
use rquickjs::{
   Ctx,
   Object,
};

use crate::{
   account::FrontAccount,
   discord::{
      Authorization,
      DiscordError,
   },
   fetch::{
      FetchError,
      Request,
      Response,
   },
   permissions::Permissions,
   remote,
   store::{
      Rows,
      StoreError,
   },
   update::{
      LoaderUpdates,
      Slot,
      Update,
   },
};

/// A Discord build and the `web/discord.json` `distros` key of the client
/// running it, `linux-aarch64`.
#[derive(Clone, Debug)]
pub struct DiscordBuild {
   pub build:  String,
   pub distro: &'static str,
}

/// What a Go Live share captures and whether it shares sound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
   /// A `screen-handle:`, `window:` or `camera:` id.
   pub source: String,
   pub sound:  bool,
}

/// A source Go Live can share, by the id Discord shares it under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareSource {
   pub id:   String,
   pub name: String,
}

/// What Go Live can share: the displays and cameras in Discord's order, and
/// the window in front unless it is Discord's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShareSources {
   pub screens:      Vec<ShareSource>,
   pub cameras:      Vec<ShareSource>,
   pub front_window: Option<ShareSource>,
}

/// What `phoenix.discord.voice` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceAction {
   ToggleMute,
   ToggleDeafen,
   Leave,
}

/// Where a wasm plugin's button goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MountSlot {
   ComposerActions,
   /// The account row at the foot of the channel list, ahead of Mute.
   /// Desktop only.
   AccountActions,
   HeaderActions,
   ServerList,
   /// The title bar row over the window's content, at its right end. Desktop only.
   TitleBar,
   /// Beside the search bar in the GIF picker.
   GifPicker,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IconSpec {
   /// A Mana icon by its name in the running build.
   Mana(String),
   Svg(String),
   Url(String),
}

/// A wasm plugin's button, as the platform draws it.
#[derive(Clone, Debug)]
pub struct ButtonSpec {
   pub label:    String,
   pub icon:     Option<IconSpec>,
   /// `Danger` draws an icon button in the theme's danger color.
   pub style:    ButtonStyle,
   /// Drawn in the accent tint, like a toggle that is on.
   pub active:   bool,
   /// Its icon's 0xAARRGGBB while `active`, in place of the accent tint.
   pub color:    Option<u32>,
   pub disabled: bool,
   /// Rows the button opens as a dropdown instead of sending `press`, from the node's `toggle`
   /// children. Only the GIF picker draws them.
   pub menu:     Vec<MenuEntry>,
}

/// A row in a mounted button's dropdown, sending `toggled` to `tag` when pressed.
#[derive(Clone, Debug)]
pub struct MenuEntry {
   pub label: String,
   pub on:    bool,
   pub tag:   u32,
}

/// A bar filled to `value` (0 to 1), with `start` and `end` under its ends.
#[derive(Clone, Debug)]
pub struct ProgressSpec {
   pub value: f32,
   pub start: String,
   pub end:   String,
}

/// A button on a wasm plugin's user panel. A press reaches
/// [`crate::wasm_button_pressed`] with its `id`.
#[derive(Clone, Debug)]
pub struct PanelButtonSpec {
   pub id:     u64,
   pub label:  String,
   pub icon:   Option<IconSpec>,
   pub active: bool,
}

/// A wasm plugin's panel above the account row, as the platform draws it.
#[derive(Clone, Debug)]
pub struct PanelSpec {
   /// Drawn square before the title and subtitle.
   pub image:    Option<String>,
   pub title:    String,
   pub subtitle: String,
   pub progress: Option<ProgressSpec>,
   pub buttons:  Vec<PanelButtonSpec>,
}

/// How a layout plugin wants the account row's plugin buttons laid out.
/// Every `None` keeps the loader's own value. Sizes are px at 100% zoom,
/// colours ARGB.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccountLayoutSpec {
   pub above:            Option<bool>,
   pub hidden:           Vec<String>,
   pub order:            Vec<String>,
   pub icon_size:        Option<f32>,
   pub button_size:      Option<f32>,
   pub gap:              Option<f32>,
   pub radius:           Option<f32>,
   pub fill:             Option<u32>,
   pub active_fill:      Option<u32>,
   pub colorful:         Vec<String>,
   pub hover:            Option<u32>,
   pub hide_chevrons:    Option<bool>,
   pub panel_background: Option<u32>,
}
/// The wait for the shortcut [`Platform::record_shortcut`] started recording.
pub type ShortcutWait = Box<dyn FnOnce() -> Option<ShortcutSpec> + Send>;

/// Why the platform could not do what a wasm plugin asked.
#[derive(Clone, Copy, Debug)]
pub enum UiRefusal {
   NotOnThisPlatform,
   NotFoundInThisBuild,
   Failed,
}

/// A switch that stays on while any plugin holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tweak {
   HideFriendRequestCount,
   HideMessageRequestCount,
   KeepDmCalls,
   NoAfkMove,
   SaveAvatars,
   FavoriteMedia,
   CollapseChannels,
   /// Open server folders show in a column beside the server rail.
   FolderColumn,
   /// The server rail runs across the window.
   HorizontalServers(RowLook),
   /// Keeps the profile popout's role list drawn whole.
   ExpandProfileRoles,
   StayAfterForward,
   /// Discord's own Delete on a message deletes it without asking.
   NoDeleteConfirm,
   /// Stops F1 from opening Discord's help page.
   NoF1,
   /// Pressing a mention of a user Discord has not loaded fetches their profile.
   OpenUnloadedUsers,
   /// Every reaction added goes out as a super reaction.
   SuperReactions,
   /// The compositor draws the window's titlebar and frame.
   NativeTitlebar,
   NoHaptics,
   SpotifyKeepPlayingInVoice,
   SpotifyKeepActivityWhenIdle,
   /// Discord offers Listen Along on a free Spotify account.
   SpotifyFreeListenAlong,
   UnlockStreamQuality,
   /// Wheel scrolling in the message and DM lists goes GPUI's line height per
   /// line, as Settings does, in place of a fixed 53/3 px. Linux only.
   WheelLineHeight,
   /// New and deleted messages appear and disappear without fading.
   NoAnimationMessageFade,
   /// The typing indicator's dots stay still.
   NoAnimationTypingDots,
   /// In a message box Enter starts a new line and Ctrl+Enter sends.
   CtrlEnterSend,
   /// A GIF chosen in the picker goes into the message box instead of being
   /// sent.
   GifPaste,
   /// Changes nothing: a plugin takes it to learn that this build runs
   /// Discord's commands inside Discord's runtime, where a command that waits
   /// on the network can't crash the app. Refused on builds without that.
   CommandsInRuntime,
   /// Streamer Mode stays on while held. Linux x86-64.
   StreamerMode,
   /// Changes nothing: a plugin takes it to learn that `open-url` here takes
   /// music app and Steam store links and opens `discord.com/channels` links
   /// in Discord. Refused on builds without that.
   AppLinks,
   /// The User Volume slider goes to 400%, past the 200% the media engine
   /// plays.
   VolumeBoost,
   /// Links open without the Leaving Discord prompt for untrusted domains
   /// and the suspicious download prompt. Windows only.
   AlwaysTrust,
   /// Links open without the Leaving Discord prompt for untrusted domains,
   /// and keep the suspicious download prompt. Windows only.
   TrustDomains,
   /// Links open without the suspicious download prompt, and keep the Leaving
   /// Discord prompt for untrusted domains. Windows only.
   TrustDownloads,
   /// Chat images load at the size they were uploaded at instead of the
   /// size they are drawn at. Windows only.
   OriginalImages,
   /// Chat images load at the size they were uploaded at, scaled down to the
   /// area of a 2000 by 1200 picture when larger. Windows only.
   FullImages,
   /// The GIF picker opens on its Favorites category. Windows only.
   GifFavoritesFirst,
   /// Krisp's noise suppression never loads, from Discord's next start.
   /// Windows only.
   BlockKrisp,
   /// The channel permissions page opens in its advanced view until the
   /// user picks a view with its toggle. Windows only.
   AdvancedPermissions,
   /// A click on the message bar's plus button opens the file picker, and a
   /// right click opens its menu. Windows only.
   UploadButton,
   /// The mouse wheel zooms the picture in the media viewer, and Ctrl with the
   /// wheel pans it. Windows only.
   ViewerWheelZoom,
   /// The pictures of one message stand under each other instead of in a grid.
   /// Windows only.
   NoMosaic,
   /// Discord's windows stay out of screenshots, screen recordings and screen
   /// shares. Windows only.
   HideFromCapture,
   /// The menu on a message search result shows the plugin rows the message
   /// menu has. Desktop on x86-64.
   SearchMessageActions,
   /// A collapsed server folder shows the glyph of an open one, not its
   /// servers' icons.
   PlainFolderIcons,
   /// Server folders open and close as the selection moves.
   Folders(FolderAct),
   /// The message hover bar shows this many quick reactions.
   QuickReactions(u8),
   /// Discord's own sounds play at this percentage of their volume.
   SoundVolume(u8),
   /// The GIF picker asks Discord for smaller GIFs: Discord's `tiny` size at
   /// level 1, `nano` at level 2. Windows only.
   GifQuality(u8),
   /// Windows runs Discord on this graphics processor from its next start: 0
   /// lets Windows decide, 1 saves power, 2 is the fastest. Stays after the
   /// hold ends. Windows only.
   GpuPreference(u8),
   /// The wheel zooms the media viewer at this percentage of Discord's speed, the other way
   /// round below zero. Windows only.
   ViewerZoomSpeed(i16),
   StreamCodecs(crate::codecs::Preferences),
   /// Away this many minutes without input, Discord goes idle; 0 never.
   IdleTimeout(u16),
}

/// What a [`Tweak::Folders`] does to server folders.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FolderAct {
   /// Selecting a server outside every folder, or no server, closes them all.
   CloseOutside,
   /// Pressing Home closes every folder.
   CloseOnHome,
   /// Opening a folder closes the others.
   CloseOthers,
   /// Selecting a server in an open folder closes that folder.
   CloseSelected,
   /// Selecting a server in a closed folder opens that folder.
   ForceOpen,
}

/// How the server rail of [`Tweak::HorizontalServers`] runs across the window.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RowLook {
   /// Along the window's bottom edge instead of its top one.
   pub bottom:  bool,
   pub align:   RowAlign,
   /// Home comes first from the right.
   pub reverse: bool,
}

/// Where the servers of a row sit that they do not fill.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RowAlign {
   /// Where the row begins: its left end, or its right one when reversed.
   #[default]
   Start,
   Center,
   End,
}

/// What follows `horizontal-servers`, like `:bottom:center:reverse`.
impl FromStr for RowLook {
   type Err = ();

   fn from_str(options: &str) -> Result<Self, ()> {
      let mut look = Self::default();
      if options.is_empty() {
         return Ok(look);
      }
      for option in options.strip_prefix(':').ok_or(())?.split(':') {
         match option {
            "bottom" => look.bottom = true,
            "center" => look.align = RowAlign::Center,
            "end" => look.align = RowAlign::End,
            "reverse" => look.reverse = true,
            _ => return Err(()),
         }
      }
      Ok(look)
   }
}

/// The name of [`Tweak::HorizontalServers`] before its [`RowLook`].
const HORIZONTAL_SERVERS: &str = "horizontal-servers";
/// The name of [`Tweak::QuickReactions`] before its count, like
/// `quick-reactions-5`.
const QUICK_REACTIONS: &str = "quick-reactions-";
const SOUND_VOLUME: &str = "sound-volume-";
const GIF_QUALITY: &str = "gif-quality-";
const GPU_PREFERENCE: &str = "gpu-preference-";
const VIEWER_ZOOM_SPEED: &str = "viewer-zoom-speed-";
const IDLE_TIMEOUT: &str = "idle-timeout-";

/// The names wasm plugins take tweaks by, in `tweaks.take`.
impl FromStr for Tweak {
   type Err = ();

   fn from_str(name: &str) -> Result<Self, ()> {
      Ok(match name {
         "hide-friend-request-count" => Self::HideFriendRequestCount,
         "hide-message-request-count" => Self::HideMessageRequestCount,
         "keep-dm-calls" => Self::KeepDmCalls,
         "no-afk-move" => Self::NoAfkMove,
         "save-avatars" => Self::SaveAvatars,
         "favorite-media" => Self::FavoriteMedia,
         "collapse-channels" => Self::CollapseChannels,
         "folder-column" => Self::FolderColumn,
         "expand-profile-roles" => Self::ExpandProfileRoles,
         "stay-after-forward" => Self::StayAfterForward,
         "no-delete-confirm" => Self::NoDeleteConfirm,
         "no-f1" => Self::NoF1,
         "open-unloaded-users" => Self::OpenUnloadedUsers,
         "super-reactions" => Self::SuperReactions,
         "native-titlebar" => Self::NativeTitlebar,
         "no-haptics" => Self::NoHaptics,
         "spotify-keep-playing-in-voice" => Self::SpotifyKeepPlayingInVoice,
         "spotify-keep-activity-when-idle" => Self::SpotifyKeepActivityWhenIdle,
         "spotify-free-listen-along" => Self::SpotifyFreeListenAlong,
         "unlock-stream-quality" => Self::UnlockStreamQuality,
         "wheel-line-height" => Self::WheelLineHeight,
         "no-animation-message-fade" => Self::NoAnimationMessageFade,
         "no-animation-typing-dots" => Self::NoAnimationTypingDots,
         "ctrl-enter-send" => Self::CtrlEnterSend,
         "gif-paste" => Self::GifPaste,
         "commands-in-runtime" => Self::CommandsInRuntime,
         "streamer-mode" => Self::StreamerMode,
         "app-links" => Self::AppLinks,
         "volume-boost" => Self::VolumeBoost,
         "always-trust" => Self::AlwaysTrust,
         "trust-domains" => Self::TrustDomains,
         "trust-downloads" => Self::TrustDownloads,
         "original-images" => Self::OriginalImages,
         "full-images" => Self::FullImages,
         "gif-favorites-first" => Self::GifFavoritesFirst,
         "block-krisp" => Self::BlockKrisp,
         "advanced-permissions" => Self::AdvancedPermissions,
         "upload-button" => Self::UploadButton,
         "viewer-wheel-zoom" => Self::ViewerWheelZoom,
         "no-mosaic" => Self::NoMosaic,
         "hide-from-capture" => Self::HideFromCapture,
         "search-message-actions" => Self::SearchMessageActions,
         "plain-folder-icons" => Self::PlainFolderIcons,
         "folder-close-outside" => Self::Folders(FolderAct::CloseOutside),
         "folder-close-home" => Self::Folders(FolderAct::CloseOnHome),
         "folder-close-others" => Self::Folders(FolderAct::CloseOthers),
         "folder-close-selected" => Self::Folders(FolderAct::CloseSelected),
         "folder-force-open" => Self::Folders(FolderAct::ForceOpen),
         _ => {
            if let Some(look) = name.strip_prefix(HORIZONTAL_SERVERS) {
               return look.parse().map(Self::HorizontalServers);
            }
            if let Some(options) = name.strip_prefix("stream-codecs:") {
               return options.parse().map(Self::StreamCodecs);
            }
            if let Some(percent) = name.strip_prefix(SOUND_VOLUME) {
               return percent.parse().map(Self::SoundVolume).map_err(drop);
            }
            if let Some(level) = name.strip_prefix(GIF_QUALITY) {
               return level.parse().map(Self::GifQuality).map_err(drop);
            }
            if let Some(level) = name.strip_prefix(GPU_PREFERENCE) {
               return level.parse().map(Self::GpuPreference).map_err(drop);
            }
            if let Some(percent) = name.strip_prefix(VIEWER_ZOOM_SPEED) {
               return percent.parse().map(Self::ViewerZoomSpeed).map_err(drop);
            }
            if let Some(minutes) = name.strip_prefix(IDLE_TIMEOUT) {
               return minutes.parse().map(Self::IdleTimeout).map_err(drop);
            }
            let count = name.strip_prefix(QUICK_REACTIONS).ok_or(())?;
            return count.parse().map(Self::QuickReactions).map_err(drop);
         },
      })
   }
}

/// What plays in place of one of Discord's bundled sounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundSource {
   Silence,
   /// The file imported for the sound.
   Imported,
}

/// Where a wasm plugin's decorator draws, and what an item's id names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decoration {
   /// Under a message's content, by message id.
   MessageContent,
   /// After a message's timestamp, by message id.
   MessageHeader,
   /// A message's body text, which a decorator's tint mixes into, by message
   /// id.
   MessageText,
   /// After a name in the member and DM lists, and after the display name on
   /// phone profiles, by user id.
   MemberName,
   /// After the author's name in message headers, by user id.
   AuthorName,
   /// Before a channel's name, by channel id.
   ChannelStart,
   /// At a channel row's end, by channel id.
   ChannelEnd,
   /// A row of a server's tooltip, by server id.
   ServerTooltip,
   /// A titled section on phone profiles, by user id.
   ProfileSection,
   /// Under a message's content like [`Self::MessageContent`], its text
   /// taken as Discord markup in the message's server and channel.
   MessageContentMarkup,
   /// At the top of Discord's settings page, by page number, which
   /// [`crate::platform::Platform::settings_page_name`] names. Desktop only.
   SettingsPage,
   /// At the end of a person's row in a voice channel, by user id. Windows
   /// desktop only.
   VoiceUser,
   /// Over a person's tile in a call, by user id. Windows desktop only.
   CallTile,
   /// Over a screen share's tile in a call, by the streamer's user id.
   /// Windows desktop only.
   StreamTile,
   /// Above a message's content, by message id: each piece's text an earlier
   /// version, drawn dimmed in the body's type with Discord's "(edited)".
   MessageEdits,
   /// A message's row, which a decorator's tint washes, its alpha the share,
   /// by message id.
   MessageRow,
   /// The toolbar over a message, whose own buttons a drawing hides, by
   /// message id.
   MessageToolbar,
   /// A message's pictures, which a drawing turns gray, by message id.
   MessageMedia,
}

/// An icon a decoration draws, filled with `color` (32-bit ARGB). Phones show
/// `uri` as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glyph {
   /// What [`crate::wasm_decoration_press`] takes for a left click on it, when
   /// its plugin wants them.
   pub press:    Option<u64>,
   /// SVG sources, one unless it animates.
   pub frames:   Vec<String>,
   pub frame_ms: u32,
   pub color:    Option<u32>,
   pub uri:      Option<String>,
}

/// One run of what a wasm decorator drew. Colors are 32-bit ARGB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
   pub text:  String,
   pub color: Option<u32>,
   pub icons: Vec<Glyph>,
}

/// What one wasm decorator drew for one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
   pub priority: i32,
   pub pieces:   Vec<Piece>,
   pub tint:     Option<u32>,
}

impl Rendered {
   /// The pieces' text as one run, for places that draw one.
   #[must_use]
   pub fn text(&self) -> String {
      self.pieces.iter().map(|piece| piece.text.as_str()).collect()
   }

   /// The first piece's color, for places that draw one run.
   #[must_use]
   pub fn color(&self) -> Option<u32> {
      self.pieces.iter().find_map(|piece| piece.color)
   }

   pub fn icons(&self) -> impl Iterator<Item = &Glyph> {
      self.pieces.iter().flat_map(|piece| &piece.icons)
   }
}

/// A wasm plugin's decorator, as platforms see it.
#[derive(Clone, Debug)]
pub struct WasmDecorator {
   pub id:         u64,
   pub plugin:     String,
   pub decoration: Decoration,
   pub priority:   i32,
   /// A profile section's heading, empty at other decorations.
   pub title:      String,
}

/// The channel kind a wasm sidebar row stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarKind {
   Text,
   Voice,
   Stage,
   Announcement,
   Forum,
   Media,
   Category,
}

/// A call member a masked voice or stage row draws under itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarPerson {
   pub user: u64,
   pub name: String,
   pub avatar: Option<String>,
}

/// One injected channel list row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarRow {
   pub kind:         SidebarKind,
   pub participants: Vec<SidebarPerson>,
}

/// Rows a wasm plugin draws around `channel` in the channel list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarAnchor {
   pub channel:  u64,
   pub fallback: Vec<u64>,
   pub before:   Vec<SidebarRow>,
   pub after:    Vec<SidebarRow>,
}

/// How a DM section orders its channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmSectionOrder {
   Recent,
   Custom,
}

/// A collapsible named section in the desktop Home DM list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmSectionSpec {
   pub id:        String,
   pub name:      String,
   pub color:     Option<u32>,
   pub channels:  Vec<u64>,
   pub collapsed: bool,
   pub order:     DmSectionOrder,
}

/// Custom sections and native-header configuration for the desktop Home DM list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmListLayoutSpec {
   pub sections:               Vec<DmSectionSpec>,
   pub dm_section_collapsible: bool,
   pub dm_section_collapsed:   bool,
}

impl DmListLayoutSpec {
   #[must_use]
   pub fn has_duplicate_section_ids(&self) -> bool {
      let mut seen = std::collections::HashSet::with_capacity(self.sections.len());
      self.sections.iter().any(|section| !seen.insert(&section.id))
   }
}

/// Reorder a custom DM section before or after another section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmSectionMove {
   pub section: String,
   pub target:  String,
   pub after:   bool,
}

/// Move or pin a DM channel into a custom section, or unpin it when `section` is `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmChannelMove {
   pub channel: u64,
   pub section: Option<String>,
   pub target:  Option<u64>,
   pub after:   bool,
}

/// Interaction on a DM section header or the native Direct Messages header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DmSectionEvent {
   Toggle(String),
   ContextMenu(String),
   ToggleDmSection,
   MoveSection(DmSectionMove),
   MoveChannel(DmChannelMove),
}

/// A GPUI key name held with Ctrl or Alt, or for a global shortcut a key name
/// from the platform's global key hook, held with any modifiers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutSpec {
   pub key:   Arc<str>,
   pub ctrl:  bool,
   pub shift: bool,
   pub alt:   bool,
}

impl ShortcutSpec {
   /// How the keys read on a settings page and as a shortcut setting saves
   /// them, like `Ctrl+Shift+T`.
   #[must_use]
   pub fn label(&self) -> String {
      let mac = cfg!(target_os = "macos");
      let mut parts = Vec::new();
      if self.ctrl {
         parts.push(if mac { "Cmd" } else { "Ctrl" }.to_owned());
      }
      if self.alt {
         parts.push(if mac { "Option" } else { "Alt" }.to_owned());
      }
      if self.shift {
         parts.push("Shift".to_owned());
      }
      let mut chars = self.key.chars();
      parts.push(
         chars
            .next()
            .map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect()),
      );
      parts.join("+")
   }

   /// Reads a [`Self::label`] back in any case, `None` without one key or
   /// without Ctrl or Alt.
   #[must_use]
   pub fn parse(text: &str) -> Option<Self> {
      let (mut ctrl, mut shift, mut alt, mut key) = (false, false, false, None);
      for part in text.split('+') {
         match part.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "cmd" => ctrl = true,
            "alt" | "option" => alt = true,
            "shift" => shift = true,
            "" => return None,
            other => {
               if key.replace(other.to_owned()).is_some() {
                  return None;
               }
            },
         }
      }
      (ctrl || alt).then(|| {
         Some(Self {
            key: key?.into(),
            ctrl,
            shift,
            alt,
         })
      })?
   }
}

/// A wasm plugin's profile tab, as platforms see it.
#[derive(Clone, Debug)]
pub struct WasmTab {
   pub id:       u64,
   pub plugin:   String,
   pub title:    String,
   pub priority: i32,
}

/// How a floating panel opens, beside the [`PageSpec`] it draws.
#[expect(
   clippy::struct_excessive_bools,
   reason = "the flags of the WIT record it carries"
)]
#[derive(Clone, Copy, Debug)]
pub struct FloatingPanelLook {
   /// How wide the card is drawn, and what the plugin bounds that to. None
   /// either way is unbounded.
   pub width:         PanelWidth,
   pub min_width:     Option<f32>,
   pub max_width:     Option<f32>,
   /// Window-relative pixels of its top-left corner, or the host's own
   /// corner without them.
   pub at:            Option<(f32, f32)>,
   pub minimized:     bool,
   /// Whether a press anywhere on it drags it, not only its header.
   pub drag_anywhere: bool,
   /// Which header controls it draws.
   pub minimizable:   bool,
   pub closable:      bool,
   /// How tall its body may grow before it scrolls.
   pub max_height:    PanelHeight,
}

/// How tall a floating panel's body may grow before it scrolls.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PanelHeight {
   /// The host's own cap, just over half the window.
   #[default]
   Standard,
   Fixed(f32),
   /// No cap: as tall as its nodes, which then never scroll.
   Fit,
}

/// How wide a floating panel's card is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PanelWidth {
   /// The host's own width.
   #[default]
   Standard,
   Fixed(f32),
   /// As wide as its widest row, bounded only by `min_width` and `max_width`.
   Fit,
}

/// A wasm plugin's page: its title and the node tree it built.
#[derive(Clone, Debug)]
pub struct PageSpec {
   pub title:  String,
   pub root:   PageNode,
   /// Set when the plugin opened it as a dialog.
   pub dialog: Option<DialogSpec>,
   /// A second tree, drawn in a floating panel's header beside the collapse
   /// and close controls. Other surfaces ignore it.
   pub header: Option<PageNode>,
}

/// What makes a page a dialog.
#[derive(Clone, Debug)]
pub struct DialogSpec {
   pub subtitle: Option<String>,
   pub size:     DialogSize,
   /// Its buttons go in the footer in place of Close.
   pub footer:   Option<PageNode>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogSize {
   Small,
   Medium,
   Large,
}

/// One node of a page. `key` names it in [`PageEvent`]s.
#[derive(Clone, Debug)]
pub struct PageNode {
   pub key:      u32,
   pub kind:     PageKind,
   pub children: Vec<Self>,
}

/// One entry of a select.
#[derive(Clone, Debug)]
pub struct SelectEntry {
   pub value: String,
   pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
   None,
   Xs,
   Sm,
   Md,
   Lg,
   Xl,
}

impl Space {
   /// In logical pixels, Discord's spacing scale.
   #[must_use]
   pub const fn px(self) -> f32 {
      match self {
         Self::None => 0.0,
         Self::Xs => 4.0,
         Self::Sm => 8.0,
         Self::Md => 12.0,
         Self::Lg => 16.0,
         Self::Xl => 24.0,
      }
   }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
   Start,
   Center,
   End,
   Stretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextStyle {
   Body,
   Muted,
   Heading,
   Label,
   Code { highlight: bool },
}

/// Whether a track's span and its count of steps stay inside a float, taken
/// in f64 because both overflow in f32 while the bounds are finite: a span
/// wider than `f32::MAX` divides every fraction by infinity, and a step that
/// fine snaps every value to one end.
pub fn divides(min: f32, max: f32, step: f32) -> bool {
   let span = f64::from(max) - f64::from(min);
   span <= f64::from(f32::MAX) && (step <= 0.0 || span / f64::from(step) <= f64::from(f32::MAX))
}

/// Whether a track the platform draws itself can reach both of its bounds
/// in steps of `step` (zero for none).
///
/// It [`divides`], and its span is a whole number of steps whose last lands
/// on `max` as a float does (0 to 7 by 3 ends at 6), or rounds past it, which
/// a track clamps (-1 to 0 by 0.1 ends at 1.5e-8). The count is let off by a
/// millionth of itself, as 0.1 does not divide 1 exactly in a float.
#[must_use]
#[expect(
   clippy::cast_possible_truncation,
   reason = "the track reports its top in f32, so that is where it has to equal max"
)]
pub fn steps_fit(min: f32, max: f32, step: f32) -> bool {
   /// How far a step count may fall off a whole number, per step.
   const SLACK: f64 = 1.0e-6;
   if !divides(min, max, step) {
      return false;
   }
   if step <= 0.0 {
      return true;
   }
   let steps = (f64::from(max) - f64::from(min)) / f64::from(step);
   let whole = steps.round();
   whole >= 1.0
      && (steps - whole).abs() <= SLACK * whole
      && f64::mul_add(whole, f64::from(step), f64::from(min)) as f32 >= max
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonStyle {
   Primary,
   Secondary,
   Ghost,
   Pill,
   Icon,
   Danger,
}

#[derive(Clone, Debug)]
pub enum PageKind {
   Row {
      gap:   Space,
      align: Align,
      wrap:  bool,
   },
   Column {
      gap:   Space,
      align: Align,
   },
   Text {
      text:  String,
      style: TextStyle,
      /// 0xRRGGBB.
      color: Option<u32>,
   },
   Button {
      label:    String,
      icon:     Option<IconSpec>,
      style:    ButtonStyle,
      active:   bool,
      disabled: bool,
   },
   Input {
      text:        String,
      placeholder: String,
      search:      bool,
      multiline:   bool,
   },
   Scroll {
      max_height: Option<u32>,
      columns:    u8,
   },
   Image {
      url:    String,
      width:  u32,
      height: u32,
   },
   Icon(IconSpec),
   Toggle {
      label: String,
      on:    bool,
   },
   Divider,
   /// Picks report [`PageEvent::Typed`] with the entry's value.
   Select {
      entries:  Vec<SelectEntry>,
      selected: Option<String>,
   },
   /// Discord's segmented control. Picks report [`PageEvent::Typed`] like a
   /// select.
   Segmented {
      entries:  Vec<SelectEntry>,
      selected: Option<String>,
   },
   /// Discord's progress bar, `value` from 0 to 1, `label` for screen readers.
   Progress {
      value: f32,
      label: String,
   },
   /// Discord's slider over `min..=max` in `step`s, at `value`. A drag
   /// reports [`PageEvent::Typed`] with the value as a decimal.
   Slider {
      min:   f32,
      max:   f32,
      step:  f32,
      value: f32,
      marks: Vec<SliderMark>,
   },
   /// Two thumbs on one track over `min..=max` in `step`s, the low end kept
   /// under the high one. A drag reports [`PageEvent::Dragged`]. Drawn by the
   /// platform itself, so it carries no marks.
   Range {
      min:    f32,
      max:    f32,
      step:   f32,
      low:    f32,
      high:   f32,
   },
   /// A radio group. Picks report [`PageEvent::Typed`] like a select.
   Radio {
      entries:  Vec<SelectEntry>,
      selected: Option<String>,
   },
   /// A checkbox and its label. Clicks report [`PageEvent::Toggled`].
   Checkbox {
      label:   String,
      checked: bool,
   },
   /// Discord's text badge, filled with `color` (0xRRGGBB) or the theme's.
   Badge {
      text:  String,
      color: Option<u32>,
   },
   /// Discord markup drawn like a message.
   Markup(String),
   /// The first child with its siblings floating over it on hover.
   HoverRow,
   /// The first child in a column `width` wide with the others beside it, each
   /// side at most `height` tall and scrolling on its own.
   Panes {
      width:  u32,
      height: u32,
   },
   /// The first child, whose right click menu lists the others.
   ContextMenu,
   /// Text tabs, the picked one underlined. Picks report [`PageEvent::Typed`]
   /// like a select.
   Tabs {
      entries:  Vec<SelectEntry>,
      selected: Option<String>,
   },
   /// Discord's icon for server `guild`, `size` points or the next smaller
   /// size Discord has.
   ServerIcon {
      guild: u64,
      size:  u32,
   },
}

/// A tick under a [`PageKind::Slider`].
#[derive(Clone, Debug, PartialEq)]
pub struct SliderMark {
   pub value: f32,
   pub label: Option<String>,
}

/// A page control a platform draws only where it can: most are the client's
/// own component, so a platform offers them where it has that component.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageControl {
   Segmented,
   Progress,
   Slider,
   Range,
   Radio,
   Checkbox,
   Badge,
   Markup,
   HoverRow,
   Panes,
   ContextMenu,
   ServerIcon,
   Tabs,
}

/// What the user did on a wasm plugin's page.
#[derive(Clone, Debug)]
pub enum PageEvent {
   Pressed(u32),
   Toggled(u32, bool),
   Typed(u32, String),
   /// A range's pair in its own units, with the scale the drag was drawn on,
   /// so a drag on a scale the plugin has since replaced is dropped.
   Dragged {
      node:  u32,
      low:   f32,
      high:  f32,
      scale: [u32; 3],
   },
   Dismissed,
}

/// A row in a menu or a picker.
#[derive(Clone, Debug)]
pub struct ChoiceSpec {
   pub label:  String,
   pub icon:   Option<IconSpec>,
   pub danger: bool,
}

impl ChoiceSpec {
   /// A row without an icon.
   #[must_use]
   pub fn new(label: &str, danger: bool) -> Self {
      Self {
         label: label.to_owned(),
         icon: None,
         danger,
      }
   }
}

/// Which context menu a plugin's row belongs in. Every menu but the
/// message one is Desktop only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuTarget {
   /// The message menu, which every platform has.
   Message,
   /// A person, wherever one is right clicked.
   User,
   /// A channel in the server's channel list.
   Channel,
   /// A server in the server list.
   Guild,
   /// A message search result, whose callbacks are a message row's.
   SearchResult,
   /// The toolbar over a hovered message, where a row is a button.
   MessageToolbar,
}

/// Which side of one of Discord's own menu rows a plugin's row goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuSide {
   Before,
   After,
   /// At the end of the group the row is in.
   With,
}

/// A wasm plugin's row in a context menu.
#[derive(Clone, Debug)]
pub struct WasmAction {
   pub id:          u64,
   pub plugin:      String,
   pub row:         ChoiceSpec,
   pub priority:    i32,
   /// Shown only where [`crate::wasm_action_asked`] (or, for the other
   /// menus, [`crate::wasm_menu_asked`]) answers `Some(true)`.
   pub conditional: bool,
   /// A submenu on Desktop.
   pub children:    Vec<ChoiceSpec>,
   /// Which menu it sits in.
   pub target:      MenuTarget,
}

/// A wasm plugin's row in the menu a GIF in the GIF picker opens.
#[derive(Clone, Debug)]
pub struct WasmGifAction {
   pub id:     u64,
   pub plugin: String,
   pub row:    ChoiceSpec,
}

/// The GIF a picker menu row was pressed on.
#[derive(Clone, Debug)]
pub struct PickedGif {
   /// What sending it posts, like a Tenor page.
   pub url:    String,
   /// The animated picture the picker draws, when the platform saw it drawn.
   pub src:    Option<String>,
   pub width:  u32,
   pub height: u32,
}

/// A row in the message box's `:` autocomplete.
#[derive(Clone, Debug)]
pub struct Completion {
   /// What the text after `:` matches by prefix, like `jolly`.
   pub name:   String,
   /// What picking it puts in the message box, like `:jolly:`.
   pub insert: String,
}

/// A wasm plugin's rows in the message box's `:` autocomplete.
#[derive(Clone, Debug)]
pub struct WasmCompletions {
   pub id:     u64,
   pub plugin: String,
   pub rows:   Vec<Completion>,
}

/// Messages a wasm plugin folds into one row for each run of them, by the
/// texts that row has for one message and for more, `{count}` in them.
#[derive(Clone, Debug)]
pub struct MessageFold {
   pub id:    u64,
   pub one:   String,
   pub other: String,
}

/// Why a theme or font change did not happen.
#[derive(Clone, Debug)]
pub enum LookError {
   NotOnThisPlatform,
   Failed(String),
}

/// A `.theme.css` or `.theme.json` file in the themes folder.
#[derive(Clone, Debug)]
pub struct ThemeInfo {
   pub file:        String,
   pub name:        String,
   pub description: Option<String>,
   pub author:      Option<String>,
}

/// Colors or fonts a wasm plugin sets, taken back by the id it set them with.
#[derive(Clone, Debug)]
pub enum Look {
   ThemeFile(String),
   ThemeCss(String),
   Fonts { main: String, mono: String },
}

/// The open channel's message box as it last drew: its text, and the selected byte range in it,
/// `start` at most `end`, both on char boundaries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposerText {
   pub text:  String,
   pub start: usize,
   pub end:   usize,
}

/// The two lines of text in a desktop notification.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationText {
   pub title: String,
   pub body:  String,
}

/// A picker under the message box whose presses plugins take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picker {
   Emoji,
   Sticker,
}

/// What a double tap on a message starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
   Reply,
   Edit,
}

/// Keyboard state captured before dispatching a desktop double click.
#[derive(Clone, Copy, Debug, Default)]
pub struct TapModifiers {
   pub ctrl:      bool,
   pub shift:     bool,
   pub alt:       bool,
   pub backspace: bool,
   pub delete:    bool,
}

/// The lens over the media viewer's picture while it is pressed, as each
/// press starts it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageLens {
   /// How many times as large the lens shows the picture, from 1 to 50.
   pub zoom:     f64,
   /// The lens across, in pixels, from 50 to 1000.
   pub size:     f64,
   /// Zoom per wheel notch (0.1 to 5). Shift changes the size by 100 times this value.
   pub speed:    f64,
   /// Turning the wheel up adds.
   pub inverted: bool,
   pub square:   bool,
   /// Shows the picture's pixels unsmoothed.
   pub nearest:  bool,
}

/// Keys held down in Discord's window, as a click on a message saw them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "each field is one key")]
pub struct HeldKeys {
   pub backspace: bool,
   pub shift:     bool,
   pub ctrl:      bool,
   pub alt:       bool,
}

/// What a phone draws in place of gg sans.
#[derive(Clone, Copy, Debug)]
pub enum Face {
   Discord,
   System,
   Imported,
}

/// A hold a platform handed out, which it takes back by the same value.
#[derive(Clone, Copy, Debug)]
pub enum Holding {
   StreamCodecs(u64),
   Tweak(u64),
   Hidden(u64),
   /// Views hidden by their type name.
   View(u64),
}

/// What the user has open.
#[derive(Clone, Debug, Default)]
pub struct Here {
   pub channel: Option<String>,
   pub guild:   Option<String>,
   pub me:      Option<String>,
}

/// Something the user should hear about outside the settings page.
pub enum Notice<'a> {
   /// The site has a newer loader or newer plugins.
   UpdateAvailable(&'a Update),
   /// Plugins updated in place.
   PluginsUpdated(&'a [String]),
}

/// A picture on a plugin's banner, like an avatar or a server icon.
#[derive(Clone, Copy, Debug)]
pub struct BannerPicture<'a> {
   /// An `https` URL the plugin may load images from.
   pub url:   &'a str,
   /// A circle, else a square with rounded corners.
   pub round: bool,
}

/// What a plugin's banner opens when its Jump button is pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BannerJump {
   /// The server, or `None` for a DM.
   pub guild:   Option<u64>,
   pub channel: u64,
   pub message: Option<u64>,
}

/// The window corner a [`BannerSpec`] sits in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Corner {
   #[default]
   BottomRight,
   BottomLeft,
   TopRight,
   TopLeft,
}

/// A banner a plugin places itself.
#[derive(Clone, Copy, Debug)]
pub struct BannerSpec<'a> {
   pub plugin:    &'a str,
   pub title:     &'a str,
   pub body:      Option<&'a str>,
   pub picture:   Option<BannerPicture<'a>>,
   pub corner:    Corner,
   /// How long it stays, or until it is closed.
   pub duration:  Option<Duration>,
   /// How solid its background is, in percent.
   pub opacity:   u8,
   /// The most banners its corner shows while this is the newest there.
   pub at_most:   u8,
   /// Whether a press on it closes it and reaches
   /// [`crate::wasm_button_pressed`].
   pub pressable: bool,
}

/// Why the platform could not register a wasm slash command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandRefusal {
   NotOnThisPlatform,
   Taken,
}

/// A wasm plugin's registered slash command.
#[derive(Clone, Debug)]
pub struct WasmCommand {
   pub id:          u64,
   pub name:        String,
   pub description: String,
   pub icon:        Option<IconSpec>,
   pub plugin:      String,
   /// What `declare` declared, or `None` for a `register`ed command, which
   /// takes the text typed after its name.
   pub parameters:  Option<Vec<crate::arguments::Parameter>>,
   /// The subcommands it declared, run by the path after its name, none for
   /// a command without.
   pub subcommands: Vec<crate::arguments::Subcommand>,
}

/// What a wasm slash command left to do once its reply was shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
   Nothing,
   Send(String),
}

/// One voice the operating system's speech voices offer, for `ui.speech-voices`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechVoice {
   /// What `Platform::speak` takes as its voice: the voice's name.
   pub id: String,
   /// The voice's display name.
   pub name: String,
   /// Language tag like `en-US`. Empty when the platform does not say.
   pub lang: String,
   /// Whether this is the system's default voice.
   pub is_default: bool,
}

pub trait Platform: Sync {
   /// Sends `request` through the platform's own HTTP stack.
   fn send(&self, request: &Request) -> Result<Response, FetchError>;

   /// Runs `sql` with `args` bound to its `?`s over the cache at `database`.
   fn query(&self, database: &Path, sql: &str, args: &[String]) -> Result<Rows, StoreError>;

   /// Sends `method path` with Phoenix's session headers and waits for the
   /// answer.
   fn discord(
      &self,
      method: &str,
      path: &str,
      headers: Vec<(String, String)>,
      body: Vec<u8>,
   ) -> Result<Response, DiscordError>;

   /// Opens Phoenix's `OAuth2` authorize flow and returns the redirect URL.
   fn authorize(&self, request: &Authorization) -> Result<String, DiscordError>;

   /// Marks each server in `guilds` read the way the client's own Mark As
   /// Read does.
   fn mark_read(&self, _guilds: &[u64]) -> Result<(), DiscordError> {
      Err(DiscordError::NotOnThisPlatform)
   }

   /// Changes whether the account shares the games it plays, through Discord's
   /// own user settings update. Desktop only.
   fn set_game_activity(&self, _shown: bool) -> Result<(), DiscordError> {
      Err(DiscordError::NotOnThisPlatform)
   }

   /// Turns the account's switch `key`, a dotted settings key like
   /// `status.show_current_game`, on or off through Discord's own user
   /// settings update. Desktop only.
   fn set_account_switch(&self, _key: &str, _on: bool) -> Result<(), DiscordError> {
      Err(DiscordError::NotOnThisPlatform)
   }

   /// Mutes, deafens or leaves voice the way Discord's own buttons do.
   /// Desktop only.
   fn voice(&self, _action: VoiceAction) -> Result<(), DiscordError> {
      Err(DiscordError::NotOnThisPlatform)
   }

   /// Runs libdiscord's command `request` (`{"type": name, ...args}`) and
   /// returns its JSON reply, on clients that have the command layer.
   fn command(&self, _name: &str, _request: &str) -> Result<String, DiscordError> {
      Err(DiscordError::NoCommands)
   }

   /// [`Self::discord`] as the signed-in account `account` (a user id), and
   /// never as another.
   fn discord_as(
      &self,
      _account: &str,
      _method: &str,
      _path: &str,
      _headers: Vec<(String, String)>,
      _body: Vec<u8>,
   ) -> Result<Response, DiscordError> {
      Err(DiscordError::NoSession)
   }

   /// [`Self::command`] on the client of the signed-in account `account`, and
   /// never another's.
   fn command_as(&self, _account: &str, _name: &str, _request: &str) -> Result<String, DiscordError> {
      Err(DiscordError::NoCommands)
   }

   /// Starts Go Live on `source`, or switches the running stream to it, the
   /// way the Go Live window's source tiles do. `sound` overrides Discord's
   /// saved Go Live sound for this start.
   fn share_screen(&self, _source: &str, _sound: Option<bool>) -> Result<(), DiscordError> {
      Err(DiscordError::NotOnThisPlatform)
   }

   /// Stops stream `key` the way its tile's stop does.
   fn stop_stream(&self, _key: &str) -> Result<(), DiscordError> {
      Err(DiscordError::NotOnThisPlatform)
   }

   /// What the account's last Go Live start shared, from any path, which is
   /// the running stream's while one runs.
   fn last_share(&self) -> Option<Share> {
      None
   }

   /// The sources Go Live can share.
   fn share_sources(&self) -> Result<ShareSources, DiscordError> {
      Err(DiscordError::NotOnThisPlatform)
   }

   /// The account in front, on a platform that keeps several signed in at
   /// once. Plugin hooks ask from Discord's own threads, so it reads only
   /// what the platform already holds and never calls into Discord.
   fn front_account(&self) -> FrontAccount {
      FrontAccount::Untracked
   }

   /// Whether a client signed in as `user` runs now, which tells the account
   /// Discord's switcher names from one it no longer runs. False where the
   /// platform can't tell.
   fn runs_account(&self, _user: u64) -> bool {
      false
   }

   /// Whether all gateway and history traffic belongs to this one user.
   /// A platform serving multiple accounts must verify that it has just one.
   fn only_account(&self, _user: u64) -> bool {
      cfg!(any(target_os = "android", target_os = "ios"))
   }

   /// The OS and CPU plugins are matched against, as `std::env::consts`
   /// names them.
   fn host(&self) -> (&'static str, &'static str) {
      (std::env::consts::OS, std::env::consts::ARCH)
   }

   /// Keeps the platform's own JS state in `ctx`'s userdata.
   fn init(&self, ctx: &Ctx<'_>) -> rquickjs::Result<()>;

   /// Adds the platform's namespaces to a plugin's `phoenix` object, the
   /// ones `permissions` grants.
   fn api<'js>(
      &self,
      ctx: &Ctx<'js>,
      plugin: &str,
      permissions: &Permissions,
      api: &Object<'js>,
      messages: &Object<'js>,
   ) -> rquickjs::Result<()>;

   /// Adds what only the console prompt's `phoenix` object gets.
   fn console<'js>(&self, _ctx: &Ctx<'js>, _phoenix: &Object<'js>) -> rquickjs::Result<()> {
      Ok(())
   }

   /// Drops what `plugin` registered with the platform.
   fn unload(&self, ctx: &Ctx<'_>, plugin: &str);

   /// Starts the staff unlock against `image`.
   fn staff(&self, image: &'static Image<'static>);

   /// Runs first in every gateway handler call, with the store it received.
   fn gateway(&self, store: *mut c_void);

   /// Hands a queued gateway event to every open gateway until `expires`, where
   /// the platform can, instead of waiting for the next dispatch.
   fn deliver(&self, _event: &str, _data: &str, _expires: Instant) {}

   /// A plugin hook changed the text of a message from `original` to `shown`.
   fn rewritten(&self, _original: String, _shown: String) {}

   /// Runs before the plugins load, with phoenix's home directory.
   fn before_plugins(&self, _home: &Path) {}

   /// Runs once the plugins loaded. `first_run` is true when the user had no
   /// saved choices yet.
   fn started(&self, first_run: bool, plugins: &[String]);

   /// A plugin was turned on or off, installed, or removed after the start.
   fn plugins_changed(&self) {}

   /// Redraws the settings pages, after what they show changed.
   fn refresh(&self);

   /// A line was logged by the module `target`.
   fn logged(&self, _target: &str) {}

   fn toast(&self, message: &str);

   fn notify(&self, notice: Notice<'_>);

   /// Shows plugin `plugin`'s banner, closing it after a few seconds unless
   /// `sticky`, with `picture` on its left and a button to `jump` where the
   /// platform draws them.
   fn banner(
      &self,
      _plugin: &str,
      _title: &str,
      _body: Option<&str>,
      _sticky: bool,
      _picture: Option<BannerPicture<'_>>,
      _jump: Option<BannerJump>,
   ) {
   }

   /// Shows `banner` as banner `id` until it runs out, is closed, or
   /// [`Self::remove_banner`] takes it down.
   fn show_banner(&self, _id: u64, _banner: &BannerSpec<'_>) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn remove_banner(&self, _id: u64) {}

   /// The Discord build this runs in, as `web/discord.json` and the site's
   /// `discord_loaders` name it, when the platform reads one.
   fn discord_build(&self) -> Option<DiscordBuild> {
      None
   }

   /// The UTC day the running Discord's source was committed, `YYYY-MM-DD`,
   /// which plugins' `min-discord` is compared to, when the platform reads one.
   fn discord_date(&self) -> Option<String> {
      None
   }

   /// What replaces the running loader with the site's newer one.
   fn loader_updates(&self) -> LoaderUpdates {
      LoaderUpdates::ByHand
   }

   /// How the user gets a newer loader when [`Self::loader_updates`] is
   /// [`LoaderUpdates::ByHand`].
   fn loader_update_hint(&self) -> &'static str {
      "restart HaloCord to update"
   }

   /// Installs the site's loader `version`, with `update`'s plugins, and
   /// releases `slot` when done.
   fn update_loader(&self, _slot: Slot, _version: &str, _update: &Update) {}

   /// Answers a debug shell request the core does not know.
   fn route(&self, _request: &remote::Request) -> Option<remote::Reply> {
      None
   }

   /// The endpoints [`Self::route`] answers, for the debug shell's help.
   fn routes(&self) -> &'static str {
      ""
   }

   /// What support asks about this device and Discord first, as labeled
   /// lines for `/debug`.
   fn about(&self) -> Vec<(&'static str, String)> {
      Vec::new()
   }

   /// Adds or replaces the wasm button `id` in `slot`. A press reaches
   /// [`crate::wasm_button_pressed`].
   fn mount_button(
      &self,
      _plugin: &str,
      _slot: MountSlot,
      _id: u64,
      _button: &ButtonSpec,
   ) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Redraws the mounted wasm button `id` in place.
   fn update_button(&self, _id: u64, _button: &ButtonSpec) {}

   fn unmount(&self, _id: u64) {}

   /// Lays the account row out as `layout` says, as layout `id`, until
   /// [`Self::clear_account_layout`] takes `id` back. The latest layout wins.
   fn set_account_layout(&self, _id: u64, _layout: &AccountLayoutSpec) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Brings the loader's own account row layout back if layout `id` is the
   /// one showing.
   fn clear_account_layout(&self, _id: u64) {}

   /// Draws the picture at `url`, an `http(s)` URL the plugin may load, in
   /// place of server folder `folder`'s icons as picture `id`, until
   /// [`Self::unmount`] takes `id` down. The latest picture for a folder
   /// shows.
   fn set_folder_icon(&self, _id: u64, _folder: u64, _url: &str) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Takes `shortcut` from Discord as wasm shortcut `id`. A press reaches
   /// [`crate::wasm_button_pressed`].
   fn add_shortcut(&self, _id: u64, _shortcut: ShortcutSpec) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn remove_shortcut(&self, _id: u64) {}

   /// Like [`Self::add_shortcut`] for wasm shortcut `id`, but in any app and
   /// also without Ctrl or Alt, and the focused app still gets the key.
   fn add_global_shortcut(&self, _id: u64, _shortcut: ShortcutSpec) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn remove_global_shortcut(&self, _id: u64) {}

   /// Takes `shortcut`'s release from everywhere for wasm shortcut `id`. A
   /// release reaches [`crate::wasm_shortcut_released`].
   fn add_global_shortcut_up(
      &self,
      _id: u64,
      _shortcut: ShortcutSpec,
   ) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn remove_global_shortcut_up(&self, _id: u64) {}

   /// Starts taking the next key pressed with its modifiers in any app, which
   /// no app sees, as a shortcut for plugin `owner` to hold, for `timeout`.
   /// Returns the wait for it, which may run on another thread: `None` for
   /// Escape, the time running out, or [`Self::cancel_shortcut_recording`].
   /// Dropping the wait unrun ends the recording.
   fn record_shortcut(&self, _owner: &str, _timeout: Duration) -> Result<ShortcutWait, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Ends the recording plugin `owner` started, which then takes no key.
   fn cancel_shortcut_recording(&self, _owner: &str) {}

   /// Whether this platform can draw wasm user panels now.
   fn user_panels(&self) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Draws wasm user panel `id` as `panel`, adding it the first time, or
   /// hides it with `None`.
   fn show_user_panel(&self, _id: u64, _panel: Option<&PanelSpec>) {}

   fn remove_user_panel(&self, _id: u64) {}

   /// Draws `urls` as a row of round pictures in wasm user panel `id`, then a
   /// chip counting `more` beyond them, or takes the row away when both are
   /// empty.
   fn user_panel_faces(&self, _id: u64, _urls: &[String], _more: u32) {}
   /// Sets the custom sections shown above Direct Messages in the desktop Home
   /// DM list, for registration `id`, until [`Self::remove_dm_list`].
   fn set_dm_list(&self, _id: u64, _layout: DmListLayoutSpec) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Replaces the Home DM list layout previously set as `id`.
   fn update_dm_list(&self, _id: u64, _layout: DmListLayoutSpec) {}

   fn remove_dm_list(&self, _id: u64) {}

   /// Draws `page` as a floating panel over Discord's own window. Desktop
   /// only, and `close_page` and `update_page` take it as any page.
   fn open_floating_panel(
      &self,
      _id: u64,
      _page: &PageSpec,
      _look: &FloatingPanelLook,
   ) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Changes an open floating panel in place. Desktop only.
   fn set_floating_panel(&self, _id: u64, _look: &FloatingPanelLook) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Opens wasm page `id`. What the user does there reaches
   /// [`crate::wasm_page_event`].
   fn open_page(&self, _id: u64, _page: &PageSpec) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Redraws open page `id` from `page`.
   fn update_page(&self, _id: u64, _page: &PageSpec) {}

   fn close_page(&self, _id: u64) {}

   fn here(&self) -> Here {
      Here::default()
   }

   fn insert_composer(&self, _text: &str) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// The open channel's message box as it last drew.
   fn composer_text(&self) -> Option<ComposerText> {
      None
   }

   /// Starts asking [`crate::wasm_notification`] for the text of Discord's
   /// notifications, where the platform can. Called once per hook.
   fn hook_notifications(&self) {}

   /// The name Discord shows for settings page `page`, once that page drew.
   fn settings_page_name(&self, _page: u8) -> Option<String> {
      None
   }

   /// Files the user picks with the OS file picker, none when cancelled.
   fn pick_files(&self) -> Option<Vec<crate::arguments::Attachment>> {
      None
   }

   /// Registers a wasm plugin's slash command with the platform's `/` list.
   fn command_added(&self, _command: &WasmCommand) -> Result<(), CommandRefusal> {
      Err(CommandRefusal::NotOnThisPlatform)
   }

   fn command_removed(&self, _id: u64) {}

   fn copy(&self, _text: &str) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// The clipboard's text, for a plugin with the `clipboard` grant.
   fn paste(&self) -> Result<String, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn open_url(&self, _url: &str) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Starts `program` (an absolute `.exe` path) with `arg` as its only
   /// argument and no console window, returning once it has started.
   fn launch_program(&self, _program: &str, _arg: &str) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Bytes of memory Discord itself holds right now.
   fn memory_in_use(&self) -> Result<u64, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Whole seconds since the keyboard or mouse was last used anywhere on
   /// this machine.
   fn seconds_since_input(&self) -> Result<u64, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Shows `channel` in `guild`, or in the DM list without one, at `message`
   /// when given.
   fn navigate(
      &self,
      _guild: Option<u64>,
      _channel: u64,
      _message: Option<u64>,
   ) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Shows `png` as the icon of the client's windows, or the client's own
   /// without one. Callers have checked it is a PNG.
   fn set_app_icon(&self, _png: Option<&[u8]>) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Opens `plugin`'s settings page, or the list of every plugin without
   /// one. Callers have checked the name is one a plugin could have.
   fn open_sunbird_settings(&self, _plugin: Option<&str>) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Plays `wav` through the default output device in place of the last
   /// sound, or stops that sound without one. Returns once playback starts.
   /// Callers have checked it is a WAV of at most [`crate::wav::MOST`] bytes.
   fn play_sound(&self, _wav: Option<Vec<u8>>) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Speaks `text` aloud in `voice` (the system default without one), at
   /// `volume` percent and `rate` times normal speed. Utterances queue in
   /// order; returns once queued. Callers have checked the text at most
   /// 64 KiB, the volume at most 100 and the rate within 0.05 to 20.
   fn speak(&self, _text: &str, _voice: Option<&str>, _volume: u8, _rate: f32) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// The voices [`Self::speak`] can use.
   fn speech_voices(&self) -> Result<Vec<SpeechVoice>, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Opens the picture at `url` in the client's media viewer.
   fn open_image(&self, _url: &str) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// The client's own text for each intl key of `asked` in the language it
   /// shows, or the English beside it.
   fn discord_texts(&self, asked: &[(String, String)]) -> Vec<String> {
      asked.iter().map(|(_, english)| english.clone()).collect()
   }

   /// Holds `tweak` for plugin `plugin`.
   fn take(&self, _plugin: &str, _tweak: Tweak) -> Result<Holding, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Hides the views with accessibility id `id` for plugin `plugin`.
   fn hide(&self, _plugin: &str, _id: &str) -> Result<Holding, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn let_go(&self, _holding: Holding) {}

   /// Discord's bundled sounds, like `message1`.
   fn sounds(&self) -> Result<Vec<String>, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Plays `source` in place of sound `name` for plugin `plugin`, until
   /// [`Self::let_go`].
   fn replace_sound(
      &self,
      _plugin: &str,
      _name: &str,
      _source: SoundSource,
   ) -> Result<Holding, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Asks plugin `plugin`'s user for a sound file and keeps it for sound
   /// `name`. Blocks.
   fn import_sound(&self, _plugin: &str, _name: &str) -> Result<bool, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Turns presses on messages on or off. On, each double tap reaches
   /// [`crate::wasm_double_tap`], and on Desktop each left press [`crate::wasm_click`].
   fn double_taps(&self, _on: bool) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Whether the left mouse button is down right now, where the system can say.
   fn pointer_held(&self) -> Option<bool> {
      None
   }

   /// Turns left clicks on profile roles and the member list's role headings on or off. On, each
   /// reaches [`crate::wasm_role_press`].
   fn role_presses(&self, _on: bool) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Turns voice channel join interception on or off. On, each user-initiated
   /// join reaches [`crate::wasm_voice_join`].
   fn voice_joins(&self, _on: bool) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Magnifies the media viewer's picture under the pointer while it is
   /// pressed, or stops. The zoom and size a press ends with reach
   /// [`crate::wasm_lens_changed`] with the id that came with its lens.
   fn image_lens(&self, _lens: Option<(u64, ImageLens)>) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Turns single clicks on messages on or off. On, each reaches
   /// [`crate::wasm_message_click`].
   fn message_clicks(&self, _on: bool) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Turns clicks on the "(edited)" mark of messages on or off. On, it
   /// points, and each click reaches [`crate::wasm_edited_click`].
   fn edited_clicks(&self, _on: bool) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }


   /// The keys held down in Discord's window right now, `None` where the OS
   /// can't tell.
   fn keys_held(&self) -> Option<HeldKeys> {
      None
   }

   /// Whether wasm plugins take `picker`'s presses, through
   /// [`crate::wasm_emoji_pick`] and [`crate::wasm_sticker_pick`].
   fn pickers(&self, _picker: Picker, _on: bool) {}

   fn themes(&self) -> Result<Vec<ThemeInfo>, LookError> {
      Err(LookError::NotOnThisPlatform)
   }

   /// Shows `look` until [`Self::drop_look`] with the same `id`, or a newer look of its kind.
   fn set_look(&self, _plugin: &str, _id: u64, _look: &Look) -> Result<(), LookError> {
      Err(LookError::NotOnThisPlatform)
   }

   fn drop_look(&self, _id: u64) {}

   fn open_themes_folder(&self) -> Result<(), LookError> {
      Err(LookError::NotOnThisPlatform)
   }

   fn font_families(&self) -> Result<Vec<String>, LookError> {
      Err(LookError::NotOnThisPlatform)
   }

   /// Asks for a font file and keeps it as plugin `plugin`'s. Blocks.
   fn import_font(&self, _plugin: &str) -> Result<bool, LookError> {
      Err(LookError::NotOnThisPlatform)
   }

   /// Blocks.
   fn set_face(&self, _plugin: &str, _face: Face) -> Result<(), LookError> {
      Err(LookError::NotOnThisPlatform)
   }

   fn restart(&self) -> Result<(), LookError> {
      Err(LookError::NotOnThisPlatform)
   }

   /// What a native library's `query` asks the platform, like a locator's
   /// result as JSON. `None` for what the platform doesn't know.
   fn native_query(&self, _what: &str) -> Option<String> {
      None
   }

   /// Message `id` as JSON, as the client last drew it, for messages its
   /// cache never stored. `None` sends `stores.find-message` to the cache.
   fn drawn_message(&self, _id: u64) -> Option<Arc<str>> {
      None
   }

   /// Asks every visible window for a frame, for a native library drawing
   /// something that moves.
   fn request_frames(&self) {}

   /// Keeps visible windows presenting on every display refresh (turning off
   /// GPUI's damage tracking, hooking `Window::present`, and running a frame
   /// pump) while `on`, or puts things back when `!on`. Returns whether this
   /// build supports it.
   fn animate_frames(&self, _on: bool) -> bool {
      false
   }

   /// From inside a window's draw: asks for that window to present again once
   /// `Window::present` finishes, without re-laying out its UI. When
   /// `pace_with_display`, Wayland chains the next frame on the compositor's
   /// frame callback instead of waiting for a timer.
   fn present_again(&self, _pace_with_display: bool) {}

   /// What `native::backdrop` answers or a plugin's native consent may have
   /// changed, so a theme counting on a background shader can show opaque
   /// while none draws. Runs off Discord's UI and render threads.
   fn backdrop_changed(&self) {}

   /// Shows a picker of `options`, or with `message` a dialog, and waits for
   /// the index picked, `None` when dismissed. Blocks, so call it off
   /// Discord's UI threads.
   fn choose(
      &self,
      _title: Option<&str>,
      _message: Option<&str>,
      _options: &[ChoiceSpec],
   ) -> Result<Option<u32>, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Asks where to save `bytes`, suggesting the file name `name`, and
   /// writes them there. `Ok(false)` when the user cancels. Blocks, so call
   /// it off Discord's UI threads.
   fn save_file(&self, _name: &str, _bytes: &[u8]) -> Result<bool, UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// The answer to the host state `name`, or `None` for a name this
   /// platform doesn't answer.
   fn host_state(&self, _name: &str) -> Option<String> {
      None
   }

   /// Whether pages can hold `control`, drawn by the client's own component.
   fn page_control(&self, _control: PageControl) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn action_added(&self, _action: &WasmAction) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn action_removed(&self, _action: &WasmAction) {}

   /// Moves action `id`'s row next to Discord's own row named `row`, like
   /// `mark-read`, in the menus that have it.
   fn place_action(&self, _id: u64, _side: MenuSide, _row: &str) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Adds `action` to the GIF picker's menu. Pressing it reaches
   /// [`crate::wasm_gif_press`].
   fn gif_action_added(&self, _action: &WasmGifAction) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn gif_action_removed(&self, _action: &WasmGifAction) {}

   /// Adds `completions` to the message box's `:` autocomplete.
   fn completions_added(&self, _completions: WasmCompletions) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn completions_removed(&self, _id: u64) {}

   /// Takes `fold`, with no messages in it until [`Self::fold_updated`].
   fn fold_added(&self, _fold: MessageFold) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn fold_updated(&self, _id: u64, _messages: Vec<u64>) {}

   fn fold_removed(&self, _id: u64) {}

   /// Whether this client has a place to draw `decoration`.
   fn supports_decoration(&self, _decoration: Decoration) -> Result<(), UiRefusal> {
      Ok(())
   }

   fn decorator_added(&self, _decorator: &WasmDecorator) {}

   fn decorator_removed(&self, _decorator: &WasmDecorator) {}

   /// Replaces wasm `plugin`'s channel list rows with `anchors`, an empty list removing them.
   fn set_channel_sidebar_rows(&self, _plugin: &str, _anchors: &[SidebarAnchor]) {}

   /// Adds `tab` to profiles. Opening it reaches [`crate::wasm_tab_opened`].
   fn tab_added(&self, _tab: &WasmTab) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   fn tab_removed(&self, _tab: &WasmTab) {}

   /// Draws `page` as `tab`'s page on `user`'s profile, redrawn through
   /// [`Self::update_page`] and taken down through [`Self::close_page`].
   fn show_tab(
      &self,
      _tab: &WasmTab,
      _user: u64,
      _id: u64,
      _page: &PageSpec,
   ) -> Result<(), UiRefusal> {
      Err(UiRefusal::NotOnThisPlatform)
   }

   /// Forgets what `decorator` drew for item `id`, or for every item, and
   /// asks it again.
   fn redecorate(&self, _decorator: &WasmDecorator, _id: Option<u64>) {}
}

#[cfg(test)]
mod tests {
   use super::ShortcutSpec;

   #[test]
   fn a_shortcut_reads_back_what_its_label_says() {
      let spec = ShortcutSpec {
         key:   "t".into(),
         ctrl:  true,
         shift: true,
         alt:   false,
      };
      let label = spec.label();
      assert!(label.ends_with("+Shift+T"), "{label}");
      assert_eq!(ShortcutSpec::parse(&label), Some(spec));
      assert_eq!(
         ShortcutSpec::parse("alt + PageDown").map(|spec| spec.key),
         Some("pagedown".into())
      );
      for refused in ["", "T", "Shift+T", "Ctrl+", "Ctrl+A+B", "Ctrl++"] {
         assert_eq!(ShortcutSpec::parse(refused), None, "{refused}");
      }
   }
}
