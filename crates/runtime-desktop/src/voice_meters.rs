//! Voice meters the host draws on people's rows in voice channels and on call
//! tiles, for plugins that ask for one with a piece of text starting
//! [`SPEC`]. Their levels come from the voice sampler and move in the scene
//! itself ([`crate::gpui_theme`]), so a level never redraws Discord: a window
//! only presents its last scene again.
//!
//! Nothing runs without a plugin decorating a row or a tile, and outside a
//! call the sampler only looks once a second until nothing asked for a meter
//! for a while.

use std::{
   cell::Cell,
   collections::HashMap,
   ffi::c_void,
   sync::{
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU32,
         AtomicU64,
         Ordering,
      },
   },
   time::Duration,
};

use phoenix_runtime::{
   Decoration,
   wasm::voice::{
      self,
      Level,
      Own,
   },
};

use crate::{
   frames,
   gpui::{
      self,
      RawDiv,
      RcFnVtbl,
      Style,
      now_ms,
   },
   modal,
};

/// How a piece's text asks for a meter in its place, then `key=value` pairs
/// joined by `&`. For tiles: `at` (one of [`Spot::parse`]'s nine, or `side`,
/// `left` or `right`), `place` (`background`, or `avatar` for over the
/// picture) and `height` (percent). For every meter: `floor` (dB), `peak` (`0`,
/// `1`), `number` (whose held peak is written above it: `none`, `all`, `self`,
/// `others`), `self` (`0` leaves the account's own voice out), `deaf` (`0`
/// hides meters while the account is deafened) and `fps`.
pub const SPEC: &str = "sunbird:voice-meter?";

/// The quietest level a bar may end at, in dB.
const FLOOR_RANGE: std::ops::RangeInclusive<f32> = -100.0..=-1.0;
/// How fast a bar rises and falls: the time constants in milliseconds.
const ATTACK_MS: f32 = 25.0;
const RELEASE_MS: f32 = 120.0;
/// How long a peak line stays before it falls, and how fast it does.
const PEAK_HOLD_MS: u64 = 1500;
const PEAK_FALL_DB_PER_S: f32 = 12.0;
/// The smallest change of a bar worth a frame.
const STEP: f32 = 0.002;
/// How long a stream missing from the statistics keeps its meter.
const KEPT_MS: u64 = 3000;
/// How long the sampler looks for a call after the last meter was asked for.
const IDLE_MS: u64 = 30_000;
const IDLE_TICK: Duration = Duration::from_secs(1);
/// How often levels are read while no window shows a meter.
const HIDDEN_TICK: Duration = Duration::from_millis(200);
/// How often held peaks may redraw the numbers above the meters.
const NUMBERS_MS: u64 = 500;
/// How long a speaker's glow takes to come or go.
const GLOW_MS: f32 = 250.0;
/// The most meters one session numbers; a marker's hue holds the number.
const SLOTS: usize = 4096;

static ARMED: AtomicBool = AtomicBool::new(false);
/// Whether any meter is still gliding, so windows showing meters present every
/// frame until the next reading.
static MOVING: AtomicBool = AtomicBool::new(false);
static WATCHING: AtomicBool = AtomicBool::new(false);
static REQUESTED: AtomicU64 = AtomicU64::new(0);
static FLOOR: AtomicU32 = AtomicU32::new((-60.0f32).to_bits());
static PEAK: AtomicBool = AtomicBool::new(true);
static FPS: AtomicU32 = AtomicU32::new(15);
static NUMBERED: AtomicU64 = AtomicU64::new(0);
static STATE: Mutex<State> = Mutex::new(State::new());

thread_local! {
   /// Whether a scene drawn on this thread since the last look had meters.
   static DRAWN: Cell<bool> = const { Cell::new(false) };
}

/// A place along one direction of a tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Along {
   Start,
   Center,
   End,
}

/// One of a tile's nine places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spot {
   pub row: Along,
   pub col: Along,
}

impl Spot {
   pub const fn at(row: Along, col: Along) -> Self {
      Self { row, col }
   }

   pub fn parse(text: &str) -> Option<Self> {
      use Along::{
         Center,
         End,
         Start,
      };
      Some(match text {
         "top-left" => Self::at(Start, Start),
         "top" => Self::at(Start, Center),
         "top-right" => Self::at(Start, End),
         "left" => Self::at(Center, Start),
         "center" => Self::at(Center, Center),
         "right" => Self::at(Center, End),
         "bottom-left" => Self::at(End, Start),
         "bottom" => Self::at(End, Center),
         "bottom-right" => Self::at(End, End),
         _ => return None,
      })
   }
}

/// Whose held peak is written above their meter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Numbers {
   Nobody,
   Everyone,
   Me,
   Others,
}

/// What a plugin asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spec {
   pub at:     Spot,
   /// Whether a tile's meter goes over the person's picture.
   pub avatar: bool,
   /// The share of the tile the meter takes, `0.0..=1.0`.
   pub height: f32,
   pub floor:  f32,
   pub peak:   bool,
   pub number: Numbers,
   /// Whether the account's own voice has a meter. Its stream always does.
   pub me:     bool,
   /// Whether meters stay while the account is deafened.
   pub deaf:   bool,
   pub fps:    u32,
}

impl Spec {
   /// Reads a piece's text, `None` when it asks for no meter. Unknown keys and
   /// bad values keep the defaults.
   pub fn parse(text: &str) -> Option<Self> {
      let mut at = None;
      let mut spec = Self {
         at:     Spot::at(Along::Center, Along::End),
         avatar: false,
         height: 0.5,
         floor:  -60.0,
         peak:   true,
         number: Numbers::Nobody,
         me:     true,
         deaf:   true,
         fps:    15,
      };
      for (key, value) in text
         .strip_prefix(SPEC)?
         .split('&')
         .filter_map(|pair| pair.split_once('='))
      {
         match key {
            "side" if value == "left" => spec.at.col = Along::Start,
            "at" => at = Spot::parse(value),
            "place" => spec.avatar = value == "avatar",
            "height" => {
               if let Ok(percent) = value.parse::<f32>() {
                  spec.height = percent.clamp(10.0, 100.0) / 100.0;
               }
            },
            "floor" => {
               if let Ok(floor) = value.parse::<f32>() {
                  spec.floor = floor.clamp(*FLOOR_RANGE.start(), *FLOOR_RANGE.end());
               }
            },
            "peak" => spec.peak = value != "0",
            "number" => {
               spec.number = match value {
                  "all" => Numbers::Everyone,
                  "self" => Numbers::Me,
                  "others" => Numbers::Others,
                  _ => Numbers::Nobody,
               }
            },
            "self" => spec.me = value != "0",
            "deaf" => spec.deaf = value != "0",
            "fps" => spec.fps = value.parse().unwrap_or(spec.fps),
            _ => {},
         }
      }
      spec.at = at.unwrap_or(spec.at);
      // A NaN survives `clamp`.
      (spec.height.is_finite() && spec.floor.is_finite()).then_some(spec)
   }

