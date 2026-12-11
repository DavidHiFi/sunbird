use std::{
   cell::RefCell,
   cmp::Reverse,
   collections::{
      HashMap,
      VecDeque,
   },
};

use sunbird::plugin::{
   entities::Message,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::defer,
   log::{
      Level,
      write,
   },
   stores::{
      Cell,
      find_message,
      sql,
   },
   ui::{
      Decorator,
      Rendered,
      decorate,
   },
};
use sunbird_sdk::Decoration;

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "colorChatMessages",
      title = "Color chat messages",
      description = "Mixes the author's top role color into the text of their messages",
      default = true
   )]
   color_chat_messages: bool,
   #[setting(
      key = "messageSaturation",
      title = "Message color strength",
      description = "How much of the role color the text takes, from 0 to 100",
      default = 30.0
   )]
   message_saturation:  f64,
}

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Text,
   MemberUpdate,
   MembersChunk,
   RoleUpdate,
   RoleDelete,
}

/// A role, as far as name colors go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Role {
   id:       u64,
   position: i64,
   /// `0xRRGGBB`, 0 for none.
   color:    u32,
}

/// The color Discord draws a name in: that of the highest role in `held` with
/// one. Of two at one position, the older role (lower id) ranks higher.
fn top_color(roles: &[Role], held: &[u64]) -> Option<u32> {
   roles
      .iter()
      .filter(|role| role.color != 0 && held.contains(&role.id))
      .max_by_key(|role| (role.position, Reverse(role.id)))
      .map(|role| role.color)
}

/// The alpha that mixes `percent` of a color into the text, none at 0.
fn share(percent: f64) -> Option<u32> {
   #[expect(
      clippy::cast_possible_truncation,
      clippy::cast_sign_loss,
      reason = "clamped to 0..=255 first, and NaN casts to 0"
   )]
   let share = (percent.clamp(0.0, 100.0) * 2.55).round() as u32;
   (share > 0).then_some(share)
}

#[derive(sunbird_sdk::FromJson)]
struct RoleColors {
   primary_color: Option<u32>,
}

#[derive(sunbird_sdk::FromJson)]
struct RoleJson {
   id:       u64,
   #[json(default)]
   position: i64,
   color:    Option<u32>,
   colors:   Option<RoleColors>,
}

impl From<RoleJson> for Role {
   fn from(role: RoleJson) -> Self {
      let color = role
         .colors
         .and_then(|colors| colors.primary_color)
         .or(role.color)
         .unwrap_or(0);
      Self {
         id:       role.id,
         position: role.position,
         color:    color & 0x00FF_FFFF,
      }
   }
}

/// A guild's row in the client's cache.
#[derive(sunbird_sdk::FromJson)]
struct Guild {
   #[json(default)]
   roles: Vec<RoleJson>,
}

/// `GUILD_ROLE_CREATE`, `GUILD_ROLE_UPDATE` or `GUILD_ROLE_DELETE`.
#[derive(sunbird_sdk::FromJson)]
struct RoleEvent {
   guild_id: u64,
   role:     Option<RoleJson>,
   role_id:  Option<u64>,
}

#[derive(sunbird_sdk::FromJson)]
struct User {
   id: Option<u64>,
}

/// A member's row in the cache, a message's `member`, or one a member event
/// carries.
#[derive(sunbird_sdk::FromJson)]
struct Member {
   guild_id: Option<u64>,
   user:     Option<User>,
   user_id:  Option<u64>,
   roles:    Option<Vec<u64>>,
}

impl Member {
   fn user(&self) -> Option<u64> {
      self.user_id.or_else(|| self.user.as_ref()?.id)
   }
}

/// `GUILD_MEMBERS_CHUNK`: members Discord fetched, like the authors of the
/// messages it draws, whose rows the cache may never get.
#[derive(sunbird_sdk::FromJson)]
struct Chunk {
   guild_id: u64,
   #[json(default)]
   members:  Vec<Member>,
}

/// The roles a message's author held when they sent it, where the message
/// carries them.
#[derive(sunbird_sdk::FromJson)]
struct Sent {
   member: Option<Member>,
}

/// Where a message was sent, as far as roles go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
   /// A DM or group DM, where nobody holds roles.
   Direct,
   Guild(u64),
}

/// Who wrote a message, and where.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Author {
   user:   u64,
   origin: Origin,
}

/// How much of a message's color is known.
enum Lookup {
   /// Its color, or that it has none.
   Known(Option<u32>),
   /// Waiting on data the client's cache has not given yet.
   Missing,
}

/// Message ids grow without limit over a session, so past this many the
/// oldest message looked up is forgotten, and read again if it draws again.
const AUTHORS: usize = 2048;

/// Who wrote each message looked up.
#[derive(Default)]
struct Authors {
   of:    HashMap<u64, Author>,
   order: VecDeque<u64>,
}

impl Authors {
   fn get(&self, message: u64) -> Option<Author> {
      self.of.get(&message).copied()
   }

