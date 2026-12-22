//! The `voice` import: the account's own voice connection through the
//! client's voice engine, and the level sampler behind `watch-levels`.
//!
//! Every call goes through libdiscord's named commands (see
//! [`crate::discord::command`]) on an I/O thread, never the UI thread. The
//! sampler is one background thread that lives while any `level-watch` does.

use std::{
   collections::BTreeMap,
   sync::{
      Arc,
      LazyLock,
      Mutex,
      Weak,
      atomic::{
         AtomicBool,
         AtomicU64,
         Ordering,
      },
   },
   thread::Thread,
   time::{
      Duration,
      Instant,
      SystemTime,
      UNIX_EPOCH,
   },
};

use serde_json::{
   Value as Json,
   json,
};
use wasmtime::component::{
   Accessor,
   HasSelf,
   Resource,
};

use crate::{
   discord::DiscordError,
   wasm::{
      Guest,
      Shared,
      bindings::sunbird::plugin::voice,
      imports::owner,
      lock,
      session::{
         Session,
         off_thread,
      },
   },
};

/// The highest local volume, in percent, the voice engine takes.
const VOLUME_MOST: u32 = 200;
/// The most level callbacks a second one watch may ask for.
const FPS_MOST: u32 = 30;
/// How often the sampler looks while the account is in no call.
const IDLE_TICK: Duration = Duration::from_secs(1);
/// How long a `voice_media_stats` read is reused. The voice engine refreshes
/// it about once a second, and one read is about 100 KB of JSON.
const STATS_FRESH: Duration = Duration::from_millis(1000);
/// The level that counts as silence.
const SILENT_DB: f32 = -100.0;
/// Stream audio has no speaking flag, so a level above this counts as one.
const STREAM_SPEAKING_DB: f32 = -60.0;
/// The most participants one level list carries, so a huge stage cannot
/// flood a plugin.
const LEVELS_MOST: usize = 200;

/// What went wrong talking to the voice engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
   Platform,
   NotConnected,
   BadArgument,
   Failed,
}

impl From<Fault> for voice::VoiceError {
   fn from(fault: Fault) -> Self {
      match fault {
         Fault::Platform => Self::NotOnThisPlatform,
         Fault::NotConnected => Self::NotConnected,
         Fault::BadArgument => Self::BadArgument,
         Fault::Failed => Self::Failed,
      }
   }
}

/// The voice engine's named commands, faked in tests.
trait Engine {
   fn call(&self, name: &str, args: Json) -> Result<Json, Fault>;
}

/// The real voice engine, through the client's command runner.
struct Phoenix<'a> {
   plugin: &'a str,
}

impl Engine for Phoenix<'_> {
   fn call(&self, name: &str, args: Json) -> Result<Json, Fault> {
      match crate::discord::command(name, &args.to_string()) {
         Ok(reply) => serde_json::from_str(&reply).map_err(|_| Fault::Failed),
         Err(err) => Err(fault(self.plugin, name, &err)),
      }
   }
}

fn fault(plugin: &str, name: &str, err: &DiscordError) -> Fault {
   match err {
      DiscordError::NotStarted
      | DiscordError::NoCommands
      | DiscordError::Unsupported
      | DiscordError::NoBridge
      | DiscordError::NoSession => Fault::Platform,
      other => {
         log::warn!("[{plugin}] voice {name}: {other}");
         Fault::Failed
      },
   }
}

/// A snowflake, which the engine writes as a string or a number.
fn snowflake(value: &Json) -> Option<u64> {
   match value {
      Json::String(text) => text.parse().ok(),
      Json::Number(number) => number.as_u64(),
      _ => None,
   }
}

fn flag(value: &Json, key: &str) -> bool {
   value.get(key).and_then(Json::as_bool).unwrap_or(false)
}

#[expect(
   clippy::cast_possible_truncation,
   reason = "levels and volumes are small, f32 is plenty"
)]
fn float(value: &Json) -> Option<f32> {
   value.as_f64().map(|number| number as f32)
}

/// The account's own voice connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
   clippy::struct_excessive_bools,
   reason = "the flags of the WIT record it fills"
)]
struct State {
   guild:      Option<u64>,
   channel:    Option<u64>,
   connected:  bool,
   self_mute:  bool,
   self_deaf:  bool,
   muted:      bool,
   self_video: bool,
   streaming:  bool,
   ping_ms:    Option<u32>,
}

/// `voice_state`'s reply.
fn parse_state(value: &Json) -> State {
   let channel = value.get("channel_id").and_then(snowflake);
   State {
      guild: value.get("guild_id").and_then(snowflake),
      channel,
      connected: flag(value, "connected") && channel.is_some(),
      self_mute: flag(value, "self_mute"),
      self_deaf: flag(value, "self_deaf"),
      muted: flag(value, "muted"),
      self_video: flag(value, "self_video"),
      streaming: flag(value, "streaming"),
      ping_ms: value
         .get("ping_ms")
         .and_then(Json::as_f64)
         .filter(|ping| ping.is_finite() && *ping >= 0.0)
         .map(|ping| {
            #[expect(
               clippy::cast_possible_truncation,
               clippy::cast_sign_loss,
               reason = "a ping is a small positive number of milliseconds"
            )]
            let ping = ping.min(f64::from(u32::MAX)) as u32;
            ping
         }),
   }
}

impl From<State> for voice::VoiceState {
   fn from(state: State) -> Self {
      Self {
         guild:      state.guild,
         channel:    state.channel,
         connected:  state.connected,
         self_mute:  state.self_mute,
         self_deaf:  state.self_deaf,
         muted:      state.muted,
         self_video: state.self_video,
         streaming:  state.streaming,
         ping_ms:    state.ping_ms,
      }
   }
}

/// Someone in a voice channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
   clippy::struct_excessive_bools,
   reason = "the flags of the WIT record it fills"
)]
struct Participant {
   user:      u64,
   speaking:  bool,
   muted:     bool,
   deafened:  bool,
   video:     bool,
   streaming: bool,
}

/// `voice_participants`'s reply, a list or an object holding one.
fn parse_participants(value: &Json) -> Vec<Participant> {
   let list = value
      .as_array()
      .or_else(|| value.get("participants").and_then(Json::as_array));
   list
      .into_iter()
      .flatten()
      .filter_map(|entry| {
         Some(Participant {
            user:      entry.get("user_id").and_then(snowflake)?,
            speaking:  flag(entry, "speaking"),
            muted:     flag(entry, "muted"),
            deafened:  flag(entry, "deafened"),
            video:     flag(entry, "video"),
            streaming: flag(entry, "streaming"),
         })
      })
      .take(LEVELS_MOST)
      .collect()
}