   /// Takes this as what every meter measures by.
   fn adopt(&self) {
      FLOOR.store(self.floor.to_bits(), Ordering::Relaxed);
      PEAK.store(self.peak, Ordering::Relaxed);
      FPS.store(self.fps, Ordering::Relaxed);
   }
}

/// A bar's level and its peak line, as shares of its height, as of the last
/// reading. [`Meter::at`] carries them on to any later moment, so a bar glides
/// at the display's rate between readings instead of jumping at the sampler's.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Meter {
   level:   f32,
   peak:    f32,
   peak_at: u64,
   seen:    u64,
   /// How far the glow around a speaker's picture has come, `0.0..=1.0`.
   glow:    f32,
   /// Where the bar is heading, as a share of its height.
   target:  f32,
   /// Whether the glow is coming or going.
   lit:     bool,
   /// The floor the reading was taken against, in dB.
   floor:   f32,
}

impl Meter {
   /// Brings the glow closer to being `lit` by `passed` milliseconds.
   fn fade(&mut self, lit: bool, passed: u64) {
      self.lit = lit;
      self.glow = faded(self.glow, lit, passed);
   }

   /// Moves towards `db` at `now`.
   fn step(&mut self, db: f32, floor: f32, now: u64) {
      let target = ((db - floor) / -floor).clamp(0.0, 1.0);
      let before = if self.seen == 0 { now } else { self.seen };
      self.level = if self.seen == 0 {
         target
      } else {
         glided(self.level, target, now.saturating_sub(before))
      };
      self.seen = now.max(1);
      self.target = target;
      self.floor = floor;
      if target >= self.peak {
         self.peak = target;
         self.peak_at = now;
      } else {
         self.peak = fallen(self.peak, self.peak_at, before, now, floor).max(self.level);
      }
   }

   /// The bar, peak line and glow at `now`, carried on from the last reading
   /// towards the same target. A reading at `now` with that target lands on
   /// the same values, so the bar never jumps back.
   fn at(&self, now: u64) -> Self {
      if self.seen == 0 || now <= self.seen {
         return *self;
      }
      let passed = now - self.seen;
      let level = glided(self.level, self.target, passed);
      let peak = if self.target >= self.peak {
         self.peak
      } else {
         fallen(self.peak, self.peak_at, self.seen, now, self.floor).max(level)
      };
      Self {
         level,
         peak,
         glow: faded(self.glow, self.lit, passed),
         ..*self
      }
   }

   /// Whether anything drawn of it changes between `now` and `later`.
   fn moves(&self, now: u64, later: u64) -> bool {
      let (a, b) = (self.at(now), self.at(later));
      (a.level - b.level).abs() > STEP
         || (a.peak - b.peak).abs() > STEP
         || (a.glow - b.glow).abs() > STEP
   }
}

/// A bar's level `passed` milliseconds on, rising and falling at their own
/// pace towards `target`.
fn glided(level: f32, target: f32, passed: u64) -> f32 {
   let tau = if target >= level {
      ATTACK_MS
   } else {
      RELEASE_MS
   };
   let left = (-millis(passed) / tau).exp();
   (level - target).mul_add(left, target)
}

/// A peak line set at `peak_at` and last seen at `before`, at `now`: held,
/// then falling.
fn fallen(peak: f32, peak_at: u64, before: u64, now: u64, floor: f32) -> f32 {
   let held = before.max(peak_at + PEAK_HOLD_MS);
   let floor = if floor < 0.0 { floor } else { -60.0 };
   peak - PEAK_FALL_DB_PER_S * millis(now.saturating_sub(held)) / (1000.0 * -floor)
}

/// A glow `passed` milliseconds on.
fn faded(glow: f32, lit: bool, passed: u64) -> f32 {
   let step = millis(passed) / GLOW_MS;
   if lit {
      (glow + step).min(1.0)
   } else {
      (glow - step).max(0.0)
   }
}

#[expect(
   clippy::cast_precision_loss,
   reason = "only the first few seconds matter"
)]
const fn millis(ms: u64) -> f32 {
   ms as f32
}

/// The loudest a meter heard since it was last pressed.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Held {
   db:    f32,
   /// The tenths of a dB last written above the meter, `None` before any was.
   drawn: Option<i32>,
   /// Whether it was written on a tile, in tenths, or on a row, in whole dB.
   tile:  bool,
}

impl Held {
   const NONE: Self = Self {
      db:    f32::NEG_INFINITY,
      drawn: None,
      tile:  false,
   };

   /// What is written for `tenths`, so a change too small to show redraws
   /// nothing.
   const fn written(tenths: Option<i32>, tile: bool) -> i32 {
      match tenths {
         None => i32::MIN,
         Some(tenths) if tile => tenths,
         Some(tenths) => (tenths + 5).div_euclid(10),
      }
   }

   /// The held peak in tenths of a dB, `None` below the meter's floor.
   #[expect(clippy::cast_possible_truncation, reason = "a few hundred at most")]
   fn tenths(self, floor: f32) -> Option<i32> {
      (self.db >= floor).then(|| (self.db * 10.0).round() as i32)
   }
}

/// A held peak as written above a meter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Number {
   pub text: String,
   /// Whether it reached full scale.
   pub over: bool,
}

/// Whole dB on a row, tenths on a tile.
fn number_of(tenths: Option<i32>, tile: bool) -> Number {
   let text = match tenths {
      None if tile => "-inf".to_owned(),
      None => "-\u{221E}".to_owned(),
      Some(tenths) if tile => format!("{:.1}", f64::from(tenths) / 10.0),
      // Halves go up, as in the `TestCord` plugin.
      Some(tenths) => (tenths + 5).div_euclid(10).to_string(),
   };
   Number {
      text,
      over: tenths.is_some_and(|tenths| tenths >= 0),
   }
}

/// What [`State::take`] saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Seen {
   /// Whether meters come or go, which takes a render.
   changed: bool,
   /// Whether any meter moved.
   moved:   bool,
}

/// Whose meter it is: the user, and whether it's their screen share.
type Key = (u64, bool);

/// How a speaker's tile lights up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glow {
   /// Its color on the left and on the right.
   pub colors: [u32; 2],
   /// Whether it stays while the account is deafened.
   pub deaf:   bool,
}

struct State {
   /// Each person's number, kept for the session.
   slots:    Option<HashMap<Key, u16>>,
   meters:   Vec<Meter>,
   held:     Vec<Held>,
   /// Who is in the call the account is in, and when they last were.
   present:  Vec<(Key, u64)>,
   /// The account, once its microphone was heard.
   me:       Option<u64>,
   deafened: bool,
   glow:     Glow,
}

impl State {
   const fn new() -> Self {
      Self {
         slots:    None,
         meters:   Vec::new(),
         held:     Vec::new(),
         present:  Vec::new(),
         me:       None,
         deafened: false,
         glow:     Glow {
            colors: [0xFF23_A55A; 2],
            deaf:   false,
         },
      }
   }

