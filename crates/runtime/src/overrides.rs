//! Overrides seen on this device only: messages and people hidden, and other
//! names shown for people and channels. Nothing reaches Discord.
//!
//! Each holds while its [`Holding`] lives. It rewrites the gateway events and
//! message history Phoenix takes in from then on, and feeds Phoenix updates for
//! what its cache already shows. Dropping it feeds back what was there.

use std::sync::{
   PoisonError,
   RwLock,
   atomic::{
      AtomicU64,
      Ordering,
   },
};

use serde_json::{
   Value,
   json,
};

use crate::gateway::{
   self,
   Owner,
};

/// Overrides over every plugin.
const MAX_OVERRIDES: usize = 4096;
/// Cached rows one override reads, fixes and keeps to put back.
const MAX_ROWS: usize = 1000;
/// Discord's own longest channel name.
const MAX_NAME: usize = 100;

/// The events overrides rewrite.
const EVENTS: [&str; 11] = [
   "MESSAGE_CREATE",
   "MESSAGE_UPDATE",
   "TYPING_START",
   "GUILD_CREATE",
   "GUILD_MEMBER_ADD",
   "GUILD_MEMBER_UPDATE",
   "GUILD_MEMBERS_CHUNK",
   "CHANNEL_CREATE",
   "CHANNEL_UPDATE",
   "THREAD_CREATE",
   "THREAD_UPDATE",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Override {
   /// Message `message` in `channel` is gone.
   HideMessage { channel: u64, message: u64 },
   /// Every message `user` sends is gone, and so is their typing.
   HideUser { user: u64 },
   /// `user` shows as `name`, in server `guild` or everywhere.
   Name {
      user:  u64,
      guild: Option<u64>,
      name:  String,
   },
   /// Channel or thread `channel` shows as `name`.
   ChannelName { channel: u64, name: String },
}

struct Active {
   id:       u64,
   override_: Override,
}

static ACTIVE: RwLock<Vec<Active>> = RwLock::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Keeps an override up while it lives.
pub struct Holding {
   id:      u64,
   /// Cached rows as they were, for Phoenix to take back.
   restore: Vec<(&'static str, String)>,
}

impl Drop for Holding {
   fn drop(&mut self) {
      let left = {
         let mut active = ACTIVE.write().unwrap_or_else(PoisonError::into_inner);
         active.retain(|active| active.id != self.id);
         // Under the lock, so an override put up meanwhile never finds the hooks off.
         if active.is_empty() {
            listen(false);
         }
         active.iter().map(|active| active.override_.clone()).collect::<Vec<_>>()
      };
      for (event, json) in self.restore.drain(..) {
         // What other overrides still change stays changed.
         match rewrite(&left, event, &json) {
            Verdict::Keep => feed(event, json),
            Verdict::Replace(json) => feed(event, json),
            Verdict::Drop => {},
         }
      }
   }
}

/// Puts `override_` up. Reads Phoenix's cache, so never call it from a UI
/// thread.
pub fn add(override_: &Override) -> Result<Holding, String> {
   if let Override::Name { name, .. } | Override::ChannelName { name, .. } = override_ {
      if name.trim().is_empty() {
         return Err("the name is empty".to_owned());
      }
      if name.chars().count() > MAX_NAME {
         return Err(format!("names are {MAX_NAME} characters at most"));
      }
   }
   let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
   {
      let mut active = ACTIVE.write().unwrap_or_else(PoisonError::into_inner);
      if active.len() >= MAX_OVERRIDES {
         return Err(format!("{MAX_OVERRIDES} overrides are up already"));
      }
      if active.is_empty() {
         listen(true);
      }
      active.push(Active {
         id,
         override_: override_.clone(),
      });
   }
   let mut holding = Holding {
      id,
      restore: Vec::new(),
   };
   for fix in fixes(override_, &Cache) {
      feed(fix.event, fix.json);
      if let Some(restore) = fix.restore {
         holding.restore.push(restore);
      }
   }
   Ok(holding)
}

fn listen(on: bool) {
   for event in EVENTS.iter().filter_map(|name| gateway::event(name)) {
      if on {
         gateway::install(event, Owner::Local);
      } else {
         gateway::uninstall(event, Owner::Local);
      }
   }
}

fn feed(event: &str, json: String) {
   if let Some(event) = gateway::event(event) {
      gateway::enqueue(event, json);
   }
}

/// What overrides make of an event or a response.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
   Keep,
   Drop,
   Replace(String),
}

fn snapshot() -> Vec<Override> {
   ACTIVE
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .map(|active| active.override_.clone())
      .collect()
}

/// Gateway event `name` as the overrides up now have it.
#[must_use]
pub fn event(name: &str, json: &str) -> Verdict {
   let overrides = snapshot();
   if overrides.is_empty() {
      return Verdict::Keep;
   }
   rewrite(&overrides, name, json)
}

/// Whether the response to `method path` has to pass [`response`].
#[must_use]
pub fn wants(method: &str, path: &str) -> bool {
   method == "GET"
      && is_message_list(path)
      && !ACTIVE.read().unwrap_or_else(PoisonError::into_inner).is_empty()
}

/// The body Discord's response to `method path` delivers with the overrides up
/// now, for the message lists history loads from.
#[must_use]
pub fn response(method: &str, path: &str, body: Vec<u8>) -> Vec<u8> {
   if method != "GET" || !is_message_list(path) {
      return body;
   }
   let overrides = snapshot();
   if overrides.is_empty() {
      return body;
   }
   let Ok(mut list) = serde_json::from_slice::<Value>(&body) else {
      return body;
   };
   if list_messages(&overrides, &mut list) {
      serde_json::to_vec(&list).unwrap_or(body)
   } else {
      body
   }
}

/// Whether a response to `path` holds messages: history, pins and replies.
#[must_use]
pub fn is_message_list(path: &str) -> bool {
   let path = path.split('?').next().unwrap_or(path);
   let mut parts = path.trim_start_matches('/').split('/');
   let (Some("channels"), Some(channel)) = (parts.next(), parts.next()) else {
      return false;
   };
   channel.bytes().all(|byte| byte.is_ascii_digit())
      && matches!(
         (parts.next(), parts.next(), parts.next()),
         (Some("messages"), None | Some("pins"), None) | (Some("pins"), None, None)
      )
}

/// Drops hidden messages from a list, as an array or `{ items: [{ message }] }`
/// for pins, and renames the rest. Whether it changed anything.
fn list_messages(overrides: &[Override], list: &mut Value) -> bool {
   let mut changed = false;
   if let Some(messages) = list.as_array_mut() {
      let before = messages.len();
      messages.retain_mut(|message| {
         match message_change(overrides, message) {
            Change::Drop => false,
            Change::Changed => {
               changed = true;
               true
            },
            Change::Same => true,
         }
      });
      changed |= messages.len() != before;
   } else if let Some(items) = list.get_mut("items").and_then(Value::as_array_mut) {
      let before = items.len();
      items.retain_mut(|item| {
         let Some(message) = item.get_mut("message") else {
            return true;
         };
         match message_change(overrides, message) {
            Change::Drop => false,
            Change::Changed => {
               changed = true;
               true
            },
            Change::Same => true,
         }
      });
      changed |= items.len() != before;
   }
   changed
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
   Same,
   Changed,
   Drop,
}

impl Change {
   const fn and(self, other: bool) -> Self {
      match self {
         Self::Same if other => Self::Changed,
         change => change,
      }
   }
}

fn rewrite(overrides: &[Override], name: &str, json: &str) -> Verdict {
   let Ok(mut value) = serde_json::from_str::<Value>(json) else {
      return Verdict::Keep;
   };
   let change = match name {
      "MESSAGE_CREATE" | "MESSAGE_UPDATE" => message_change(overrides, &mut value),
      "TYPING_START" => {
         if snowflake(&value["user_id"]).is_some_and(|user| hidden_user(overrides, user)) {
            Change::Drop
         } else {
            Change::Same
         }
      },
      "GUILD_MEMBER_ADD" | "GUILD_MEMBER_UPDATE" => {
         let guild = snowflake(&value["guild_id"]);
         Change::Same.and(member(overrides, guild, &mut value))
      },
      "GUILD_MEMBERS_CHUNK" => {
         let guild = snowflake(&value["guild_id"]);
         let mut changed = false;
         for each in value["members"].as_array_mut().into_iter().flatten() {
            changed |= member(overrides, guild, each);
         }
         Change::Same.and(changed)
      },
      "GUILD_CREATE" => {
         let guild = snowflake(&value["id"]);
         let mut changed = false;
         for key in ["channels", "threads"] {
            for each in value[key].as_array_mut().into_iter().flatten() {
               changed |= channel(overrides, each);
            }
         }
         for each in value["members"].as_array_mut().into_iter().flatten() {
            changed |= member(overrides, guild, each);
         }
         Change::Same.and(changed)
      },
      "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => {
         Change::Same.and(channel(overrides, &mut value))
      },
      _ => Change::Same,
   };
   match change {
      Change::Same => Verdict::Keep,
      Change::Drop => Verdict::Drop,
      Change::Changed => Verdict::Replace(value.to_string()),
   }
}

