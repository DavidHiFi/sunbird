//! Shows a channel or a message in the running window, through Discord's own
//! `discord://` links: a second launch of Discord's executable with
//! `--url -- discord://...` hands the link to the running app and exits, and
//! the app opens it like a clicked message link.

#![cfg_attr(target_os = "linux", allow(dead_code, reason = "Linux opens places with `select`"))]

use std::{
   process::{
      Command,
      Stdio,
   },
   sync::{
      OnceLock,
      mpsc::{
         self,
         SyncSender,
         TrySendError,
      },
   },
};

/// Links waiting for a hand-off, beyond the one running.
const QUEUED: usize = 8;

static LINKS: OnceLock<Option<SyncSender<String>>> = OnceLock::new();

/// The `discord://` link to `channel` in `guild` (a DM or group DM without
/// one), at `message` when given. `None` for a zero id.
pub fn link(guild: Option<u64>, channel: u64, message: Option<u64>) -> Option<String> {
   if channel == 0 || guild == Some(0) || message == Some(0) {
      return None;
   }
   let guild = guild.map_or_else(|| "@me".to_owned(), |guild| guild.to_string());
   let at = message.map_or_default(|message| format!("/{message}"));
   Some(format!("discord://-/channels/{guild}/{channel}{at}"))
}

/// Queues `link` for the running window. False when the queue is full or the
/// hand-off worker could not start.
pub fn open(link: String) -> bool {
   let links = LINKS.get_or_init(|| {
      let (send, receive) = mpsc::sync_channel::<String>(QUEUED);
      std::thread::Builder::new()
         .name("sunbird-navigate".into())
         .spawn(move || {
            for link in receive {
               hand_off(&link);
            }
         })
         .map_err(|err| log::warn!("navigate: {err}"))
         .ok()
         .map(|_| send)
   });
   let Some(links) = links else {
      return false;
   };
   match links.try_send(link) {
      Ok(()) => true,
      Err(TrySendError::Full(_)) => {
         log::warn!("navigate: {QUEUED} links already waiting");
         false
      },
      Err(TrySendError::Disconnected(_)) => false,
   }
}

/// Runs Discord's executable with `link` and waits for it to hand off.
fn hand_off(link: &str) {
   let exe = match std::env::current_exe() {
      Ok(exe) => exe,
      Err(err) => {
         log::warn!("navigate: {err}");
         return;
      },
   };
   let mut command = Command::new(exe);
   command
      .args(["--url", "--", link])
      .stdin(Stdio::null())
      .stdout(Stdio::null())
      .stderr(Stdio::null());
   #[cfg(windows)]
   {
      use std::os::windows::process::CommandExt as _;
      const CREATE_NO_WINDOW: u32 = 0x0800_0000;
      command.creation_flags(CREATE_NO_WINDOW);
   }
   match command.status() {
      Ok(status) if status.success() => {},
      Ok(status) => log::warn!("navigate: hand-off exited with {status}"),
      Err(err) => log::warn!("navigate: {err}"),
   }
}

/// A place to show: its server (none for a DM), channel and message.
#[cfg(target_os = "linux")]
type Place = (Option<u64>, u64, Option<u64>);

/// Where [`select`] queues places for its thread.
#[cfg(target_os = "linux")]
static PLACES: OnceLock<Option<SyncSender<Place>>> = OnceLock::new();

/// Shows `channel` (in `guild`, or among the DMs) with libdiscord's
/// `select_channel`, then scrolls to `message` with `jump_to_message`, on a
/// thread of its own: the commands may wait on Discord, and plugins call this
/// from threads Discord may itself wait on. False when the place is invalid or
/// too many are already waiting.
#[cfg(target_os = "linux")]
pub fn select(guild: Option<u64>, channel: u64, message: Option<u64>) -> bool {
   if channel == 0 || guild == Some(0) || message == Some(0) {
      return false;
   }
   let places = PLACES.get_or_init(|| {
      let (send, receive) = mpsc::sync_channel::<Place>(QUEUED);
      std::thread::Builder::new()
         .name("sunbird-navigate".into())
         .spawn(move || {
            for (guild, channel, message) in receive {
               show(guild, channel, message);
            }
         })
         .map_err(|err| log::warn!("navigate: {err}"))
         .ok()
         .map(|_| send)
   });
   let Some(places) = places else {
      return false;
   };
   match places.try_send((guild, channel, message)) {
      Ok(()) => true,
      Err(TrySendError::Full(_)) => {
         log::warn!("navigate: {QUEUED} places already waiting");
         false
      },
      Err(TrySendError::Disconnected(_)) => false,
   }
}

#[cfg(target_os = "linux")]
fn show(guild: Option<u64>, channel: u64, message: Option<u64>) {
   let mut args = serde_json::json!({ "channel_id": channel.to_string() });
   if let Some(guild) = guild {
      args["guild_id"] = guild.to_string().into();
   }
   if let Err(err) = phoenix_runtime::discord::command("select_channel", &args.to_string()) {
      log::warn!("navigate: select_channel: {err}");
      return;
   }
   let Some(message) = message else {
      return;
   };
   args["message_id"] = message.to_string().into();
   if let Err(err) = phoenix_runtime::discord::command("jump_to_message", &args.to_string()) {
      log::warn!("navigate: jump_to_message: {err}");
   }
}

#[cfg(test)]
mod tests {
   use super::link;

   #[test]
   fn links_name_the_guild_or_dms_and_the_message() {
      assert_eq!(link(Some(1), 2, None).as_deref(), Some("discord://-/channels/1/2"));
      assert_eq!(link(None, 2, Some(3)).as_deref(), Some("discord://-/channels/@me/2/3"));
      assert_eq!(link(Some(1), 2, Some(3)).as_deref(), Some("discord://-/channels/1/2/3"));
      assert_eq!(link(None, 0, None), None);
      assert_eq!(link(Some(0), 2, None), None);
      assert_eq!(link(None, 2, Some(0)), None);
   }
}