   fn slot(&mut self, key: Key) -> Option<u16> {
      let slots = self.slots.get_or_insert_default();
      if let Some(&slot) = slots.get(&key) {
         return Some(slot);
      }
      if self.meters.len() >= SLOTS {
         return None;
      }
      let slot = u16::try_from(self.meters.len()).ok()?;
      self.meters.push(Meter::default());
      self.held.push(Held::NONE);
      slots.insert(key, slot);
      Some(slot)
   }

   /// The number of someone in the call, `None` for whom `spec` hides.
   fn present(&mut self, (user, stream): Key, spec: &Spec) -> Option<u16> {
      let own = !spec.me && !stream && self.me == Some(user);
      let hidden = own || (!spec.deaf && self.deafened);
      (!hidden).then(|| self.here((user, stream))).flatten()
   }

   /// The number of someone in the call.
   fn here(&mut self, key: Key) -> Option<u16> {
      let here = self.present.iter().any(|known| known.0 == key);
      here.then(|| self.slot(key)).flatten()
   }

   /// The held peak to write above `user`'s meter, when `spec` wants one.
   fn number(&mut self, user: u64, slot: u16, spec: &Spec, tile: bool) -> Option<Number> {
      let mine = self.me == Some(user);
      let wanted = match spec.number {
         Numbers::Nobody => false,
         Numbers::Everyone => true,
         Numbers::Me => mine,
         Numbers::Others => !mine,
      };
      if !wanted {
         return None;
      }
      let held = self.held.get_mut(usize::from(slot))?;
      let tenths = held.tenths(spec.floor);
      held.drawn = Some(Held::written(tenths, tile));
      held.tile = tile;
      Some(number_of(tenths, tile))
   }

   /// Whether a number written above a meter is out of date. Says so once for
   /// each change, as the meter may no longer be on screen.
   fn numbers_changed(&mut self, floor: f32) -> bool {
      let mut changed = false;
      for held in &mut self.held {
         let now = Held::written(held.tenths(floor), held.tile);
         if held.drawn.is_some_and(|drawn| drawn != now) {
            held.drawn = Some(now);
            changed = true;
         }
      }
      changed
   }

   /// Starts the held peak of the meter numbered `slot` over.
   fn reset(&mut self, slot: usize) -> bool {
      let held = self.held.get_mut(slot);
      held.map(|held| held.db = f32::NEG_INFINITY).is_some()
   }

   /// Takes one reading.
   fn take(&mut self, levels: &[Level], own: Own, floor: f32, now: u64) -> Seen {
      let had = self.present.len();
      self.present.retain(|&((user, stream), seen)| {
         let still = levels
            .iter()
            .any(|level| level.user == user && level.stream == stream);
         still || (stream && !levels.is_empty() && now.saturating_sub(seen) < KEPT_MS)
      });
      let mut changed = self.present.len() != had || self.deafened != own.deafened;
      self.deafened = own.deafened;
      let glows = !own.deafened || self.glow.deaf;
      let mut moved = false;
      for level in levels {
         let key = (level.user, level.stream);
         if level.mine && !level.stream {
            self.me = Some(level.user);
         }
         let Some(slot) = self.slot(key).map(usize::from) else {
            continue;
         };
         if let Some(known) = self.present.iter_mut().find(|known| known.0 == key) {
            known.1 = now;
         } else {
            self.present.push((key, now));
            changed = true;
            // From nothing, as for anyone who just joined.
            self.meters[slot] = Meter::default();
         }
         let meter = &mut self.meters[slot];
         let before = *meter;
         let db = heard_db(level, own.muted, floor, now);
         meter.step(db, floor, now);
         // Whoever just came has no time to fade over yet.
         let passed = if before.seen == 0 {
            0
         } else {
            now.saturating_sub(before.seen)
         };
         let lit = glows && level.speaking && !(level.mine && own.muted);
         meter.fade(lit, passed);
         if db.is_finite() {
            let held = &mut self.held[slot];
            held.db = held.db.max(level.db);
         }
         moved |= (meter.level - before.level).abs() > STEP
            || (meter.peak - before.peak).abs() > STEP
            || (meter.glow - before.glow).abs() > STEP;
      }
      // A stream the statistics skipped falls silent instead of freezing.
      for &(key, seen) in &self.present {
         if seen != now
            && let Some(&slot) = self.slots.as_ref().and_then(|slots| slots.get(&key))
         {
            self.meters[usize::from(slot)].step(f32::NEG_INFINITY, floor, now);
            moved = true;
         }
      }
      Seen { changed, moved }
   }

   /// Whether anyone's meter changes between `now` and `later`.
   fn moving(&self, now: u64, later: u64) -> bool {
      let slots = self.slots.as_ref();
      self.present.iter().any(|(key, _)| {
         slots
            .and_then(|slots| slots.get(key))
            .and_then(|&slot| self.meters.get(usize::from(slot)))
            .is_some_and(|meter| meter.moves(now, later))
      })
   }
}

/// The dB a meter moves to for `level`. The voice engine measures other people
/// about once a second and says live who is speaking, so their meter moves
/// with the wobble the `TestCord` plugin used for speakers it had no level of.
fn heard_db(level: &Level, muted: bool, floor: f32, now: u64) -> f32 {
   if level.mine && !level.stream {
      return if muted { f32::NEG_INFINITY } else { level.db };
   }
   if !level.speaking {
      return f32::NEG_INFINITY;
   }
   let id = level.user.to_string();
   let first = id.bytes().next().unwrap_or_default();
   #[expect(
      clippy::cast_precision_loss,
      reason = "a phase, its time kept small first"
   )]
   let wave = {
      let turn = millis(now % 1_000_000) / 110.0;
      (id.len() as f32)
         .mul_add(1.7, turn + f32::from(first % 7))
         .sin()
   };
   let amp = if level.db > floor {
      10.0f32.powf(level.db / 20.0) * 0.3125f32.mul_add(wave, 1.0)
   } else {
      0.1f32.mul_add(wave, 0.32)
   };
   20.0 * amp.clamp(1e-5, 1.0).log10()
}

fn state() -> MutexGuard<'static, State> {
   STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether meters move, so drawing looks for them.
pub fn armed() -> bool {
   ARMED.load(Ordering::Acquire)
}

/// What `slot`'s meter shows now, its peak line left out when off or too low
/// to draw. `None` when the account left the call.
pub fn shown(slot: u16, now: u64) -> Option<(f32, Option<f32>)> {
   if !armed() {
      return None;
   }
   let meter = state().meters.get(usize::from(slot))?.at(now);
   let peak = PEAK.load(Ordering::Relaxed) && meter.peak > 0.01;
   Some((meter.level, peak.then_some(meter.peak)))
}

/// Notes that the scene being drawn on this thread has meters.
pub fn note_drawn() {
   DRAWN.set(true);
}

/// Whether a scene drawn on this thread since the last call had meters.
pub fn take_drawn() -> bool {
   DRAWN.replace(false)
}

/// The number of a person's meter, or of their screen share's, while they're
/// in the call the account is in and `spec` shows them. Asking keeps the
/// sampler looking.
pub fn slot(user: u64, stream: bool, spec: &Spec) -> Option<u16> {
   watch();
   state().present((user, stream), spec)
}