/// A snowflake as Discord sends it, a string, or as a number.
fn snowflake(value: &Value) -> Option<u64> {
   match value {
      Value::String(text) => text.parse().ok(),
      other => other.as_u64(),
   }
}

fn hidden_user(overrides: &[Override], user: u64) -> bool {
   overrides.contains(&Override::HideUser { user })
}

/// The name `user` shows as in `guild`, the newest override first, and one
/// for that server before one for everywhere.
fn name_for(overrides: &[Override], user: u64, guild: Option<u64>) -> Option<&str> {
   let mut everywhere = None;
   for override_ in overrides.iter().rev() {
      if let Override::Name {
         user: named,
         guild: scope,
         name,
      } = override_
         && *named == user
      {
         match scope {
            Some(scope) if Some(*scope) == guild => return Some(name),
            None if everywhere.is_none() => everywhere = Some(name.as_str()),
            _ => {},
         }
      }
   }
   everywhere
}

fn message_change(overrides: &[Override], message: &mut Value) -> Change {
   let id = snowflake(&message["id"]);
   let channel = snowflake(&message["channel_id"]);
   let author = snowflake(&message["author"]["id"]);
   let hidden = overrides.iter().any(|override_| {
      match override_ {
         Override::HideMessage {
            channel: hidden_channel,
            message: hidden,
         } => Some(*hidden) == id && Some(*hidden_channel) == channel,
         Override::HideUser { user } => Some(*user) == author,
         _ => false,
      }
   });
   if hidden {
      return Change::Drop;
   }
   let guild = snowflake(&message["guild_id"]);
   let mut changed = author_name(overrides, guild, message);
   // A reply shows who it answers.
   if let Some(replied) = message.get_mut("referenced_message").filter(|value| value.is_object()) {
      changed |= author_name(overrides, guild, replied);
   }
   Change::Same.and(changed)
}