   fn insert(&mut self, message: u64, author: Author) {
      if self.of.insert(message, author).is_some() {
         return;
      }
      self.order.push_back(message);
      if self.order.len() > AUTHORS
         && let Some(oldest) = self.order.pop_front()
      {
         self.of.remove(&oldest);
      }
   }

   /// The messages `author` wrote.
   fn by(&self, author: Author) -> impl Iterator<Item = u64> + '_ {
      self
         .of
         .iter()
         .filter(move |(_, by)| **by == author)
         .map(|(&id, _)| id)
   }
}

/// What a role event does to its guild's roles.
enum RoleChange {
   Set(Role),
   Remove(u64),
}

#[derive(Default)]
struct State {
   /// Each guild's roles, read from the cache once and kept current by role
   /// events.
   roles:   HashMap<u64, Vec<Role>>,
   /// The roles each `(guild, user)` holds, for authors of messages looked
   /// up.
   members: HashMap<(u64, u64), Vec<u64>>,
   /// Where each channel is, for messages that do not name their guild.
   origins: HashMap<u64, Origin>,
   authors: Authors,
   /// The alpha the role color mixes in with, none while it mixes in nothing.
   share:   Option<u32>,
   text:    Option<Decorator>,
   hooks:   Vec<Subscription>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

impl State {
   fn lookup(&self, message: u64) -> Lookup {
      let Some(Author { user, origin }) = self.authors.get(message) else {
         return Lookup::Missing;
      };
      let Origin::Guild(guild) = origin else {
         return Lookup::Known(None);
      };
      match (self.roles.get(&guild), self.members.get(&(guild, user))) {
         (Some(roles), Some(held)) => Lookup::Known(top_color(roles, held)),
         _ => Lookup::Missing,
      }
   }

   /// Draws while coloring is on, at the strength the settings ask for.
   fn apply(&mut self, options: &Options) {
      self.share = share(options.message_saturation);
      if !options.color_chat_messages {
         self.text = None;
      } else if let Some(text) = &self.text {
         text.invalidate(None);
      } else {
         match decorate(Hook::Text.into(), Decoration::MessageText.name(), 0) {
            Ok(text) => self.text = Some(text),
            Err(err) => write(Level::Warn, &format!("message colors are off: {err:?}")),
         }
      }
   }

   /// Notes the roles `user` holds in `guild`, redrawing their messages when
   /// they changed. Only authors of messages looked up are kept.
   fn hold(&mut self, guild: u64, user: u64, roles: Vec<u64>) {
      let author = Author {
         user,
         origin: Origin::Guild(guild),
      };
      let known = self.members.get(&(guild, user));
      if known == Some(&roles) || (known.is_none() && self.authors.by(author).next().is_none()) {
         return;
      }
      self.members.insert((guild, user), roles);
      if let Some(text) = &self.text {
         for id in self.authors.by(author) {
            text.invalidate(Some(id));
         }
      }
   }