impl From<Participant> for voice::Participant {
   fn from(person: Participant) -> Self {
      Self {
         user:      person.user,
         speaking:  person.speaking,
         muted:     person.muted,
         deafened:  person.deafened,
         video:     person.video,
         streaming: person.streaming,
      }
   }
}

/// One level the media stats hold.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Heard {
   /// `None` for the account's own microphone or stream, which the stats
   /// don't name.
   user:     Option<u64>,
   db:       f32,
   stream:   bool,
   taken_ms: Option<u64>,
}

/// The user id in an `audio_recv` group's subtitle, `user <id> · SSRC <n>`.
fn subtitle_user(subtitle: &str) -> Option<u64> {
   let rest = subtitle.strip_prefix("user ")?;
   let digits = rest.split(|c: char| !c.is_ascii_digit()).next()?;
   digits.parse().ok()
}

/// The metric `key` in `group`, as a level.
fn metric(group: &Json, key: &str) -> Option<f32> {
   group
      .get("metrics")?
      .as_array()?
      .iter()
      .find(|metric| metric.get("key").and_then(Json::as_str) == Some(key))
      .and_then(|metric| metric.get("raw"))
      .and_then(float)
      .filter(|db| db.is_finite())
}

/// The streamer in a stream connection's context, `guild:<g>:<c>:<user>`.
fn streamer(context: &str) -> Option<u64> {
   context.rsplit(':').next()?.parse().ok()
}

/// Every level in `voice_media_stats`'s reply. `me` is the signed-in
/// account, whose own stream lists its viewers, which carry no audio.
fn parse_media(value: &Json, me: Option<u64>) -> Vec<Heard> {
   let mut heard = Vec::new();
   let connections = value.get("connections").and_then(Json::as_array);
   for connection in connections.into_iter().flatten() {
      let context = connection
         .get("context")
         .and_then(Json::as_str)
         .unwrap_or("");
      let stream = context != "voice";
      let own_stream = stream && streamer(context).is_some_and(|user| Some(user) == me);
      let taken_ms = connection.get("taken_at_ms").and_then(Json::as_u64);
      let sections = connection.get("sections").and_then(Json::as_array);
      for section in sections.into_iter().flatten() {
         let id = section.get("id").and_then(Json::as_str);
         let groups = section.get("groups").and_then(Json::as_array);
         for group in groups.into_iter().flatten() {
            let Some(key) = group.get("key").and_then(Json::as_str) else {
               continue;
            };
            match id {
               Some("audio_send") if key == "audio_send" && (!stream || own_stream) => {
                  if let Some(db) = metric(group, "audio_send.level") {
                     heard.push(Heard {
                        user: None,
                        db,
                        stream,
                        taken_ms,
                     });
                  }
               },
               Some("audio_recv") if !own_stream => {
                  let subtitle = group.get("subtitle").and_then(Json::as_str).unwrap_or("");
                  let user = subtitle_user(subtitle).or_else(|| streamer(context));
                  let level = metric(group, &format!("{key}.level"));
                  if let (Some(user), Some(db)) = (user, level) {
                     heard.push(Heard {
                        user: Some(user),
                        db,
                        stream,
                        taken_ms,
                     });
                  }
               },
               _ => {},
            }
         }
      }
   }
   heard
}

/// The own microphone's level from `voice_input_level`, `None` while the
/// level monitor is off.
fn parse_input(value: &Json) -> Option<(f32, bool)> {
   let db = value
      .get("db")
      .and_then(float)
      .filter(|db| db.is_finite())?;
   Some((db, flag(value, "speaking")))
}

/// One level for a plugin.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Level {
   user:     u64,
   db:       f32,
   speaking: bool,
   stream:   bool,
   mine:     bool,
   age_ms:   u32,
}

impl From<Level> for voice::Level {
   fn from(level: Level) -> Self {
      Self {
         user:        level.user,
         db:          level.db,
         right_db:    None,
         speaking:    level.speaking,
         from_stream: level.stream,
         mine:        level.mine,
         age_ms:      level.age_ms,
      }
   }
}

fn age(taken_ms: Option<u64>, now_ms: u64) -> u32 {
   taken_ms.map_or(0, |taken| {
      u32::try_from(now_ms.saturating_sub(taken)).unwrap_or(u32::MAX)
   })
}

/// Everyone's levels: each participant's voice, then stream audio when
/// `streams` is set. `input` is the own microphone's fresh level and
/// speaking flag, which beats the stats' once-a-second one.
fn build_levels(
   people: &[Participant],
   me: Option<u64>,
   input: Option<(f32, bool)>,
   heard: &[Heard],
   streams: bool,
   now_ms: u64,
) -> Vec<Level> {
   let spoken = |user: Option<u64>| heard.iter().find(|h| !h.stream && h.user == user);
   let mut levels = Vec::with_capacity(people.len());
   for person in people {
      let mine = Some(person.user) == me;
      let level = if let (true, Some((db, speaking))) = (mine, input) {
         Level {
            user: person.user,
            db,
            speaking: speaking || person.speaking,
            stream: false,
            mine,
            age_ms: 0,
         }
      } else {
         let found = spoken(if mine { None } else { Some(person.user) });
         Level {
            user: person.user,
            db: found.map_or(SILENT_DB, |h| h.db),
            speaking: person.speaking,
            stream: false,
            mine,
            age_ms: age(found.and_then(|h| h.taken_ms), now_ms),
         }
      };
      levels.push(level);
   }
   if streams {
      for h in heard.iter().filter(|h| h.stream) {
         let Some(user) = h.user.or(me) else {
            continue;
         };
         levels.push(Level {
            user,
            db: h.db,
            speaking: h.db > STREAM_SPEAKING_DB,
            stream: true,
            mine: h.user.is_none() || h.user == me,
            age_ms: age(h.taken_ms, now_ms),
         });
      }
   }
   levels.truncate(LEVELS_MOST);
   levels
}

fn now_ms() -> u64 {
   SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map_or(0, |since| {
         u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
      })
}

/// The signed-in account, from `get_state`.
fn me(engine: &impl Engine) -> Option<u64> {
   let state = engine.call("get_state", json!({})).ok()?;
   state.get("user")?.get("id").and_then(snowflake)
}

/// One sampler's state across ticks.
#[derive(Default)]
struct Sampler {
   /// Whether this sampler switched the level monitor on, so it switches it
   /// back off when the watches end.
   monitor_ours:  bool,
   monitor_tried: bool,
   connected:     bool,
   me:            Option<u64>,
   stats:         Option<(Instant, Vec<Heard>)>,
}