/// Keeps the sampler looking.
fn watch() {
   REQUESTED.store(now_ms(), Ordering::Relaxed);
   if !WATCHING.swap(true, Ordering::AcqRel) {
      voice::watch_host(heard);
   }
}

/// The number a person's glow goes by while they're in the call the account is
/// in, and `glow` as what every speaker's looks like. Asking keeps the sampler
/// looking.
pub fn glow_slot(user: u64, glow: Glow) -> Option<u16> {
   watch();
   let mut state = state();
   state.glow = glow;
   state.here((user, false))
}

/// How lit `slot`'s glow is now, and its colors. `None` when the account left
/// the call.
pub fn lit(slot: u16, now: u64) -> Option<(f32, [u32; 2])> {
   if !armed() {
      return None;
   }
   let state = state();
   let lit = state.meters.get(usize::from(slot))?.at(now).glow;
   Some((lit, state.glow.colors))
}

/// Whether a meter is still on its way, so a window that shows meters wants
/// its next frame.
pub fn moving() -> bool {
   armed() && MOVING.load(Ordering::Acquire)
}

/// Whether the account deafened itself in its call.
pub fn deafened() -> bool {
   armed() && state().deafened
}

/// The held peak to write above `user`'s meter numbered `slot`.
pub fn number(user: u64, slot: u16, spec: &Spec, tile: bool) -> Option<Number> {
   state().number(user, slot, spec, tile)
}

/// Whether any plugin decorates a place that takes meters.
fn wanted() -> bool {
   [
      Decoration::VoiceUser,
      Decoration::CallTile,
      Decoration::StreamTile,
   ]
   .into_iter()
   .any(phoenix_runtime::wasm_decorates)
}

/// Takes the sampler's reading, on its thread, and says when the next is due.
fn heard(levels: &[Level], own: Own) -> Option<Duration> {
   let wanted = wanted();
   let levels = if wanted { levels } else { &[] };
   let now = now_ms();
   let floor = f32::from_bits(FLOOR.load(Ordering::Relaxed));
   let tick = voice::every(FPS.load(Ordering::Relaxed));
   let (seen, numbers, moving) = {
      let mut state = state();
      let seen = state.take(levels, own, floor, now);
      let due = now.saturating_sub(NUMBERED.load(Ordering::Relaxed)) >= NUMBERS_MS;
      let later = now + u64::try_from(tick.as_millis()).unwrap_or(u64::MAX / 2);
      (seen, due && state.numbers_changed(floor), state.moving(now, later))
   };
   MOVING.store(moving, Ordering::Release);
   if numbers {
      NUMBERED.store(now, Ordering::Relaxed);
   }
   ARMED.store(!levels.is_empty(), Ordering::Release);
   if seen.changed || numbers {
      // Rows and tiles gain or lose their bars or numbers, which takes a
      // render.
      crate::accessories::invalidate_discord_windows();
   }
   if levels.is_empty() {
      frames::hold_damage_off(false);
      if wanted && now.saturating_sub(REQUESTED.load(Ordering::Relaxed)) < IDLE_MS {
         return Some(IDLE_TICK);
      }
      WATCHING.store(false, Ordering::Release);
      return None;
   }
   if seen.moved || moving {
      frames::present_meters();
   }
   Some(if frames::meters_shown() {
      tick
   } else {
      tick.max(HIDDEN_TICK)
   })
}

/// A marker: one part of a bar, drawn over its whole inside and cut to size in
/// the scene. Its color says which part of which meter it is, so it needs no
/// id or state of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marker {
   pub slot: u16,
   pub part: Part,
   /// On a call tile, where bars are twice as wide as on a row.
   pub tile: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
   /// Green, up to half.
   Low,
   /// Green to yellow, up to three quarters.
   Middle,
   /// Yellow to red.
   High,
   Peak,
   /// One of the rounded layers a speaker's glow is made of: how many pixels
   /// it reaches past the picture, up to [`GLOW_REACH`].
   Glow(u8),
   /// The line around a speaker's tile.
   Ring,
}

/// How far a glow reaches past its picture, in pixels.
pub const GLOW_REACH: u8 = 13;
/// What a marker's kind holds for [`Part::Glow`], before its reach, and for
/// [`Part::Ring`].
const GLOW_KIND: u8 = 8;
const RING_KIND: u8 = 31;

/// The saturation only markers have, about `0.0031`.
const MAGIC: f32 = f32::from_bits(0x3B4D_5631);
/// A marker's opacity: under 1, so nothing takes it for covering what's below,
/// and what the opacity of the elements around it multiplies.
pub const MARKER_ALPHA: f32 = 0.99;
/// The opacity of a marker with nothing dark behind it, so it does not show in
/// a scene drawn just after the call ended.
pub const GLOW_ALPHA: f32 = 1.0 / 256.0;
const HUES: f32 = 4096.0;
const LIGHTS: f32 = 1024.0;

impl Marker {
   pub fn color(self) -> [f32; 4] {
      let part = match self.part {
         Part::Low => 0,
         Part::Middle => 1,
         Part::High => 2,
         Part::Peak => 3,
         Part::Glow(reach) => GLOW_KIND + reach,
         Part::Ring => RING_KIND,
      };
      let kind = if self.tile && part < 4 {
         part + 4
      } else {
         part
      };
      // Both divide by a power of two, so they come back exactly.
      [
         f32::from(self.slot) / HUES,
         MAGIC,
         f32::from(kind) / LIGHTS,
         self.part.alpha(),
      ]
   }

   pub fn of([h, s, l, _]: [f32; 4]) -> Option<Self> {
      if s.to_bits() != MAGIC.to_bits() {
         return None;
      }
      let whole = |value: f32, most: f32| {
         ((0.0..most).contains(&value) && value.fract() == 0.0).then_some(value)
      };
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_sign_loss,
         reason = "whole and in range"
      )]
      let (slot, kind) = (
         whole(h * HUES, HUES)? as u16,
         whole(l * LIGHTS, 32.0)? as u8,
      );
      let part = match kind {
         0 | 4 => Part::Low,
         1 | 5 => Part::Middle,
         2 | 6 => Part::High,
         3 | 7 => Part::Peak,
         RING_KIND => Part::Ring,
         _ => {
            Part::Glow(
               kind
                  .checked_sub(GLOW_KIND)
                  .filter(|reach| (1..=GLOW_REACH).contains(reach))?,
            )
         },
      };
      Some(Self {
         slot,
         part,
         tile: kind >= 4,
      })
   }
}

impl Part {
   /// The opacity of its marker.
   pub const fn alpha(self) -> f32 {
      match self {
         Self::Glow(_) | Self::Ring => GLOW_ALPHA,
         _ => MARKER_ALPHA,
      }
   }
}

/// Where a meter goes, which sets the size of its bars.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
   Row,
   Tile(Ground),
}

/// The tile a meter goes on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ground {
   /// Whether Discord insets its controls as on a large tile.
   pub large:   bool,
   /// The person's picture, `None` on streams and cameras.
   pub picture: Option<Picture>,
}