/// Renames a message's author, and their server profile when it carries one.
fn author_name(overrides: &[Override], guild: Option<u64>, message: &mut Value) -> bool {
   let Some(name) = snowflake(&message["author"]["id"])
      .and_then(|author| name_for(overrides, author, guild))
      .map(str::to_owned)
   else {
      return false;
   };
   let mut changed = set(&mut message["author"], "global_name", &name);
   if let Some(member) = message.get_mut("member").filter(|value| value.is_object()) {
      changed |= set(member, "nick", &name);
   }
   changed
}

/// A server member's nickname. Members carry `user.id`, or `user_id` as
/// Phoenix caches them.
fn member(overrides: &[Override], guild: Option<u64>, member: &mut Value) -> bool {
   let Some(user) = snowflake(&member["user"]["id"]).or_else(|| snowflake(&member["user_id"]))
   else {
      return false;
   };
   name_for(overrides, user, guild).map(str::to_owned).is_some_and(|name| set(member, "nick", &name))
}

fn channel(overrides: &[Override], channel: &mut Value) -> bool {
   let Some(id) = snowflake(&channel["id"]) else {
      return false;
   };
   let name = overrides.iter().rev().find_map(|override_| {
      match override_ {
         Override::ChannelName { channel, name } if *channel == id => Some(name.clone()),
         _ => None,
      }
   });
   name.is_some_and(|name| set(channel, "name", &name))
}

fn set(object: &mut Value, key: &str, text: &str) -> bool {
   let Some(object) = object.as_object_mut() else {
      return false;
   };
   if object.get(key).and_then(Value::as_str) == Some(text) {
      return false;
   }
   object.insert(key.to_owned(), Value::String(text.to_owned()));
   true
}