impl Sampler {
   /// One read of everyone's levels. `None` while the account is in no call,
   /// past the one empty list that says it left.
   fn step(
      &mut self,
      engine: &impl Engine,
      now: Instant,
      now_ms: u64,
      streams: bool,
   ) -> Option<Vec<Level>> {
      let state = engine
         .call("voice_state", json!({}))
         .map(|state| parse_state(&state));
      let Some(channel) = state
         .ok()
         .filter(|state| state.connected)
         .and_then(|s| s.channel)
      else {
         self.stats = None;
         return std::mem::take(&mut self.connected).then(Vec::new);
      };
      self.connected = true;
      if self.me.is_none() {
         self.me = me(engine);
      }
      let people = engine
         .call(
            "voice_participants",
            json!({ "channel_id": channel.to_string() }),
         )
         .map_or_default(|people| parse_participants(&people));
      let input = engine
         .call("voice_input_level", json!({}))
         .ok()
         .as_ref()
         .and_then(parse_input);
      if input.is_none() && !self.monitor_tried {
         self.monitor_tried = true;
         self.monitor_ours = engine
            .call("set_voice_level_monitor", json!({ "enabled": true }))
            .is_ok();
      }
      let refresh = self
         .stats
         .as_ref()
         .is_none_or(|(at, _)| now.saturating_duration_since(*at) >= STATS_FRESH);
      if refresh {
         let heard = engine
            .call("voice_media_stats", json!({}))
            .map_or_default(|stats| parse_media(&stats, self.me));
         self.stats = Some((now, heard));
      }
      let heard = self
         .stats
         .as_ref()
         .map_or(&[][..], |(_, heard)| heard.as_slice());
      Some(build_levels(
         &people, self.me, input, heard, streams, now_ms,
      ))
   }

   /// Puts the level monitor back as it was before this sampler.
   fn finish(&mut self, engine: &impl Engine) {
      if std::mem::take(&mut self.monitor_ours) {
         let _ = engine.call("set_voice_level_monitor", json!({ "enabled": false }));
      }
      self.monitor_tried = false;
   }
}

/// One live `watch-levels`.
struct Watch {
   id:      u64,
   session: Weak<Session>,
   tag:     u32,
   every:   Duration,
   streams: bool,
   due:     Instant,
   /// Set while a delivery waits in the plugin's queue, so a slow plugin
   /// skips frames instead of piling them up.
   busy:    Arc<AtomicBool>,
}

static WATCHES: Mutex<Vec<Watch>> = Mutex::new(Vec::new());
/// The sampler thread, while one runs.
static SAMPLER: Mutex<Option<Thread>> = Mutex::new(None);
static NEXT_WATCH: AtomicU64 = AtomicU64::new(1);

/// The host side of a `level-watch`, which stops its callbacks when dropped.
pub struct LevelWatch {
   id: u64,
}

impl Drop for LevelWatch {
   fn drop(&mut self) {
      lock(&WATCHES).retain(|watch| watch.id != self.id);
      if let Some(thread) = lock(&SAMPLER).as_ref() {
         thread.unpark();
      }
   }
}

/// The interval for `fps` callbacks a second.
fn every(fps: u32) -> Duration {
   Duration::from_millis(1000 / u64::from(fps.clamp(1, FPS_MOST)))
}

fn add_watch(watch: Watch) -> u64 {
   let id = watch.id;
   lock(&WATCHES).push(watch);
   let mut sampler = lock(&SAMPLER);
   match sampler.as_ref() {
      Some(thread) => thread.unpark(),
      None => {
         match std::thread::Builder::new()
            .name("sunbird-voice-levels".to_owned())
            .spawn(sample)
         {
            Ok(handle) => *sampler = Some(handle.thread().clone()),
            Err(err) => log::warn!("voice levels: no sampler thread: {err}"),
         }
      },
   }
   id
}

/// What one tick hands a watch.
struct Due {
   session: Arc<Session>,
   tag:     u32,
   streams: bool,
   busy:    Arc<AtomicBool>,
}

/// The sampler thread: reads levels at the fastest watch's rate and hands
/// each watch its share, until no watch is left.
fn sample() {
   let engine = Phoenix {
      plugin: "voice levels",
   };
   let mut sampler = Sampler::default();
   loop {
      let now = Instant::now();
      let (due, streams, wait) = {
         let mut watches = lock(&WATCHES);
         watches.retain(|watch| watch.session.strong_count() > 0);
         if watches.is_empty() {
            // Cleared under the watches lock, so `add_watch` either sees no
            // thread and starts one, or pushed before this check.
            *lock(&SAMPLER) = None;
            drop(watches);
            sampler.finish(&engine);
            return;
         }
         let streams = watches.iter().any(|watch| watch.streams);
         let wait = watches
            .iter()
            .map(|watch| watch.every)
            .min()
            .unwrap_or(IDLE_TICK);
         let due: Vec<Due> = watches
            .iter_mut()
            .filter(|watch| watch.due <= now)
            .filter_map(|watch| {
               watch.due = now + watch.every;
               Some(Due {
                  session: watch.session.upgrade()?,
                  tag:     watch.tag,
                  streams: watch.streams,
                  busy:    Arc::clone(&watch.busy),
               })
            })
            .collect();
         drop(watches);
         (due, streams, wait)
      };
      let levels = if due.is_empty() {
         None
      } else {
         sampler.step(&engine, now, now_ms(), streams)
      };
      let wait = match &levels {
         Some(levels) => {
            for target in due {
               deliver(target, levels);
            }
            wait
         },
         None if sampler.connected => wait,
         None => IDLE_TICK,
      };
      std::thread::park_timeout(wait);
   }
}

fn deliver(target: Due, levels: &[Level]) {
   if target.busy.swap(true, Ordering::AcqRel) {
      return;
   }
   let levels: Vec<voice::Level> = levels
      .iter()
      .filter(|level| target.streams || !level.stream)
      .map(|level| voice::Level::from(*level))
      .collect();
   let (tag, busy) = (target.tag, Busy(target.busy));
   target.session.run(Box::new(move |accessor, exports| {
      Box::pin(async move {
         let _busy = busy;
         match exports.voice.as_ref() {
            Some(handler) => handler.call_on_levels(accessor, tag, levels).await,
            None => Ok(()),
         }
      })
   }));
}

/// Frees a watch for its next delivery once the last one ran, or was
/// dropped unrun from a full queue or a closed store.
struct Busy(Arc<AtomicBool>);

impl Drop for Busy {
   fn drop(&mut self) {
      self.0.store(false, Ordering::Release);
   }
}

/// Who each plugin's `solo` muted, by plugin name, so `solo(none)` unmutes
/// exactly them.
static SOLOED: LazyLock<Mutex<BTreeMap<String, Vec<u64>>>> = LazyLock::new(Mutex::default);

/// What a `solo` changes: who to mute and who to unmute on this device.
#[derive(Debug, Default, PartialEq, Eq)]
struct SoloPlan {
   mute:   Vec<u64>,
   unmute: Vec<u64>,
}