/// A person's picture on a tile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Picture {
   pub side:   f32,
   pub radius: f32,
   /// Whether the sizes are the window's pixels and not those at 100% zoom.
   pub pixels: bool,
   /// Where on the tile it sits, and how far from the edges.
   pub spot:   Spot,
   pub inset:  f32,
}

/// A meter's two bars and the line between them on a tile.
const TILE_METER: f32 = 20.0;

impl Picture {
   /// Where a meter `share` of the picture tall goes at `spot`: its offset
   /// from the picture's top left corner, and its height. It follows rounded
   /// corners at 8 px from the edge, as the `TestCord` plugin did.
   fn seat(self, share: f32, spot: Spot) -> [f32; 3] {
      let Self { side, radius, .. } = self;
      let radius = radius.clamp(0.0, side / 2.0);
      let top = if spot.col == Along::Center {
         8.0
      } else {
         radius.mul_add(1.0 - std::f32::consts::FRAC_1_SQRT_2, 8.0)
      };
      let room = if spot.row == Along::Center {
         side
      } else {
         top.mul_add(-2.0, side)
      };
      let height = side.mul_add(share, -10.0).min(room).max(12.0);
      let start = match spot.row {
         Along::Start => top,
         Along::Center => (side - height) / 2.0,
         Along::End => side - top - height,
      };
      // How far the rounded edge is from the picture's side at `y`.
      let pull = |y: f32| {
         let into = (radius - y).max(y - (side - radius)).clamp(0.0, radius);
         radius - into.mul_add(-into, radius * radius).max(0.0).sqrt()
      };
      let edge =
         (pull(start).max(pull(start + height)) + 8.0).min((side - TILE_METER).max(0.0) / 2.0);
      let left = match spot.col {
         Along::Start => edge,
         Along::Center => (side - TILE_METER) / 2.0,
         Along::End => side - edge - TILE_METER,
      };
      [left, start, height]
   }

   fn length(self, px: f32) -> u64 {
      if self.pixels {
         gpui::gpui_px(px)
      } else {
         gpui::zoomed(px)
      }
   }
}

/// A bar's border, `rgba(144, 144, 144, 0.35)`.
const BORDER: u32 = 0x5990_9090;
const BLACK: u32 = 0xFF00_0000;
/// The line between the bars, `rgba(235, 235, 235, 0.6)`.
const DIVIDER: u32 = 0x99EB_EBEB;

/// The number pill's back, the panel's `#1E1E2E` at 85%, and its edge on a
/// tile.
const NUMBER_BACK: u32 = 0xD91E_1E2E;
const NUMBER_EDGE: u32 = 0xFF45_475A;
const NUMBER_TEXT: u32 = 0xFFCD_D6F4;
/// Its back once the voice reached full scale.
const NUMBER_OVER: u32 = 0xFFDA_3E44;

/// `AlignItems` and `JustifyContent`'s `FlexStart`, `Center` and `FlexEnd`.
pub const fn aligned(along: Along) -> u8 {
   match along {
      Along::Start => 2,
      Along::End => 3,
      Along::Center => 4,
   }
}

/// The meter numbered `slot`, with `number` above it, in its place on a row or
/// a tile.
pub fn element(slot: u16, place: Place, spec: &Spec, number: Option<&Number>) -> Option<RawDiv> {
   spec.adopt();
   let Place::Tile(ground) = place else {
      let room = if number.is_some() { 9.0 } else { 0.0 };
      return bars(slot, false, [room, 0.0], number, |s| {
         s.float(s.at.flex_shrink, 0.0);
         s.length(s.at.size[1], gpui::zoomed(18.0 + room));
      });
   };
   match ground.picture.filter(|_| spec.avatar) {
      Some(picture) => over_picture(slot, picture, spec, number),
      None => over_tile(slot, ground.large, spec, number),
   }
}

/// An element over all of its parent, which lays its children out by `flex`.
pub fn cover(mut outer: RawDiv, row: Along, col: Along, flex: impl FnOnce(&Style)) -> RawDiv {
   gpui::style_div(&mut outer, |s| {
      s.set(s.at.position, gpui::POSITION_ABSOLUTE);
      s.lengths(&s.at.inset, gpui::gpui_px(0.0));
      s.set(s.at.align_items, aligned(col));
      s.set(s.at.justify_content, aligned(row));
      flex(s);
   });
   outer
}

/// A meter on a person's picture.
fn over_picture(
   slot: u16,
   picture: Picture,
   spec: &Spec,
   number: Option<&Number>,
) -> Option<RawDiv> {
   let [left, top, height] = picture.seat(spec.height, spec.at);
   let meter = bars(slot, true, [0.0; 2], number, |s| {
      s.set(s.at.position, gpui::POSITION_ABSOLUTE);
      s.length(s.at.inset[0], picture.length(top));
      s.length(s.at.inset[3], picture.length(left));
      s.length(s.at.size[1], picture.length(height));
   })?;
   let mut square = gpui::raw_div()?;
   gpui::style_div(&mut square, |s| {
      s.float(s.at.flex_shrink, 0.0);
      s.lengths(&s.at.size, picture.length(picture.side));
   });
   let Spot { row, col } = picture.spot;
   let outer = cover(gpui::v_stack(0.0)?, row, col, |s| {
      s.lengths(&s.at.padding, picture.length(picture.inset));
   });
   Some(gpui::push_div(outer, gpui::push_div(square, meter)))
}

/// A meter at one of a tile's nine places, clear of the controls along its
/// bottom.
fn over_tile(slot: u16, large: bool, spec: &Spec, number: Option<&Number>) -> Option<RawDiv> {
   let [right, bottom] = if large { [18.0, 48.0] } else { [10.0, 40.0] };
   let Spot { row, col } = spec.at;
   let outer = cover(gpui::v_stack(0.0)?, row, col, |s| {
      let right = if col == Along::End { right } else { 18.0 };
      s.length(s.at.padding[1], gpui::zoomed(right));
      s.length(s.at.padding[3], gpui::zoomed(18.0));
   });
   // The 10 px the original took off the height, kept on the side facing the
   // middle of the tile.
   let room = match row {
      Along::Start => [0.0, 10.0],
      Along::Center => [5.0, 5.0],
      Along::End => [10.0, 0.0],
   };
   let meter = bars(slot, true, room, number, |s| {
      s.length(s.at.size[1], gpui::fraction(spec.height));
   })?;
   if row == Along::Center {
      return Some(gpui::push_div(outer, meter));
   }
   let outer = gpui::push_div(outer, spacer(12.0)?);
   let outer = gpui::push_div(outer, meter);
   Some(gpui::push_div(outer, spacer(bottom)?))
}

fn spacer(height: f32) -> Option<RawDiv> {
   let mut spacer = gpui::raw_div()?;
   gpui::style_div(&mut spacer, |s| {
      s.float(s.at.flex_shrink, 0.0);
      s.length(s.at.size[1], gpui::zoomed(height));
   });
   Some(spacer)
}