/// Phoenix's cache, a table of `k` and JSON `v` rows per kind.
trait Rows {
   /// The `v` of rows in `table` whose `k` is `key` or, with `%`, like it.
   fn like(&self, table: &str, key: &str) -> Vec<(String, Value)>;
   /// The messages `user` wrote.
   fn by_author(&self, user: u64) -> Vec<(String, Value)>;
}

struct Cache;

impl Cache {
   fn query(sql: &str, args: &[String]) -> Vec<(String, Value)> {
      let Some(files) = crate::state().map(crate::State::files_dir) else {
         return Vec::new();
      };
      let Ok(rows) = crate::store::database(&files)
         .and_then(|database| crate::store::query(&database, sql, args))
      else {
         return Vec::new();
      };
      rows
         .rows
         .iter()
         .filter_map(|row| {
            let [key, value] = row.as_slice() else {
               return None;
            };
            Some((key.text()?.to_owned(), serde_json::from_str(value.text()?).ok()?))
         })
         .collect()
   }
}

impl Rows for Cache {
   fn like(&self, table: &str, key: &str) -> Vec<(String, Value)> {
      // The table names are this module's own, never a plugin's.
      Self::query(
         &format!("SELECT k, v FROM {table} WHERE k LIKE ? LIMIT {MAX_ROWS}"),
         &[key.to_owned()],
      )
   }

   fn by_author(&self, user: u64) -> Vec<(String, Value)> {
      Self::query(
         &format!(
            "SELECT k, v FROM messages WHERE json_extract(v, '$.author.id') = ? LIMIT {MAX_ROWS}"
         ),
         &[user.to_string()],
      )
   }
}

