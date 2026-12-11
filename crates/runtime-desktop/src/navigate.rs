//! Shows a channel or a message in the running window, through Discord's own
//! `discord://` links: a second launch of Discord's executable with
//! `--url -- discord://...` hands the link to the running app and exits, and
//! the app opens it like a clicked message link. A direct message opens by
//! user id: Discord's own API through the runtime's session names its
//! channel, made when the account has none yet, and the channel is shown
//! like any other.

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

/// Opens the direct message with `user`, making the channel through
/// Discord's API when the account has none yet, then shows it. False when the
/// request failed or no link could be queued.
pub fn open_dm(user: u64) -> bool {
   let Some(channel) = dm_channel(user) else {
      return false;
   };
   link(None, channel, None).is_some_and(open)
}

/// The DM channel with `user`, from `POST /users/@me/channels`, which answers
/// the existing one instead of making a second. Blocks on Discord's transport.
fn dm_channel(user: u64) -> Option<u64> {
   if user == 0 {
      return None;
   }
   let answer = crate::discord::send(
      "POST",
      "/users/@me/channels",
      vec![("content-type".to_owned(), "application/json".to_owned())],
      dm_body(user).into_bytes(),
   )
   .map_err(|err| log::warn!("navigate: opening a DM: {err}"))
   .ok()?;
   if !(200..300).contains(&answer.status) {
      log::warn!("navigate: opening a DM: Discord answered {}", answer.status);
      return None;
   }
   dm_id(&answer.body)
}

/// `POST /users/@me/channels`' body opening the DM with `user`.
fn dm_body(user: u64) -> String {
   format!(r#"{{"recipients":["{user}"]}}"#)
}

/// The channel id in that request's answer.
fn dm_id(body: &[u8]) -> Option<u64> {
   #[derive(serde::Deserialize)]
   struct Opened {
      id: String,
   }

   serde_json::from_slice::<Opened>(body)
      .map_err(|err| log::warn!("navigate: opening a DM: {err}"))
      .ok()?
      .id
      .parse()
      .map_err(|err| log::warn!("navigate: opening a DM: channel id {err}"))
      .ok()
      .filter(|&channel| channel != 0)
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
   use super::{
      dm_body,
      dm_id,
      link,
   };

   #[test]
   fn links_name_the_guild_or_dms_and_the_message() {
      assert_eq!(link(Some(1), 2, None).as_deref(), Some("discord://-/channels/1/2"));
      assert_eq!(link(None, 2, Some(3)).as_deref(), Some("discord://-/channels/@me/2/3"));
      assert_eq!(link(Some(1), 2, Some(3)).as_deref(), Some("discord://-/channels/1/2/3"));
      assert_eq!(link(None, 0, None), None);
      assert_eq!(link(Some(0), 2, None), None);
      assert_eq!(link(None, 2, Some(0)), None);
   }

   #[test]
   fn a_dm_request_names_the_user_and_its_answer_the_channel() {
      assert_eq!(dm_body(1), r#"{"recipients":["1"]}"#);
      assert_eq!(dm_id(br#"{"id":"42","type":1}"#), Some(42));
      assert_eq!(dm_id(br#"{"id":"0"}"#), None);
      assert_eq!(dm_id(br#"{"id":42}"#), None);
      assert_eq!(dm_id(b"not json"), None);
   }
}