/// The left and right bars with a line between, `room` above and below them,
/// and `number` just above.
fn bars(
   slot: u16,
   tile: bool,
   room: [f32; 2],
   number: Option<&Number>,
   seat: impl FnOnce(&Style),
) -> Option<RawDiv> {
   let (width, gap) = if tile { (8.0, 4.0) } else { (4.0, 2.0) };
   let mut meter = gpui::flex(gpui::raw_div()?)?;
   gpui::style_div(&mut meter, |s| {
      s.length(s.at.padding[0], gpui::zoomed(room[0]));
      s.length(s.at.padding[2], gpui::zoomed(room[1]));
      seat(s);
   });
   let mut between = gpui::flex(gpui::raw_div()?)?;
   gpui::style_div(&mut between, |s| {
      s.float(s.at.flex_shrink, 0.0);
      s.length(s.at.size[0], gpui::zoomed(gap));
      s.length(s.at.padding[3], gpui::zoomed((gap - 1.0) / 2.0));
   });
   let mut line = gpui::raw_div()?;
   gpui::style_div(&mut line, |s| {
      s.float(s.at.flex_shrink, 0.0);
      s.length(s.at.size[0], gpui::zoomed(1.0));
      s.solid_background(gpui::argb_to_hsla(DIVIDER));
   });
   let meter = gpui::push_div(meter, bar(slot, width, tile)?);
   let meter = gpui::push_div(meter, gpui::push_div(between, line));
   let meter = gpui::push_div(meter, bar(slot, width, tile)?);
   Some(match number.and_then(|number| pill(slot, tile, room[0], number)) {
      Some(pill) => gpui::push_div(meter, pill),
      None => meter,
   })
}

/// The held peak in a pill centred above the bars, which start `room` below
/// the meter's top. A press starts it over.
fn pill(slot: u16, tile: bool, room: f32, number: &Number) -> Option<RawDiv> {
   // Its height, the gap below it, how far it may stick out, its padding and
   // its font.
   let [height, gap, reach, side, font] = if tile {
      [16.0, 4.0, 20.0, 3.0, 10.0]
   } else {
      [10.0, 1.0, 14.0, 2.0, 8.0]
   };
   let back = if number.over { NUMBER_OVER } else { NUMBER_BACK };
   let mut pill = gpui::flex(gpui::raw_div()?)?;
   gpui::style_div(&mut pill, |s| {
      s.float(s.at.flex_shrink, 0.0);
      s.length(s.at.size[1], gpui::zoomed(height));
      s.lengths(&[s.at.padding[1], s.at.padding[3]], gpui::zoomed(side));
      s.lengths(&s.at.corner_radii, gpui::zoomed(3.0));
      s.set(s.at.align_items, aligned(Along::Center));
      s.solid_background(gpui::argb_to_hsla(back));
      if tile {
         s.lengths(&s.at.border_widths, gpui::zoomed(1.0));
         s.hsla(s.at.border_color, gpui::argb_to_hsla(NUMBER_EDGE));
      }
      modal::set_mono_font(s, font, font);
      s.length(s.at.font_size, gpui::zoomed(font));
      s.length(s.at.line_height, gpui::zoomed(font));
      s.hsla(s.at.text_color, gpui::argb_to_hsla(NUMBER_TEXT));
      if let Some(weight) = s.at.font_weight {
         s.float(weight, 600.0);
      }
   });
   gpui::push_any(&mut pill, &mut gpui::str_to_any(&number.text)?);
   // The slot plus one, so the data pointer is never null.
   if modal::listen_mouse_down(&mut pill, (usize::from(slot) + 1) as *mut u8, &RESET) {
      gpui::pointing(&mut pill);
   }
   let mut over = gpui::flex(gpui::raw_div()?)?;
   gpui::style_div(&mut over, |s| {
      s.set(s.at.position, gpui::POSITION_ABSOLUTE);
      s.length(s.at.inset[0], gpui::zoomed(room - gap - height));
      s.lengths(&[s.at.inset[1], s.at.inset[3]], gpui::zoomed(-reach));
      s.set(s.at.justify_content, aligned(Along::Center));
   });
   Some(gpui::push_div(over, pill))
}

/// A press on a held peak. It is zero-sized, so the meter's number plus one
/// rides in its data pointer, which GPUI never reads or frees.
static RESET: RcFnVtbl = RcFnVtbl::zst(reset as *const c_void);

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn reset(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase != modal::PHASE_BUBBLE || !modal::hovered(hitbox, window) {
         return;
      }
      // SAFETY: GPUI hands a mouse listener its live `App`. The row or tile
      // below must not take the press as one on itself.
      unsafe { modal::stop_propagation(app) };
      if state().reset((data as usize).wrapping_sub(1)) {
         crate::accessories::invalidate_discord_windows();
      }
   });
}

fn bar(slot: u16, width: f32, tile: bool) -> Option<RawDiv> {
   let mut bar = gpui::raw_div()?;
   gpui::style_div(&mut bar, |s| {
      s.float(s.at.flex_shrink, 0.0);
      s.length(s.at.size[0], gpui::zoomed(width));
      s.lengths(&s.at.border_widths, gpui::zoomed(1.0));
      s.lengths(&s.at.corner_radii, gpui::zoomed(2.0));
      s.hsla(s.at.border_color, gpui::argb_to_hsla(BORDER));
      s.solid_background(gpui::argb_to_hsla(BLACK));
   });
   for part in [Part::Low, Part::Middle, Part::High, Part::Peak] {
      let mut marker = gpui::raw_div()?;
      gpui::style_div(&mut marker, |s| {
         s.set(s.at.position, gpui::POSITION_ABSOLUTE);
         s.lengths(&s.at.inset, gpui::gpui_px(0.0));
         s.solid_background(Marker { slot, part, tile }.color());
      });
      bar = gpui::push_div(bar, marker);
   }
   Some(bar)
}

#[cfg(test)]
mod tests {
   use super::*;

   const QUIET: f32 = -60.0;
   const HEARD: Own = Own {
      muted:    false,
      deafened: false,
   };

   fn asks(keys: &str) -> Spec {
      Spec::parse(&format!("{SPEC}{keys}")).unwrap()
   }

   const fn level(user: u64, db: f32, speaking: bool, stream: bool) -> Level {
      Level {
         user,
         db,
         speaking,
         stream,
         mine: false,
         age_ms: 0,
      }
   }

   fn close(a: f32, b: f32) -> bool {
      (a - b).abs() < 0.001
   }

   #[test]
   fn a_spec_reads_back() {
      let spec = Spec::parse("sunbird:voice-meter?side=left&height=80&floor=-40&peak=0&number=others&self=0&deaf=0&fps=20");
      assert_eq!(
         spec,
         Some(Spec {
            at:     Spot::at(Along::Center, Along::Start),
            avatar: false,
            height: 0.8,
            floor:  -40.0,
            peak:   false,
            number: Numbers::Others,
            me:     false,
            deaf:   false,
            fps:    20,
         })
      );
   }