   /// Applies `change` to `guild`'s roles once they were read, redrawing when
   /// a color or position moved.
   fn change_role(&mut self, guild: u64, change: RoleChange) {
      let Some(roles) = self.roles.get_mut(&guild) else {
         return;
      };
      let id = match change {
         RoleChange::Set(role) => role.id,
         RoleChange::Remove(id) => id,
      };
      let before = roles
         .iter()
         .position(|role| role.id == id)
         .map(|at| roles.swap_remove(at));
      let after = match change {
         RoleChange::Set(role) => {
            roles.push(role);
            Some(role)
         },
         RoleChange::Remove(_) => None,
      };
      if before != after
         && let Some(text) = &self.text
      {
         text.invalidate(None);
      }
   }
}

async fn first_text(query: &str, key: String) -> Option<String> {
   let rows = sql(query.to_owned(), vec![key]).await.ok()?;
   match rows.rows.into_iter().next()?.into_iter().next()? {
      Cell::Text(text) => Some(text),
      Cell::Blob(bytes) => String::from_utf8(bytes).ok(),
      _ => None,
   }
}

/// Where `channel` is, from the `<guild>:<channel>` key the cache keeps it
/// under, guild 0 for DMs. Keys are ids zero-padded to 20 digits.
async fn origin_of(channel: u64) -> Option<Origin> {
   if let Some(origin) = STATE.with_borrow(|state| state.origins.get(&channel).copied()) {
      return Some(origin);
   }
   let query = "SELECT k FROM channels WHERE k LIKE ? LIMIT 1";
   let key = first_text(query, format!("%:{channel:020}")).await?;
   let origin = match key.split_once(':')?.0.parse().ok()? {
      0 => Origin::Direct,
      guild => Origin::Guild(guild),
   };
   STATE.with_borrow_mut(|state| state.origins.insert(channel, origin));
   Some(origin)
}

/// Who wrote `message` and where: its guild, else its channel's.
async fn author_of(message: &Message) -> Option<Author> {
   let user = message.author()?.id()?;
   let origin = match message.guild() {
      Some(guild) => Origin::Guild(guild),
      None => origin_of(message.channel()?).await?,
   };
   Some(Author { user, origin })
}

/// Reads what message `id`'s color needs and the plugin lacks: who wrote it
/// and where, from the message as Discord drew it, then from the cache its
/// guild's roles and its author's, else the roles the message was sent with.
/// What is still missing is read again when the message draws again.
async fn look_up(id: u64) {
   let Some(message) = find_message(id).await else {
      return;
   };
   let Some(author) = author_of(&message).await else {
      return;
   };
   STATE.with_borrow_mut(|state| state.authors.insert(id, author));
   let Origin::Guild(guild) = author.origin else {
      return;
   };
   if !STATE.with_borrow(|state| state.roles.contains_key(&guild)) {
      let query = "SELECT CAST(v AS TEXT) FROM guilds WHERE k = ? LIMIT 1";
      if let Some(found) = first_text(query, format!("{guild:020}"))
         .await
         .and_then(|text| Guild::parse(&text))
      {
         let roles = found.roles.into_iter().map(Role::from).collect();
         STATE.with_borrow_mut(|state| {
            state.roles.entry(guild).or_insert(roles);
         });
      }
   }
   let user = author.user;
   if !STATE.with_borrow(|state| state.members.contains_key(&(guild, user))) {
      // The member row holds the roles now, the message's `member` those it
      // was sent with.
      let query = "SELECT CAST(v AS TEXT) FROM members WHERE k = ? LIMIT 1";
      let roles = first_text(query, format!("{guild:020}:{user:020}"))
         .await
         .and_then(|text| Member::parse(&text))
         .and_then(|member| member.roles)
         .or_else(|| Sent::from_json(message.json())?.member?.roles);
      if let Some(roles) = roles {
         STATE.with_borrow_mut(|state| {
            state.members.entry((guild, user)).or_insert(roles);
         });
      }
   }
}

struct RoleColorEverywhere;

#[sunbird_sdk::plugin(
   settings: Options,
   grants: [gateway],
   description: "Colors chat messages with the author's top role color",
   version: "0.1.0",
   author: "Bilgi, port of Vencord's RoleColorEverywhere by KingFish, lewisakura, AutumnVN, \
            Kyuuhachi and jamesbt365",
   platform: "desktop",
   tags: Hook,
)]
impl Plugin for RoleColorEverywhere {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      // They keep colors current as members and roles arrive or change, and
      // some builds lack them.
      let mut hooks = Vec::new();
      for (hook, event) in [
         (Hook::MemberUpdate, "GUILD_MEMBER_UPDATE"),
         (Hook::MembersChunk, "GUILD_MEMBERS_CHUNK"),
         (Hook::RoleUpdate, "GUILD_ROLE_CREATE"),
         (Hook::RoleUpdate, "GUILD_ROLE_UPDATE"),
         (Hook::RoleDelete, "GUILD_ROLE_DELETE"),
      ] {
         match subscribe(hook.into(), event, all) {
            Ok(subscription) => hooks.push(subscription),
            Err(err) => write(Level::Warn, &format!("{event} is not tracked: {err:?}")),
         }
      }
      let options = Options::load();
      STATE.with_borrow_mut(|state| {
         state.hooks = hooks;
         state.apply(&options);
      });
      Ok(())
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let json = payload.json();
      STATE.with_borrow_mut(|state| {
         match tag {
            Hook::MemberUpdate => {
               let Some(member) = Member::from_json(json) else {
                  return;
               };
               if let (Some(guild), Some(user), Some(roles)) =
                  (member.guild_id, member.user(), member.roles)
               {
                  state.hold(guild, user, roles);
               }
            },
            Hook::MembersChunk => {
               let Some(chunk) = Chunk::from_json(json) else {
                  return;
               };
               for member in chunk.members {
                  if let (Some(user), Some(roles)) = (member.user(), member.roles) {
                     state.hold(chunk.guild_id, user, roles);
                  }
               }
            },
            Hook::RoleUpdate | Hook::RoleDelete => {
               let Some(event) = RoleEvent::from_json(json) else {
                  return;
               };
               let change = if tag == Hook::RoleDelete {
                  event.role_id.map(RoleChange::Remove)
               } else {
                  event.role.map(|role| RoleChange::Set(role.into()))
               };
               if let Some(change) = change {
                  state.change_role(event.guild_id, change);
               }
            },
            Hook::Text => {},
         }
      });
   }

   fn render(_tag: Hook, id: u64) -> Option<Rendered> {
      STATE.with_borrow(|state| {
         let share = state.share?;
         match state.lookup(id) {
            Lookup::Known(color) => {
               color.map(|color| {
                  Rendered {
                     pieces: Vec::new(),
                     tint:   Some((share << 24) | color),
                  }
               })
            },
            // A failed lookup redraws nothing, so this asks once per draw.
            Lookup::Missing => {
               defer(Hook::Text.into(), id);
               None
            },
         }
      })
   }

   async fn deferred(_tag: Hook, id: u64) {
      look_up(id).await;
      STATE.with_borrow(|state| {
         if let Lookup::Known(Some(_)) = state.lookup(id)
            && let Some(text) = &state.text
         {
            text.invalidate(Some(id));
         }
      });
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      STATE.with_borrow_mut(|state| state.apply(&options));
   }
}