/// The plan for soloing `keep` (or ending solo with `None`) among `people`.
/// `ours` are those this plugin solo muted before, and `muted` says whether
/// someone is muted on this device now. Nobody muted by hand is touched.
fn solo_plan(
   people: &[u64],
   me: Option<u64>,
   keep: Option<u64>,
   ours: &[u64],
   muted: impl Fn(u64) -> bool,
) -> SoloPlan {
   let Some(keep) = keep else {
      return SoloPlan {
         mute:   Vec::new(),
         unmute: ours.to_vec(),
      };
   };
   let unmute = ours.iter().copied().filter(|user| *user == keep).collect();
   let mute = people
      .iter()
      .copied()
      .filter(|user| *user != keep && Some(*user) != me && !ours.contains(user))
      .filter(|user| !muted(*user))
      .collect();
   SoloPlan { mute, unmute }
}

fn local_mute(engine: &impl Engine, user: u64) -> Result<bool, Fault> {
   let reply = engine.call("local_mute", json!({ "user_id": user.to_string() }))?;
   Ok(reply.as_bool().unwrap_or(false))
}

fn set_local_mute(engine: &impl Engine, user: u64, muted: bool) -> Result<(), Fault> {
   engine
      .call(
         "set_local_mute",
         json!({ "user_id": user.to_string(), "muted": muted }),
      )
      .map(drop)
}

fn current(engine: &impl Engine) -> Result<State, Fault> {
   let state = parse_state(&engine.call("voice_state", json!({}))?);
   if state.connected {
      Ok(state)
   } else {
      Err(Fault::NotConnected)
   }
}

/// Runs `solo` for `plugin`, keeping its record of who it muted.
fn solo(engine: &impl Engine, plugin: &str, keep: Option<u64>) -> Result<Vec<u64>, Fault> {
   let ours = lock(&SOLOED).get(plugin).cloned().unwrap_or_default();
   let people = if keep.is_some() {
      let channel = current(engine)?.channel.ok_or(Fault::NotConnected)?;
      let reply = engine.call(
         "voice_participants",
         json!({ "channel_id": channel.to_string() }),
      )?;
      parse_participants(&reply)
         .iter()
         .map(|person| person.user)
         .collect()
   } else {
      Vec::new()
   };
   let me = if keep.is_some() { me(engine) } else { None };
   let plan = solo_plan(&people, me, keep, &ours, |user| {
      local_mute(engine, user).unwrap_or(true)
   });
   let mut kept: Vec<u64> = ours
      .iter()
      .copied()
      .filter(|user| !plan.unmute.contains(user))
      .collect();
   let mut changed = Vec::new();
   let mut failed = None;
   for user in &plan.unmute {
      match set_local_mute(engine, *user, false) {
         Ok(()) => changed.push(*user),
         Err(fault) => {
            kept.push(*user);
            failed = Some(fault);
         },
      }
   }
   for user in &plan.mute {
      match set_local_mute(engine, *user, true) {
         Ok(()) => {
            changed.push(*user);
            kept.push(*user);
         },
         Err(fault) => failed = Some(fault),
      }
   }
   {
      let mut soloed = lock(&SOLOED);
      if kept.is_empty() {
         soloed.remove(plugin);
      } else {
         soloed.insert(plugin.to_owned(), kept);
      }
   }
   match failed {
      Some(fault) if changed.is_empty() => Err(fault),
      _ => Ok(changed),
   }
}

/// A local volume in percent as the engine's number, or `BadArgument`.
const fn volume(percent: u32) -> Result<f32, Fault> {
   if percent > VOLUME_MOST {
      return Err(Fault::BadArgument);
   }
   #[expect(clippy::cast_precision_loss, reason = "at most 200")]
   let volume = percent as f32;
   Ok(volume)
}

/// The engine's local volume as percent.
fn percent(value: &Json) -> Result<u32, Fault> {
   let volume = value
      .as_f64()
      .filter(|volume| volume.is_finite())
      .ok_or(Fault::Failed)?;
   #[expect(
      clippy::cast_possible_truncation,
      clippy::cast_sign_loss,
      reason = "clamped to 0..=200 first"
   )]
   let percent = volume.round().clamp(0.0, f64::from(VOLUME_MOST)) as u32;
   Ok(percent)
}

/// Runs `work` against the real engine on an I/O thread.
async fn engine<R: Send + 'static>(
   plugin: Arc<Shared>,
   work: impl FnOnce(&Phoenix<'_>, &str) -> Result<R, Fault> + Send + 'static,
) -> Result<R, voice::VoiceError> {
   let name = plugin.name.clone();
   off_thread(&plugin, move || work(&Phoenix { plugin: &name }, &name))
      .await
      .unwrap_or(Err(Fault::Failed))
      .map_err(voice::VoiceError::from)
}

fn command(engine: &impl Engine, name: &str, args: Json) -> Result<(), Fault> {
   engine.call(name, args).map(drop)
}

/// How long `resend-state` keeps a flag flipped before putting it back.
const RESEND_PAUSE: Duration = Duration::from_millis(150);
/// How many voice state updates the gateway rewrites to the real state for one resend: the flip
/// and the flip back.
const RESEND_FRAMES: u8 = 2;
/// How long the gateway keeps rewriting them, in case the client sends fewer.
const RESEND_WINDOW: Duration = Duration::from_secs(2);

/// The flag `resend-state` flips for a moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flip {
   Mute,
   Deaf,
}

/// Which flag to flip so the client sends the voice state again: mute when unmuted, deafen when
/// muted. Deafened refuses, as the way back would unmute the microphone.
const fn resend_plan(state: &State) -> Result<Flip, Fault> {
   if state.self_deaf {
      Err(Fault::Failed)
   } else if state.self_mute {
      Ok(Flip::Deaf)
   } else {
      Ok(Flip::Mute)
   }
}

/// Runs `resend-state`. `hold` asks the gateway to send the real state in place of the flip
/// (channel, mute, deafen), `release` drops that when the flip never went through.
fn resend(
   engine: &impl Engine,
   pause: Duration,
   hold: impl FnOnce(u64, bool, bool),
   release: impl FnOnce(),
) -> Result<(), Fault> {
   let state = current(engine)?;
   let flip = resend_plan(&state)?;
   let channel = state.channel.ok_or(Fault::NotConnected)?;
   hold(channel, state.self_mute, state.self_deaf);
   let done = flip_and_back(engine, flip, pause, state.self_mute);
   if done.is_err() {
      release();
   }
   done
}

