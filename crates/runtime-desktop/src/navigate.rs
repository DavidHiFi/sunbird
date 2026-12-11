//! Shows a channel or a message in the running window, through Discord's own
//! `discord://` links: a second launch of Discord's executable with
//! `--url -- discord://...` hands the link to the running app and exits, and
//! the app opens it like a clicked message link.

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
