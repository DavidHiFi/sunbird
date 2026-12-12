//! Links plugins open: a `discord.com/channels/...` link opens its channel in
//! Discord itself, and anything else goes to the OS.

use std::sync::{
   OnceLock,
   mpsc::{
      self,
      SyncSender,
   },
};

/// Hosts whose `/channels/...` links are Discord's own.
const HOSTS: [&str; 5] = [
   "discord.com",
   "www.discord.com",
   "ptb.discord.com",
   "canary.discord.com",
   "discordapp.com",
];

/// The channel a `https://discord.com/channels/<guild or @me>/<channel>`
/// link names, and its message when it names one.
fn channel_of(url: &str) -> Option<(u64, Option<u64>)> {
   let (scheme, rest) = url.split_once("://")?;
   if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
      return None;
   }
   let (host, path) = rest.split_once('/')?;
   if !HOSTS.iter().any(|known| host.eq_ignore_ascii_case(known)) {
      return None;
   }
   let path = path.split(['?', '#']).next()?.trim_end_matches('/');
   let mut parts = path.split('/');
   if parts.next()? != "channels" {
      return None;
   }
   let place = parts.next()?;
   if place != "@me" && place.parse::<u64>().is_err() {
      return None;
   }
   let channel = parts.next()?.parse::<u64>().ok().filter(|&id| id != 0)?;
   let message = match parts.next() {
      Some(message) => Some(message.parse::<u64>().ok().filter(|&id| id != 0)?),
      None => None,
   };
   if parts.next().is_some() {
      return None;
   }
   Some((channel, message))
}

/// How many channel links may wait for [`show`] at once.
const QUEUED: usize = 4;

/// A channel link to show: its channel, message and the link itself.
type Link = (u64, Option<u64>, String);

/// Where [`open`] queues channel links for their thread.
static LINKS: OnceLock<Option<SyncSender<Link>>> = OnceLock::new();

/// Opens `url`: a channel link in Discord with libdiscord's `select_channel`
/// (then `jump_to_message` for a message), else (or when that fails) through
/// the OS.
pub fn open(url: &str) -> Result<(), phoenix_ui_desktop::Error> {
   let Some((channel, message)) = channel_of(url) else {
      return phoenix_ui_desktop::open_url(url);
   };
   // One thread of its own, off the caller's: the commands may wait on
   // Discord, and plugins call this from threads Discord may itself wait on.
   let links = LINKS.get_or_init(|| {
      let (send, receive) = mpsc::sync_channel::<Link>(QUEUED);
      std::thread::Builder::new()
         .name("sunbird-open-link".to_owned())
         .spawn(move || {
            for (channel, message, url) in receive {
               show(channel, message, &url);
            }
         })
         .map_err(|err| log::warn!("links: {err}"))
         .ok()
         .map(|_| send)
   });
   let busy = || {
      phoenix_ui_desktop::Error::Platform {
         message: "too many channel links are already opening".to_owned(),
      }
   };
   let links = links.as_ref().ok_or_else(busy)?;
   links.try_send((channel, message, url.to_owned())).map_err(|_| busy())
}

fn show(channel: u64, message: Option<u64>, url: &str) {
   let mut args = serde_json::json!({ "channel_id": channel.to_string() });
   if let Err(err) = phoenix_runtime::discord::command("select_channel", &args.to_string()) {
      log::warn!("links: a channel link did not open in Discord ({err}); opening it outside");
      if let Err(err) = phoenix_ui_desktop::open_url(url) {
         log::warn!("links: {err}");
      }
      return;
   }
   let Some(message) = message else {
      return;
   };
   args["message_id"] = message.to_string().into();
   if let Err(err) = phoenix_runtime::discord::command("jump_to_message", &args.to_string()) {
      log::warn!("links: the link's message did not open in Discord ({err}); opening it outside");
      if let Err(err) = phoenix_ui_desktop::open_url(url) {
         log::warn!("links: {err}");
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn channel_links_name_their_channel() {
      assert_eq!(channel_of("https://discord.com/channels/1/2"), Some((2, None)));
      assert_eq!(channel_of("https://discord.com/channels/@me/3"), Some((3, None)));
      assert_eq!(channel_of("https://ptb.discord.com/channels/1/2/4"), Some((2, Some(4))));
      assert_eq!(channel_of("https://Canary.Discord.com/channels/1/2/"), Some((2, None)));
      assert_eq!(channel_of("https://discord.com/channels/1/2?x=1#y"), Some((2, None)));
      assert_eq!(channel_of("http://discordapp.com/channels/1/2"), Some((2, None)));
   }

   #[test]
   fn other_links_are_not_channel_links() {
      for url in [
         "https://discord.com/invite/abc",
         "https://discord.com/channels/1",
         "https://discord.com/channels/x/2",
         "https://discord.com/channels/1/2/3/4",
         "https://discord.com/channels/1/two",
         "https://discord.com/channels/1/0",
         "https://discord.com/channels/1/2/0",
         "https://evil.example/channels/1/2",
         "https://discord.com.evil.example/channels/1/2",
         "discord://discord.com/channels/1/2",
         "spotify:track:1",
      ] {
         assert_eq!(channel_of(url), None, "{url}");
      }
   }
}