/// Flips `flip` on, waits `pause`, flips it off, then puts mute back to `muted` if the client
/// changed it on the way.
fn flip_and_back(engine: &impl Engine, flip: Flip, pause: Duration, muted: bool) -> Result<(), Fault> {
   let key = match flip {
      Flip::Mute => "mute",
      Flip::Deaf => "deaf",
   };
   command(engine, "set_self_mute_deaf", json!({ key: true }))?;
   std::thread::sleep(pause);
   let back = || command(engine, "set_self_mute_deaf", json!({ key: false }));
   back().or_else(|_| back())?;
   if current(engine)?.self_mute != muted {
      command(engine, "set_self_mute_deaf", json!({ "mute": muted }))?;
   }
   Ok(())
}

impl voice::Host for Guest {
   fn watch_levels(
      &mut self,
      tag: u32,
      fps: u32,
      streams: bool,
   ) -> wasmtime::Result<Result<Resource<LevelWatch>, voice::VoiceError>> {
      if fps == 0 {
         return Ok(Err(voice::VoiceError::BadArgument));
      }
      let id = add_watch(Watch {
         id: NEXT_WATCH.fetch_add(1, Ordering::Relaxed),
         session: self.session.clone(),
         tag,
         every: every(fps),
         streams,
         due: Instant::now(),
         busy: Arc::new(AtomicBool::new(false)),
      });
      Ok(Ok(self.table.push(LevelWatch { id })?))
   }
}

impl voice::HostLevelWatch for Guest {
   fn drop(&mut self, watch: Resource<LevelWatch>) -> wasmtime::Result<()> {
      self.table.delete(watch)?;
      Ok(())
   }
}

impl<T: Send> voice::HostWithStore<T> for HasSelf<Guest> {
   async fn state(accessor: &Accessor<T, Self>) -> Result<voice::VoiceState, voice::VoiceError> {
      engine(owner(accessor), |engine, _| {
         Ok(parse_state(&engine.call("voice_state", json!({}))?).into())
      })
      .await
   }

   async fn participants(
      accessor: &Accessor<T, Self>,
      channel: Option<u64>,
   ) -> Result<Vec<voice::Participant>, voice::VoiceError> {
      engine(owner(accessor), move |engine, _| {
         let channel = match channel {
            Some(channel) => channel,
            None => current(engine)?.channel.ok_or(Fault::NotConnected)?,
         };
         let reply = engine.call(
            "voice_participants",
            json!({ "channel_id": channel.to_string() }),
         )?;
         Ok(parse_participants(&reply)
            .into_iter()
            .map(Into::into)
            .collect())
      })
      .await
   }

   async fn local_volume(
      accessor: &Accessor<T, Self>,
      user: u64,
   ) -> Result<u32, voice::VoiceError> {
      engine(owner(accessor), move |engine, _| {
         percent(&engine.call("local_volume", json!({ "user_id": user.to_string() }))?)
      })
      .await
   }

   async fn set_local_volume(
      accessor: &Accessor<T, Self>,
      user: u64,
      percent: u32,
   ) -> Result<(), voice::VoiceError> {
      let volume = volume(percent).map_err(voice::VoiceError::from)?;
      engine(owner(accessor), move |engine, _| {
         command(
            engine,
            "set_local_volume",
            json!({ "user_id": user.to_string(), "volume": volume }),
         )
      })
      .await
   }

   async fn local_mute(accessor: &Accessor<T, Self>, user: u64) -> Result<bool, voice::VoiceError> {
      engine(owner(accessor), move |engine, _| local_mute(engine, user)).await
   }

   async fn set_local_mute(
      accessor: &Accessor<T, Self>,
      user: u64,
      muted: bool,
   ) -> Result<(), voice::VoiceError> {
      engine(owner(accessor), move |engine, _| {
         set_local_mute(engine, user, muted)
      })
      .await
   }

   async fn local_video_off(
      accessor: &Accessor<T, Self>,
      user: u64,
   ) -> Result<bool, voice::VoiceError> {
      engine(owner(accessor), move |engine, _| {
         let reply = engine.call(
            "local_video_disabled",
            json!({ "user_id": user.to_string() }),
         )?;
         Ok(reply.as_bool().unwrap_or(false))
      })
      .await
   }

   async fn set_local_video_off(
      accessor: &Accessor<T, Self>,
      user: u64,
      off: bool,
   ) -> Result<(), voice::VoiceError> {
      engine(owner(accessor), move |engine, _| {
         command(
            engine,
            "set_local_video_disabled",
            json!({ "user_id": user.to_string(), "disabled": off }),
         )
      })
      .await
   }

   async fn solo(
      accessor: &Accessor<T, Self>,
      user: Option<u64>,
   ) -> Result<Vec<u64>, voice::VoiceError> {
      engine(owner(accessor), move |engine, plugin| {
         solo(engine, plugin, user)
      })
      .await
   }

   async fn join(
      accessor: &Accessor<T, Self>,
      guild: Option<u64>,
      channel: u64,
   ) -> Result<(), voice::VoiceError> {
      engine(owner(accessor), move |engine, _| {
         command(engine, "join_voice", join_args(guild, channel))
      })
      .await
   }

   async fn leave(accessor: &Accessor<T, Self>) -> Result<(), voice::VoiceError> {
      engine(owner(accessor), |engine, _| {
         command(engine, "leave_voice", json!({}))
      })
      .await
   }

   async fn set_self_mute(
      accessor: &Accessor<T, Self>,
      muted: bool,
   ) -> Result<(), voice::VoiceError> {
      engine(owner(accessor), move |engine, _| {
         command(engine, "set_self_mute_deaf", json!({ "mute": muted }))
      })
      .await
   }

   async fn set_self_deaf(
      accessor: &Accessor<T, Self>,
      deafened: bool,
   ) -> Result<(), voice::VoiceError> {
      engine(owner(accessor), move |engine, _| {
         command(engine, "set_self_mute_deaf", json!({ "deaf": deafened }))
      })
      .await
   }

   async fn camera_off(accessor: &Accessor<T, Self>) -> Result<(), voice::VoiceError> {
      engine(owner(accessor), |engine, _| {
         command(engine, "stop_camera", json!({}))
      })
      .await
   }

   async fn resend_state(accessor: &Accessor<T, Self>) -> Result<(), voice::VoiceError> {
      engine(owner(accessor), |engine, _| {
         resend(
            engine,
            RESEND_PAUSE,
            |channel, mute, deaf| {
               crate::gateway::hold_voice_flags(channel, mute, deaf, RESEND_FRAMES, RESEND_WINDOW);
            },
            crate::gateway::release_voice_flags,
         )
      })
      .await
   }
}

/// `join_voice`'s arguments.
fn join_args(guild: Option<u64>, channel: u64) -> Json {
   let mut args = json!({ "channel_id": channel.to_string() });
   if let Some(guild) = guild {
      args["guild_id"] = guild.to_string().into();
   }
   args
}