/// An event that changes what Phoenix shows, and the one that puts it back.
#[derive(Debug, PartialEq)]
struct Fix {
   event:   &'static str,
   json:    String,
   restore: Option<(&'static str, String)>,
}

/// `<guild or channel>:<id>`, as Phoenix keys rows, for any first part.
fn any_scope(id: u64) -> String {
   format!("%:{id:0>20}")
}

/// What Phoenix shows now that `override_` changes, from its cache.
fn fixes(override_: &Override, rows: &impl Rows) -> Vec<Fix> {
   let one = std::slice::from_ref(override_);
   match override_ {
      Override::HideMessage { channel, message } => {
         let cached = rows.like("messages", &format!("{channel:0>20}:{message:0>20}"));
         let guild = cached
            .first()
            .and_then(|(_, message)| snowflake(&message["guild_id"]));
         let mut deleted = json!({ "id": message.to_string(), "channel_id": channel.to_string() });
         if let Some(guild) = guild {
            deleted["guild_id"] = guild.to_string().into();
         }
         vec![Fix {
            event:   "MESSAGE_DELETE",
            json:    deleted.to_string(),
            restore: cached
               .into_iter()
               .next()
               .map(|(_, message)| ("MESSAGE_CREATE", message.to_string())),
         }]
      },
      Override::HideUser { user } => {
         rows
            .by_author(*user)
            .into_iter()
            .map(|(_, message)| {
               let mut deleted = json!({ "id": message["id"], "channel_id": message["channel_id"] });
               if !message["guild_id"].is_null() {
                  deleted["guild_id"] = message["guild_id"].clone();
               }
               Fix {
                  event:   "MESSAGE_DELETE",
                  json:    deleted.to_string(),
                  restore: Some(("MESSAGE_CREATE", message.to_string())),
               }
            })
            .collect()
      },
      Override::Name { user, guild, .. } => {
         let messages = rows.by_author(*user).into_iter().filter_map(|(_, original)| {
            let mut renamed = original.clone();
            (message_change(one, &mut renamed) == Change::Changed).then(|| {
               Fix {
                  event:   "MESSAGE_UPDATE",
                  json:    renamed.to_string(),
                  restore: Some(("MESSAGE_UPDATE", original.to_string())),
               }
            })
         });
         let scope = guild.map_or_else(|| any_scope(*user), |guild| {
            format!("{guild:0>20}:{user:0>20}")
         });
         let profile = rows.like("users", &format!("{user:0>20}")).into_iter().next();
         let members = rows.like("members", &scope).into_iter().filter_map(|(key, cached)| {
            let guild = key.split_once(':')?.0.parse::<u64>().ok()?;
            // Phoenix caches a member without its user, which an update carries.
            let mut original = cached;
            original["guild_id"] = guild.to_string().into();
            if original["user"].is_null() {
               original["user"] = profile
                  .as_ref()
                  .map_or_else(|| json!({ "id": user.to_string() }), |(_, user)| user.clone());
            }
            let mut renamed = original.clone();
            member(one, Some(guild), &mut renamed).then(|| {
               Fix {
                  event:   "GUILD_MEMBER_UPDATE",
                  json:    renamed.to_string(),
                  restore: Some(("GUILD_MEMBER_UPDATE", original.to_string())),
               }
            })
         });
         messages.chain(members).take(MAX_ROWS).collect()
      },
      Override::ChannelName { channel: id, .. } => {
         rows
            .like("channels", &any_scope(*id))
            .into_iter()
            .take(1)
            .filter_map(|(_, original)| {
               let mut renamed = original.clone();
               channel(one, &mut renamed).then(|| {
                  Fix {
                     event:   "CHANNEL_UPDATE",
                     json:    renamed.to_string(),
                     restore: Some(("CHANNEL_UPDATE", original.to_string())),
                  }
               })
            })
            .collect()
      },
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   fn hide_user(user: u64) -> Override {
      Override::HideUser { user }
   }

   fn name(user: u64, guild: Option<u64>, name: &str) -> Override {
      Override::Name {
         user,
         guild,
         name: name.to_owned(),
      }
   }

   fn message(id: u64, author: u64) -> Value {
      json!({
         "id": id.to_string(),
         "channel_id": "10",
         "guild_id": "20",
         "content": "hi",
         "author": { "id": author.to_string(), "username": "real", "global_name": "Real" },
         "member": { "nick": null, "roles": [] },
      })
   }

   fn replaced(verdict: Verdict) -> Value {
      let Verdict::Replace(json) = verdict else {
         panic!("expected a replacement, got {verdict:?}");
      };
      serde_json::from_str(&json).unwrap()
   }

   #[test]
   fn a_hidden_message_or_author_drops_the_event() {
      let json = message(1, 7).to_string();
      let hidden = Override::HideMessage {
         channel: 10,
         message: 1,
      };
      assert_eq!(rewrite(&[hidden], "MESSAGE_CREATE", &json), Verdict::Drop);
      assert_eq!(rewrite(&[hide_user(7)], "MESSAGE_UPDATE", &json), Verdict::Drop);
      assert_eq!(rewrite(&[hide_user(8)], "MESSAGE_CREATE", &json), Verdict::Keep);
      let elsewhere = Override::HideMessage {
         channel: 11,
         message: 1,
      };
      assert_eq!(rewrite(&[elsewhere], "MESSAGE_CREATE", &json), Verdict::Keep);
   }

   #[test]
   fn a_hidden_user_stops_typing() {
      let typing = json!({ "user_id": "7", "channel_id": "10" }).to_string();
      assert_eq!(rewrite(&[hide_user(7)], "TYPING_START", &typing), Verdict::Drop);
   }

   #[test]
   fn a_name_shows_on_the_author_their_profile_and_replies() {
      let mut sent = message(1, 7);
      sent["referenced_message"] = message(2, 7);
      let renamed = replaced(rewrite(&[name(7, None, "Pal")], "MESSAGE_CREATE", &sent.to_string()));
      assert_eq!(renamed["author"]["global_name"], "Pal");
      assert_eq!(renamed["member"]["nick"], "Pal");
      assert_eq!(renamed["referenced_message"]["author"]["global_name"], "Pal");
      assert_eq!(renamed["content"], "hi");
   }

   #[test]
   fn a_server_name_wins_there_and_stays_there() {
      let both = [name(7, Some(20), "Here"), name(7, None, "Everywhere")];
      let json = message(1, 7).to_string();
      assert_eq!(replaced(rewrite(&both, "MESSAGE_CREATE", &json))["author"]["global_name"], "Here");
      let mut other = message(1, 7);
      other["guild_id"] = "21".into();
      let shown = replaced(rewrite(&both, "MESSAGE_CREATE", &other.to_string()));
      assert_eq!(shown["author"]["global_name"], "Everywhere");
      let only_here = [name(7, Some(20), "Here")];
      assert_eq!(rewrite(&only_here, "MESSAGE_CREATE", &other.to_string()), Verdict::Keep);
   }

   #[test]
   fn the_newest_name_wins() {
      let names = [name(7, None, "Old"), name(7, None, "New")];
      let shown = replaced(rewrite(&names, "MESSAGE_CREATE", &message(1, 7).to_string()));
      assert_eq!(shown["author"]["global_name"], "New");
   }

   #[test]
   fn a_name_already_shown_changes_nothing() {
      let mut sent = message(1, 7);
      sent["author"]["global_name"] = "Pal".into();
      sent["member"]["nick"] = "Pal".into();
      let names = [name(7, None, "Pal")];
      assert_eq!(rewrite(&names, "MESSAGE_CREATE", &sent.to_string()), Verdict::Keep);
   }

   #[test]
   fn members_get_the_nickname_in_every_event_that_carries_them() {
      let names = [name(7, Some(20), "Pal")];
      let update = json!({ "guild_id": "20", "user": { "id": "7" }, "nick": null });
      let shown = replaced(rewrite(&names, "GUILD_MEMBER_UPDATE", &update.to_string()));
      assert_eq!(shown["nick"], "Pal");
      let chunk = json!({ "guild_id": "20", "members": [{ "user": { "id": "7" } }, { "user": { "id": "8" } }] });
      let shown = replaced(rewrite(&names, "GUILD_MEMBERS_CHUNK", &chunk.to_string()));
      assert_eq!(shown["members"][0]["nick"], "Pal");
      assert!(shown["members"][1].get("nick").is_none());
      let guild = json!({ "id": "20", "members": [{ "user_id": "7" }], "channels": [] });
      let shown = replaced(rewrite(&names, "GUILD_CREATE", &guild.to_string()));
      assert_eq!(shown["members"][0]["nick"], "Pal");
   }

   #[test]
   fn channels_and_threads_get_their_name() {
      let renamed = [Override::ChannelName {
         channel: 30,
         name:    "clean".to_owned(),
      }];
      let update = json!({ "id": "30", "name": "🔥・chat" });
      assert_eq!(replaced(rewrite(&renamed, "THREAD_UPDATE", &update.to_string()))["name"], "clean");
      let guild = json!({ "id": "20", "channels": [{ "id": "30", "name": "x" }], "threads": [] });
      assert_eq!(
         replaced(rewrite(&renamed, "GUILD_CREATE", &guild.to_string()))["channels"][0]["name"],
         "clean"
      );
   }

   #[test]
   fn history_and_pins_lose_hidden_messages_and_show_names() {
      let overrides = [hide_user(8), name(7, None, "Pal")];
      let mut list = json!([message(1, 7), message(2, 8)]);
      assert!(list_messages(&overrides, &mut list));
      assert_eq!(list.as_array().unwrap().len(), 1);
      assert_eq!(list[0]["author"]["global_name"], "Pal");
      let mut pins = json!({ "items": [{ "message": message(2, 8) }], "has_more": false });
      assert!(list_messages(&overrides, &mut pins));
      assert_eq!(pins["items"], json!([]));
      let mut untouched = json!([message(3, 9)]);
      assert!(!list_messages(&overrides, &mut untouched));
   }

   #[test]
   fn only_message_lists_are_read() {
      assert!(is_message_list("/channels/10/messages?limit=50&before=4"));
      assert!(is_message_list("/channels/10/messages/pins"));
      assert!(is_message_list("/channels/10/pins"));
      assert!(!is_message_list("/channels/10/messages/11"));
      assert!(!is_message_list("/channels/10/messages/11/reactions"));
      assert!(!is_message_list("/channels/abc/messages"));
      assert!(!is_message_list("/guilds/10/messages"));
   }

   struct Fake {
      messages: Vec<Value>,
      members:  Vec<(String, Value)>,
      channels: Vec<(String, Value)>,
      users:    Vec<(String, Value)>,
   }

   impl Rows for Fake {
      fn like(&self, table: &str, key: &str) -> Vec<(String, Value)> {
         let matches = |row: &&(String, Value)| {
            key.strip_prefix('%')
               .map_or(row.0 == key, |tail| row.0.ends_with(tail))
         };
         let rows = match table {
            "members" => &self.members,
            "channels" => &self.channels,
            "users" => &self.users,
            "messages" => {
               return self
                  .messages
                  .iter()
                  .map(|message| {
                     let key = format!(
                        "{:0>20}:{:0>20}",
                        message["channel_id"].as_str().unwrap(),
                        message["id"].as_str().unwrap()
                     );
                     (key, message.clone())
                  })
                  .filter(|row| matches(&row))
                  .collect();
            },
            _ => return Vec::new(),
         };
         rows.iter().filter(matches).cloned().collect()
      }

      fn by_author(&self, user: u64) -> Vec<(String, Value)> {
         self
            .messages
            .iter()
            .filter(|message| snowflake(&message["author"]["id"]) == Some(user))
            .map(|message| (String::new(), message.clone()))
            .collect()
      }
   }

   fn cache() -> Fake {
      Fake {
         messages: vec![message(1, 7), message(2, 8)],
         members:  vec![
            ("00000000000000000020:00000000000000000007".to_owned(), json!({
               "user": null, "user_id": "7", "nick": null, "roles": [],
            })),
            ("00000000000000000021:00000000000000000007".to_owned(), json!({
               "user": null, "user_id": "7", "nick": null, "roles": [],
            })),
         ],
         channels: vec![("00000000000000000020:00000000000000000030".to_owned(), json!({
            "id": "30", "guild_id": "20", "name": "x",
         }))],
         users:    vec![("00000000000000000007".to_owned(), json!({
            "id": "7", "username": "real",
         }))],
      }
   }

   #[test]
   fn hiding_a_cached_message_deletes_it_and_keeps_it_to_put_back() {
      let hidden = Override::HideMessage {
         channel: 10,
         message: 1,
      };
      let fixes = fixes(&hidden, &cache());
      assert_eq!(fixes.len(), 1);
      assert_eq!(fixes[0].event, "MESSAGE_DELETE");
      let deleted: Value = serde_json::from_str(&fixes[0].json).unwrap();
      assert_eq!(deleted, json!({ "id": "1", "channel_id": "10", "guild_id": "20" }));
      let (event, original) = fixes[0].restore.as_ref().unwrap();
      assert_eq!(*event, "MESSAGE_CREATE");
      assert_eq!(serde_json::from_str::<Value>(original).unwrap(), message(1, 7));
   }

   #[test]
   fn hiding_an_uncached_message_still_deletes_it() {
      let hidden = Override::HideMessage {
         channel: 10,
         message: 99,
      };
      let fixes = fixes(&hidden, &cache());
      assert_eq!(fixes[0].restore, None);
      assert_eq!(serde_json::from_str::<Value>(&fixes[0].json).unwrap(), json!({
         "id": "99", "channel_id": "10",
      }));
   }

   #[test]
   fn hiding_a_user_deletes_their_cached_messages_only() {
      let fixes = fixes(&hide_user(8), &cache());
      assert_eq!(fixes.len(), 1);
      assert_eq!(serde_json::from_str::<Value>(&fixes[0].json).unwrap()["id"], "2");
   }

   #[test]
   fn a_name_updates_cached_messages_and_members_in_its_scope() {
      let everywhere = fixes(&name(7, None, "Pal"), &cache());
      let events = everywhere.iter().map(|fix| fix.event).collect::<Vec<_>>();
      assert_eq!(events, ["MESSAGE_UPDATE", "GUILD_MEMBER_UPDATE", "GUILD_MEMBER_UPDATE"]);
      let member: Value = serde_json::from_str(&everywhere[1].json).unwrap();
      assert_eq!(member["nick"], "Pal");
      assert_eq!(member["guild_id"], "20");
      assert_eq!(member["user"]["username"], "real");
      let (_, original) = everywhere[1].restore.as_ref().unwrap();
      assert_eq!(serde_json::from_str::<Value>(original).unwrap()["nick"], Value::Null);
      let here = fixes(&name(7, Some(21), "Pal"), &cache());
      let events = here.iter().map(|fix| fix.event).collect::<Vec<_>>();
      assert_eq!(events, ["GUILD_MEMBER_UPDATE"]);
   }

   #[test]
   fn a_channel_name_updates_the_cached_channel() {
      let renamed = Override::ChannelName {
         channel: 30,
         name:    "clean".to_owned(),
      };
      let fixes = fixes(&renamed, &cache());
      assert_eq!(fixes.len(), 1);
      assert_eq!(serde_json::from_str::<Value>(&fixes[0].json).unwrap()["name"], "clean");
      let (_, original) = fixes[0].restore.as_ref().unwrap();
      assert_eq!(serde_json::from_str::<Value>(original).unwrap()["name"], "x");
   }
}