   #[test]
   fn a_broken_spec_keeps_the_defaults() {
      let spec = Spec::parse("sunbird:voice-meter?height=x&floor=9&later=1").unwrap();
      assert!(close(spec.height, 0.5) && close(spec.floor, -1.0) && spec.peak);
      assert_eq!(spec.at, Spot::at(Along::Center, Along::End));
      assert_eq!(Spec::parse("sunbird:voice-meter?height=NaN"), None);
      assert_eq!(Spec::parse("hello"), None);
   }

   #[test]
   fn markers_survive_their_color() {
      for slot in [0, 1, 2, 777, 4095] {
         for part in [Part::Low, Part::Middle, Part::High, Part::Peak] {
            for tile in [false, true] {
               let marker = Marker { slot, part, tile };
               assert_eq!(Marker::of(marker.color()), Some(marker));
            }
         }
         for part in (1..=GLOW_REACH).map(Part::Glow).chain([Part::Ring]) {
            let marker = Marker {
               slot,
               part,
               tile: true,
            };
            assert_eq!(Marker::of(marker.color()), Some(marker));
         }
      }
      // Between the last layer of the glow and the ring.
      assert_eq!(Marker::of([0.0, MAGIC, 25.0 / LIGHTS, 1.0]), None);
      assert_eq!(Marker::of([0.0, MAGIC, 8.0 / LIGHTS, 1.0]), None);
   }

   #[test]
   fn ordinary_colors_are_no_markers() {
      assert_eq!(Marker::of([0.0, 0.0, 0.0, 1.0]), None);
      assert_eq!(Marker::of(gpui::argb_to_hsla(0xFF89_B4FA)), None);
      assert_eq!(Marker::of([0.5, MAGIC, 0.3, 1.0]), None);
      assert_eq!(Marker::of([f32::NAN, MAGIC, 0.0, 1.0]), None);
   }

   #[test]
   fn the_first_reading_jumps_and_later_ones_glide() {
      let mut meter = Meter::default();
      meter.step(-30.0, QUIET, 1000);
      assert!(close(meter.level, 0.5) && close(meter.peak, 0.5));
      meter.step(f32::NEG_INFINITY, QUIET, 1120);
      assert!(close(meter.level, 0.5 * (-1.0f32).exp()));
      assert!(close(meter.peak, 0.5));
   }

   #[test]
   fn a_bar_glides_between_readings_without_jumping() {
      let mut meter = Meter::default();
      meter.step(f32::NEG_INFINITY, QUIET, 1000);
      meter.step(0.0, QUIET, 1001);
      for later in [1005, 1013, 1026, 1066] {
         let drawn = meter.at(later);
         let mut read = meter;
         read.step(0.0, QUIET, later);
         assert!(close(drawn.level, read.level) && close(drawn.peak, read.peak), "{later}");
      }
      // Drawn twice inside one reading, the bar has moved on.
      assert!(meter.at(1010).level > meter.at(1005).level);
      assert!(meter.at(1005).level > meter.level);
   }

   #[test]
   fn a_drawn_peak_falls_like_a_read_one() {
      let mut meter = Meter::default();
      meter.step(0.0, QUIET, 1000);
      meter.step(f32::NEG_INFINITY, QUIET, 1100);
      let mut read = meter;
      read.step(f32::NEG_INFINITY, QUIET, 3500);
      assert!(close(meter.at(3500).peak, 0.8) && close(read.peak, 0.8));
      assert!(close(meter.at(2000).peak, 1.0));
   }

   #[test]
   fn a_glow_fades_between_readings() {
      let mut meter = Meter::default();
      meter.step(-20.0, QUIET, 1000);
      meter.fade(true, 0);
      assert!(close(meter.at(1125).glow, 0.5) && close(meter.at(9000).glow, 1.0));
      meter.glow = 1.0;
      meter.fade(false, 0);
      assert!(close(meter.at(1125).glow, 0.5) && close(meter.at(1000).glow, 1.0));
   }

   #[test]
   fn only_a_meter_on_its_way_wants_frames() {
      let mut meter = Meter::default();
      meter.step(-30.0, QUIET, 1000);
      assert!(!meter.moves(1000, 1066));
      meter.step(0.0, QUIET, 1066);
      assert!(meter.moves(1066, 1100));
      // Settled at the top; the peak holds there.
      assert!(!meter.moves(3000, 3066));
      meter.step(f32::NEG_INFINITY, QUIET, 3066);
      assert!(meter.moves(3066, 3132));
      let mut state = State::new();
      state.take(&[level(8, -20.0, false, false)], HEARD, QUIET, 1000);
      assert!(!state.moving(1000, 1066));
      state.take(&[level(8, -20.0, true, false)], HEARD, QUIET, 1066);
      assert!(state.moving(1066, 1132));
   }

   #[test]
   fn a_peak_holds_then_falls_to_the_bar() {
      let mut meter = Meter::default();
      meter.step(0.0, QUIET, 1000);
      meter.step(f32::NEG_INFINITY, QUIET, 2500);
      assert!(close(meter.peak, 1.0));
      meter.step(f32::NEG_INFINITY, QUIET, 3500);
      assert!(close(meter.peak, 0.8));
      meter.step(f32::NEG_INFINITY, QUIET, 60_000);
      assert!(close(meter.peak, meter.level));
   }

   #[test]
   fn people_come_and_go() {
      let mut state = State::new();
      let here = [
         level(7, -20.0, true, false),
         level(8, -100.0, false, false),
      ];
      assert!(state.take(&here, HEARD, QUIET, 1000).changed);
      assert!(!state.take(&here, HEARD, QUIET, 1066).changed);
      assert!(state.meters[0].level > 0.5 && close(state.meters[1].level, 0.0));
      assert!(state.take(&here[..1], HEARD, QUIET, 1132).changed);
      assert!(state.take(&[], HEARD, QUIET, 1200).changed);
      assert!(state.present.is_empty());
      // They get the same meter back.
      state.take(&here[1..], HEARD, QUIET, 5000);
      assert_eq!(state.slot((8, false)), Some(1));
   }

   #[test]
   fn a_stream_the_statistics_skip_keeps_its_meter_for_a_while() {
      let mut state = State::new();
      let both = [level(7, -20.0, true, false), level(7, -20.0, true, true)];
      state.take(&both, HEARD, QUIET, 1000);
      assert!(!state.take(&both[..1], HEARD, QUIET, 2000).changed);
      assert!(state.take(&both[..1], HEARD, QUIET, 5000).changed);
      assert_eq!(state.present.len(), 1);
   }

   #[test]
   fn the_account_can_leave_its_own_voice_out() {
      let mut state = State::new();
      let mut mine = level(7, -20.0, true, false);
      mine.mine = true;
      let mut stream = level(7, -20.0, true, true);
      stream.mine = true;
      state.take(
         &[mine, stream, level(8, -20.0, true, false)],
         HEARD,
         QUIET,
         1000,
      );
      assert!(state.present((7, false), &asks("self=1")).is_some());
      assert_eq!(state.present((7, false), &asks("self=0")), None);
      assert!(state.present((7, true), &asks("self=0")).is_some());
      assert!(state.present((8, false), &asks("self=0")).is_some());
      assert_eq!(state.present((9, false), &asks("self=1")), None);
   }