#[cfg(test)]
mod tests {
   use std::{
      cell::RefCell,
      collections::BTreeMap,
      sync::{
         Arc,
         Weak,
         atomic::AtomicBool,
      },
      time::{
         Duration,
         Instant,
      },
   };

   use serde_json::{
      Value as Json,
      json,
   };

   use super::{
      Engine,
      Fault,
      Heard,
      LevelWatch,
      Participant,
      SILENT_DB,
      Sampler,
      SoloPlan,
      WATCHES,
      Watch,
      add_watch,
      build_levels,
      every,
      join_args,
      lock,
      parse_input,
      parse_media,
      parse_participants,
      parse_state,
      percent,
      resend,
      solo,
      solo_plan,
      subtitle_user,
      volume,
   };

   const ME: u64 = 111_111_111_111_111_111;
   const ANN: u64 = 222_222_222_222_222_222;
   const BEN: u64 = 333_333_333_333_333_333;
   const ROOM: u64 = 444_444_444_444_444_444;
   const GUILD: u64 = 555_555_555_555_555_555;

   /// A fake voice engine: canned replies by command, and a log of calls.
   #[derive(Default)]
   struct Fake {
      replies: RefCell<BTreeMap<String, Json>>,
      calls:   RefCell<Vec<(String, Json)>>,
   }

   impl Fake {
      fn reply(&self, name: &str, value: Json) {
         self.replies.borrow_mut().insert(name.to_owned(), value);
      }

      fn called(&self, name: &str) -> Vec<Json> {
         self
            .calls
            .borrow()
            .iter()
            .filter(|(called, _)| called == name)
            .map(|(_, args)| args.clone())
            .collect()
      }

      fn in_call(&self) {
         self.reply(
            "voice_state",
            json!({ "connected": true, "channel_id": ROOM.to_string(),
               "guild_id": GUILD.to_string() }),
         );
         self.reply("get_state", json!({ "user": { "id": ME.to_string() } }));
         self.reply(
            "voice_participants",
            json!([
               { "user_id": ME.to_string(), "speaking": false },
               { "user_id": ANN.to_string(), "speaking": true },
               { "user_id": BEN.to_string(), "speaking": false },
            ]),
         );
      }
   }

   impl Engine for Fake {
      fn call(&self, name: &str, args: Json) -> Result<Json, Fault> {
         self
            .calls
            .borrow_mut()
            .push((name.to_owned(), args.clone()));
         if name == "set_local_mute" {
            let user = args["user_id"].as_str().unwrap().to_owned();
            let muted = args["muted"].clone();
            self
               .replies
               .borrow_mut()
               .insert(format!("local_mute {user}"), muted);
            return Ok(Json::Null);
         }
         if name == "local_mute" {
            let user = args["user_id"].as_str().unwrap();
            let key = format!("local_mute {user}");
            return Ok(self
               .replies
               .borrow()
               .get(&key)
               .cloned()
               .unwrap_or(json!(false)));
         }
         self
            .replies
            .borrow()
            .get(name)
            .cloned()
            .ok_or(Fault::Failed)
      }
   }

   fn stats(context: &str, recv: &[(u64, u32, f64)], send: Option<f64>) -> Json {
      let groups: Vec<Json> = recv
         .iter()
         .map(|(user, ssrc, db)| {
            json!({
               "key": format!("ar:{ssrc}"),
               "title": "someone",
               "subtitle": format!("user {user} · SSRC {ssrc}"),
               "metrics": [
                  { "key": format!("ar:{ssrc}.level"), "raw": db },
                  { "key": format!("ar:{ssrc}.speaking"), "raw": null },
               ],
            })
         })
         .collect();
      let mut sections = vec![json!({ "id": "audio_recv", "groups": groups })];
      if let Some(db) = send {
         sections.push(json!({ "id": "audio_send", "groups": [{
            "key": "audio_send",
            "metrics": [{ "key": "audio_send.level", "raw": db }],
         }]}));
      }
      json!({ "context": context, "taken_at_ms": 10_000, "sections": sections })
   }

   #[test]
   fn state_reads_every_field_and_needs_a_channel_to_count_as_connected() {
      let state = parse_state(&json!({
         "connected": true, "channel_id": ROOM.to_string(), "guild_id": GUILD,
         "self_mute": true, "self_deaf": false, "muted": true, "self_video": true,
         "streaming": true, "ping_ms": 41.6, "call_state": null,
      }));
      assert!(state.connected);
      assert_eq!(state.channel, Some(ROOM));
      assert_eq!(state.guild, Some(GUILD));
      assert!(state.self_mute && state.muted && state.self_video && state.streaming);
      assert!(!state.self_deaf);
      assert_eq!(state.ping_ms, Some(41));
      let away = parse_state(&json!({ "connected": true, "channel_id": null, "ping_ms": -1 }));
      assert!(!away.connected);
      assert_eq!(away.ping_ms, None);
   }

   #[test]
   fn participants_skip_entries_without_a_user() {
      let people = parse_participants(&json!({ "participants": [
         { "user_id": ANN.to_string(), "speaking": true, "video": true },
         { "speaking": true },
         { "user_id": BEN, "muted": true, "deafened": true, "streaming": true },
      ]}));
      assert_eq!(people, vec![
         Participant {
            user:      ANN,
            speaking:  true,
            muted:     false,
            deafened:  false,
            video:     true,
            streaming: false,
         },
         Participant {
            user:      BEN,
            speaking:  false,
            muted:     true,
            deafened:  true,
            video:     false,
            streaming: true,
         },
      ]);
      assert_eq!(parse_participants(&json!("nope")), Vec::new());
   }

   #[test]
   fn media_stats_give_each_person_and_stream_their_level() {
      assert_eq!(subtitle_user(&format!("user {ANN} · SSRC 9")), Some(ANN));
      assert_eq!(subtitle_user("SSRC 9"), None);
      let reply = json!({ "connections": [
         stats("voice", &[(ANN, 325, -42.5), (BEN, 326, -100.0)], Some(-30.0)),
         stats(&format!("guild:{GUILD}:{ROOM}:{BEN}"), &[(BEN, 7, -20.0)], Some(-5.0)),
         stats(&format!("guild:{GUILD}:{ROOM}:{ME}"), &[(ANN, 0, -100.0)], Some(-12.0)),
      ]});
      let heard = parse_media(&reply, Some(ME));
      let at = Some(10_000);
      assert_eq!(heard, vec![
         Heard {
            user:     Some(ANN),
            db:       -42.5,
            stream:   false,
            taken_ms: at,
         },
         Heard {
            user:     Some(BEN),
            db:       -100.0,
            stream:   false,
            taken_ms: at,
         },
         Heard {
            user:     None,
            db:       -30.0,
            stream:   false,
            taken_ms: at,
         },
         Heard {
            user:     Some(BEN),
            db:       -20.0,
            stream:   true,
            taken_ms: at,
         },
         Heard {
            user:     None,
            db:       -12.0,
            stream:   true,
            taken_ms: at,
         },
      ]);
      assert_eq!(parse_media(&json!({}), None), Vec::new());
   }

   #[test]
   fn levels_take_the_fresh_microphone_for_me_and_stats_for_others() {
      let people = parse_participants(&json!([
         { "user_id": ME.to_string(), "speaking": false },
         { "user_id": ANN.to_string(), "speaking": true },
         { "user_id": BEN.to_string() },
      ]));
      let heard = [
         Heard {
            user:     Some(ANN),
            db:       -40.0,
            stream:   false,
            taken_ms: Some(9_000),
         },
         Heard {
            user:     None,
            db:       -33.0,
            stream:   false,
            taken_ms: Some(9_000),
         },
         Heard {
            user:     Some(ANN),
            db:       -20.0,
            stream:   true,
            taken_ms: Some(9_500),
         },
         Heard {
            user:     None,
            db:       -80.0,
            stream:   true,
            taken_ms: Some(9_500),
         },
      ];
      let levels = build_levels(
         &people,
         Some(ME),
         Some((-10.0, true)),
         &heard,
         false,
         10_000,
      );
      assert_eq!(levels.len(), 3);
      assert_eq!(
         (levels[0].user, levels[0].db, levels[0].age_ms),
         (ME, -10.0, 0)
      );
      assert!(levels[0].mine && levels[0].speaking);
      assert_eq!((levels[1].db, levels[1].age_ms), (-40.0, 1_000));
      assert!(levels[1].speaking && !levels[1].mine);
      assert_eq!(levels[2].db, SILENT_DB);

      let levels = build_levels(&people, Some(ME), None, &heard, true, 10_000);
      assert_eq!(
         levels[0].db, -33.0,
         "the stats stand in while the monitor warms up"
      );
      let streams: Vec<_> = levels.iter().filter(|level| level.stream).collect();
      assert_eq!(streams.len(), 2);
      assert_eq!(
         (streams[0].user, streams[0].speaking, streams[0].mine),
         (ANN, true, false)
      );
      assert_eq!(
         (streams[1].user, streams[1].speaking, streams[1].mine),
         (ME, false, true)
      );
   }

   #[test]
   fn microphone_level_needs_a_number() {
      assert_eq!(
         parse_input(&json!({ "db": -12.0, "speaking": true })),
         Some((-12.0, true))
      );
      assert_eq!(parse_input(&Json::Null), None);
   }

   #[test]
   fn sampler_switches_the_monitor_on_once_and_back_off_after() {
      let engine = Fake::default();
      engine.in_call();
      engine.reply("voice_input_level", Json::Null);
      engine.reply("set_voice_level_monitor", Json::Null);
      engine.reply(
         "voice_media_stats",
         json!({ "connections": [
            stats("voice", &[(ANN, 1, -50.0)], None),
         ]}),
      );
      let mut sampler = Sampler::default();
      let start = Instant::now();
      let levels = sampler.step(&engine, start, 10_500, false).unwrap();
      assert_eq!(levels.len(), 3);
      assert_eq!(levels[1].db, -50.0);
      assert_eq!(levels[1].age_ms, 500);
      engine.reply("voice_input_level", json!({ "db": -7.0, "speaking": true }));
      let levels = sampler
         .step(&engine, start + Duration::from_millis(50), 10_550, false)
         .unwrap();
      assert_eq!((levels[0].db, levels[0].age_ms), (-7.0, 0));
      assert_eq!(engine.called("set_voice_level_monitor"), vec![
         json!({ "enabled": true })
      ]);
      assert_eq!(
         engine.called("voice_media_stats").len(),
         1,
         "stats are reused for a second"
      );
      assert_eq!(
         engine.called("get_state").len(),
         1,
         "the account is read once"
      );
      sampler.step(&engine, start + Duration::from_millis(1_100), 11_600, false);
      assert_eq!(engine.called("voice_media_stats").len(), 2);
      sampler.finish(&engine);
      assert_eq!(engine.called("set_voice_level_monitor"), vec![
         json!({ "enabled": true }),
         json!({ "enabled": false }),
      ]);
   }

   #[test]
   fn sampler_leaves_a_monitor_it_did_not_switch_on() {
      let engine = Fake::default();
      engine.in_call();
      engine.reply(
         "voice_input_level",
         json!({ "db": -60.0, "speaking": false }),
      );
      let mut sampler = Sampler::default();
      sampler.step(&engine, Instant::now(), 0, false).unwrap();
      sampler.finish(&engine);
      assert_eq!(engine.called("set_voice_level_monitor"), Vec::<Json>::new());
   }

   #[test]
   fn sampler_says_once_that_the_call_ended() {
      let engine = Fake::default();
      engine.in_call();
      let mut sampler = Sampler::default();
      let now = Instant::now();
      assert!(sampler.step(&engine, now, 0, false).is_some());
      engine.reply("voice_state", json!({ "connected": false }));
      assert_eq!(sampler.step(&engine, now, 0, false), Some(Vec::new()));
      assert_eq!(sampler.step(&engine, now, 0, false), None);
      engine.replies.borrow_mut().remove("voice_state");
      assert_eq!(
         sampler.step(&engine, now, 0, false),
         None,
         "no engine is no call"
      );
   }

   #[test]
   fn solo_plan_mutes_the_rest_and_leaves_hand_mutes_alone() {
      let people = [ME, ANN, BEN];
      let plan = solo_plan(&people, Some(ME), Some(ANN), &[], |user| user == BEN);
      assert_eq!(plan, SoloPlan {
         mute:   vec![],
         unmute: vec![],
      });
      let plan = solo_plan(&people, Some(ME), Some(ANN), &[], |_| false);
      assert_eq!(plan, SoloPlan {
         mute:   vec![BEN],
         unmute: vec![],
      });
      let plan = solo_plan(&people, Some(ME), Some(BEN), &[BEN], |_| false);
      assert_eq!(plan, SoloPlan {
         mute:   vec![ANN],
         unmute: vec![BEN],
      });
      let plan = solo_plan(&people, Some(ME), None, &[ANN, BEN], |_| true);
      assert_eq!(plan, SoloPlan {
         mute:   vec![],
         unmute: vec![ANN, BEN],
      });
   }