   #[test]
   fn silence_and_mute_show_nothing() {
      let mut mine = level(7, -10.0, true, false);
      mine.mine = true;
      assert!(close(heard_db(&mine, false, QUIET, 0), -10.0));
      assert!(heard_db(&mine, true, QUIET, 0) < QUIET);
      assert!(heard_db(&level(8, -10.0, false, false), false, QUIET, 0) < QUIET);
      // A speaker the statistics have no level of yet still moves.
      let db = heard_db(&level(8, -100.0, true, false), false, QUIET, 0);
      assert!((-14.0..=-7.0).contains(&db));
   }

   #[test]
   fn every_spot_reads_back() {
      let spec = asks("side=left&at=top-right&place=avatar");
      assert_eq!(spec.at, Spot::at(Along::Start, Along::End));
      assert!(spec.avatar);
      assert_eq!(asks("at=bottom").at, Spot::at(Along::End, Along::Center));
      assert_eq!(asks("side=left&at=x").at, Spot::at(Along::Center, Along::Start));
   }

   #[test]
   fn deafening_hides_meters_that_ask_for_it() {
      let mut state = State::new();
      let here = [level(8, -20.0, true, false)];
      let deaf = Own {
         muted:    true,
         deafened: true,
      };
      state.take(&here, HEARD, QUIET, 1000);
      assert!(state.present((8, false), &asks("deaf=0")).is_some());
      assert!(state.take(&here, deaf, QUIET, 1066).changed);
      assert!(!state.take(&here, deaf, QUIET, 1132).changed);
      assert_eq!(state.present((8, false), &asks("deaf=0")), None);
      assert!(state.present((8, false), &asks("deaf=1")).is_some());
   }

   #[test]
   fn a_held_peak_is_the_loudest_until_pressed() {
      let mut state = State::new();
      let all = asks("number=all");
      state.take(&[level(8, -20.04, true, false)], HEARD, QUIET, 1000);
      let text = |state: &mut State| state.number(8, 0, &all, true).map(|number| number.text);
      assert_eq!(text(&mut state).as_deref(), Some("-20.0"));
      assert!(!state.numbers_changed(QUIET));
      state.take(&[level(8, -12.5, true, false)], HEARD, QUIET, 1066);
      assert!(state.numbers_changed(QUIET));
      assert!(!state.numbers_changed(QUIET));
      state.take(&[level(8, -40.0, true, false)], HEARD, QUIET, 1132);
      // Not speaking, so nothing was heard.
      state.take(&[level(8, -3.0, false, false)], HEARD, QUIET, 1198);
      assert_eq!(text(&mut state).as_deref(), Some("-12.5"));
      assert!(state.reset(0) && !state.reset(5));
      assert_eq!(text(&mut state).as_deref(), Some("-inf"));
   }

   #[test]
   fn a_row_number_redraws_only_when_its_whole_db_changes() {
      let mut state = State::new();
      let all = asks("number=all");
      state.take(&[level(8, -20.4, true, false)], HEARD, QUIET, 1000);
      let row = state.number(8, 0, &all, false).map(|number| number.text);
      assert_eq!(row.as_deref(), Some("-20"));
      state.take(&[level(8, -19.8, true, false)], HEARD, QUIET, 1066);
      assert!(!state.numbers_changed(QUIET), "-19.8 still reads -20");
      state.take(&[level(8, -19.2, true, false)], HEARD, QUIET, 1132);
      assert!(state.numbers_changed(QUIET), "-19.2 reads -19");
   }

   #[test]
   fn a_speaker_lights_up_and_fades() {
      let mut state = State::new();
      state.take(&[level(8, -20.0, true, false)], HEARD, QUIET, 1000);
      assert!(close(state.meters[0].glow, 0.0));
      assert!(
         state
            .take(&[level(8, -20.0, true, false)], HEARD, QUIET, 1125)
            .moved
      );
      assert!(close(state.meters[0].glow, 0.5));
      state.take(&[level(8, -20.0, true, false)], HEARD, QUIET, 1500);
      assert!(close(state.meters[0].glow, 1.0));
      let deaf = Own {
         muted:    false,
         deafened: true,
      };
      state.take(&[level(8, -20.0, true, false)], deaf, QUIET, 1625);
      assert!(close(state.meters[0].glow, 0.5));
      state.glow.deaf = true;
      state.take(&[level(8, -20.0, true, false)], deaf, QUIET, 1750);
      assert!(close(state.meters[0].glow, 1.0));
      state.take(&[level(8, -20.0, false, false)], HEARD, QUIET, 2000);
      assert!(close(state.meters[0].glow, 0.0));
   }

   #[test]
   fn numbers_go_to_whom_they_are_for() {
      let mut state = State::new();
      let mut mine = level(7, -20.0, true, false);
      mine.mine = true;
      state.take(&[mine, level(8, -20.0, true, false)], HEARD, QUIET, 1000);
      let mut has = |user, slot, keys| state.number(user, slot, &asks(keys), false).is_some();
      assert!(has(7, 0, "number=self") && !has(8, 1, "number=self"));
      assert!(!has(7, 0, "number=others") && has(8, 1, "number=others"));
      assert!(!has(7, 0, "") && !has(8, 1, "number=none"));
   }

   #[test]
   fn numbers_are_whole_on_rows() {
      let text = |tenths, tile| number_of(tenths, tile).text;
      assert_eq!(text(Some(-125), false), "-12");
      assert_eq!(text(Some(-126), false), "-13");
      assert_eq!(text(Some(-4), false), "0");
      assert_eq!(text(Some(0), true), "0.0");
      assert_eq!(text(None, false), "-\u{221E}");
      assert!(number_of(Some(0), true).over && !number_of(Some(-1), true).over);
   }

   #[test]
   fn a_meter_stays_on_its_picture() {
      let spots = ["top-left", "top", "top-right", "left", "center", "right", "bottom-left"]
         .map(|spot| Spot::parse(spot).unwrap());
      for side in [40.0f32, 80.0, 300.0] {
         for radius in [0.0, side * 0.16, side / 2.0] {
            let picture = Picture {
               side,
               radius,
               pixels: true,
               spot: Spot::at(Along::Center, Along::Center),
               inset: 0.0,
            };
            for spot in spots {
               let [left, top, height] = picture.seat(0.5, spot);
               assert!(left >= 0.0 && left + TILE_METER <= side + 0.01);
               assert!(
                  top >= 0.0 && top + height <= side + 0.01,
                  "{picture:?} {spot:?}"
               );
            }
         }
      }
      let square = Picture {
         side:   200.0,
         radius: 0.0,
         pixels: true,
         spot:   Spot::at(Along::Center, Along::Center),
         inset:  0.0,
      };
      let [left, top, height] = square.seat(0.5, Spot::at(Along::Center, Along::End));
      assert!(close(left, 172.0) && close(top, 55.0) && close(height, 90.0));
   }
}