   #[test]
   fn solo_remembers_who_it_muted_and_puts_them_back() {
      let engine = Fake::default();
      engine.in_call();
      let plugin = "solo-test";
      assert_eq!(solo(&engine, plugin, Some(ANN)), Ok(vec![BEN]));
      assert_eq!(engine.called("set_local_mute"), vec![
         json!({ "user_id": BEN.to_string(), "muted": true }),
      ]);
      assert_eq!(solo(&engine, plugin, Some(BEN)), Ok(vec![BEN, ANN]));
      assert_eq!(solo(&engine, plugin, None), Ok(vec![ANN]));
      assert_eq!(solo(&engine, plugin, None), Ok(vec![]));
      assert!(!lock(&super::SOLOED).contains_key(plugin));
      engine.reply("voice_state", json!({ "connected": false }));
      assert_eq!(solo(&engine, plugin, Some(ANN)), Err(Fault::NotConnected));
   }

   #[test]
   fn volumes_stay_in_range() {
      assert_eq!(volume(0), Ok(0.0));
      assert_eq!(volume(200), Ok(200.0));
      assert_eq!(volume(201), Err(Fault::BadArgument));
      assert_eq!(percent(&json!(100.4)), Ok(100));
      assert_eq!(percent(&json!(900)), Ok(200));
      assert_eq!(percent(&json!(-3)), Ok(0));
      assert_eq!(percent(&json!("loud")), Err(Fault::Failed));
   }

   #[test]
   fn join_names_the_guild_only_when_given() {
      assert_eq!(
         join_args(None, ROOM),
         json!({ "channel_id": ROOM.to_string() })
      );
      assert_eq!(
         join_args(Some(GUILD), ROOM),
         json!({ "channel_id": ROOM.to_string(), "guild_id": GUILD.to_string() })
      );
   }

   #[test]
   fn frame_rates_clamp_to_one_through_thirty() {
      assert_eq!(every(1), Duration::from_secs(1));
      assert_eq!(every(30), Duration::from_millis(33));
      assert_eq!(every(500), Duration::from_millis(33));
      assert_eq!(every(0), Duration::from_secs(1));
   }

   #[test]
   fn dropping_a_level_watch_unregisters_it() {
      let id = add_watch(Watch {
         id:      u64::MAX - 7,
         session: Weak::new(),
         tag:     3,
         every:   every(10),
         streams: false,
         due:     Instant::now(),
         busy:    Arc::new(AtomicBool::new(false)),
      });
      let watch = LevelWatch { id };
      drop(watch);
      assert!(lock(&WATCHES).iter().all(|watch| watch.id != id));
   }

   /// A fake engine whose `set_self_mute_deaf` changes the state `voice_state` reports, like the
   /// client's, and logs each change.
   fn toggling(fake: &Fake, mute: bool, deaf: bool) {
      fake.reply(
         "voice_state",
         json!({ "connected": true, "channel_id": ROOM.to_string(),
            "guild_id": GUILD.to_string(), "self_mute": mute, "self_deaf": deaf }),
      );
      fake.reply("set_self_mute_deaf", Json::Null);
   }

   /// What a resend held, whether it let the hold go, and how it ended.
   type Outcome = (Vec<(u64, bool, bool)>, bool, Result<(), Fault>);

   fn held_and_released(fake: &Fake) -> Outcome {
      let held = RefCell::new(Vec::new());
      let released = RefCell::new(false);
      let done = resend(
         fake,
         Duration::ZERO,
         |channel, mute, deaf| held.borrow_mut().push((channel, mute, deaf)),
         || *released.borrow_mut() = true,
      );
      (held.into_inner(), released.into_inner(), done)
   }

   #[test]
   fn resend_flips_mute_when_unmuted_and_holds_the_real_state() {
      let fake = Fake::default();
      toggling(&fake, false, false);
      let (held, released, done) = held_and_released(&fake);
      assert_eq!(done, Ok(()));
      assert_eq!(held, vec![(ROOM, false, false)]);
      assert!(!released);
      assert_eq!(
         fake.called("set_self_mute_deaf"),
         vec![json!({ "mute": true }), json!({ "mute": false })]
      );
   }

   #[test]
   fn resend_flips_deafen_when_muted_and_keeps_mute() {
      let fake = Fake::default();
      toggling(&fake, true, false);
      let (held, _, done) = held_and_released(&fake);
      assert_eq!(done, Ok(()));
      assert_eq!(held, vec![(ROOM, true, false)]);
      assert_eq!(
         fake.called("set_self_mute_deaf"),
         vec![json!({ "deaf": true }), json!({ "deaf": false })]
      );
   }

   #[test]
   fn resend_puts_mute_back_when_undeafening_dropped_it() {
      struct Flaky<'a> {
         fake:  &'a Fake,
         reads: &'a std::cell::Cell<u32>,
      }
      impl Engine for Flaky<'_> {
         fn call(&self, name: &str, args: Json) -> Result<Json, Fault> {
            if name == "voice_state" {
               self.reads.set(self.reads.get() + 1);
               let muted = self.reads.get() == 1;
               return Ok(json!({ "connected": true, "channel_id": ROOM.to_string(),
                  "self_mute": muted }));
            }
            self.fake.call(name, args)
         }
      }
      let fake = Fake::default();
      toggling(&fake, true, false);
      // The first read sees muted; after the flip the client reports unmuted.
      let held = RefCell::new(Vec::new());
      let reads = std::cell::Cell::new(0);
      let done = resend(
         &Flaky { fake: &fake, reads: &reads },
         Duration::ZERO,
         |channel, mute, deaf| held.borrow_mut().push((channel, mute, deaf)),
         || {},
      );
      assert_eq!(done, Ok(()));
      assert_eq!(
         fake.called("set_self_mute_deaf"),
         vec![json!({ "deaf": true }), json!({ "deaf": false }), json!({ "mute": true })]
      );
   }

   #[test]
   fn resend_refuses_while_deafened_and_out_of_a_call() {
      let fake = Fake::default();
      toggling(&fake, true, true);
      let (held, _, done) = held_and_released(&fake);
      assert_eq!(done, Err(Fault::Failed));
      assert_eq!(held, []);
      assert_eq!(fake.called("set_self_mute_deaf"), Vec::<Json>::new());

      let fake = Fake::default();
      fake.reply("voice_state", json!({ "connected": false }));
      let (held, _, done) = held_and_released(&fake);
      assert_eq!(done, Err(Fault::NotConnected));
      assert_eq!(held, []);
   }

   #[test]
   fn resend_releases_the_hold_when_the_flip_fails() {
      let fake = Fake::default();
      toggling(&fake, false, false);
      fake.replies.borrow_mut().remove("set_self_mute_deaf");
      let (held, released, done) = held_and_released(&fake);
      assert_eq!(done, Err(Fault::Failed));
      assert_eq!(held.len(), 1);
      assert!(released);
   }
}
