//! Stereo voice, from Phoenix Stereo by Zak (99f9, <https://github.com/99f9>).
//!
//! Four switches in Voice & Video. Stereo makes the media engine's Opus
//! constructor ask for two channels. Lossless keeps every `opus_encoder_ctl`
//! Discord sends on a high constant bitrate with the music codec at full
//! band. Unfiltered puts Discord's input profile on Studio, which turns its
//! noise suppression, echo cancelling and auto gain off for calls and the Mic
//! Test, and Mic Test plays your own mic back. Discord's own values are kept
//! per encoder, so turning a switch off mid-call puts them back.
//!
//! The encode path takes no lock, allocates nothing and logs only once per
//! encoder, or every few seconds while verbose stats are on.

use std::{
   cell::Cell,
   ffi::c_void,
   fmt::Write as _,
   mem::MaybeUninit,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         AtomicI32,
         AtomicU8,
         AtomicU32,
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;

/// `(out, rate, stereo, config) -> out`, the Rust constructor.
type NewFn = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;
/// `opus_encoder_create(fs, channels, application, *error)`.
type CreateFn = unsafe extern "C" fn(i32, i32, i32, *mut i32) -> *mut c_void;
/// `opus_encoder_ctl(st, request, ...)`, its variadic arguments in the
/// integer registers as Win64 passes them.
type CtlFn = unsafe extern "C" fn(*mut c_void, i32, usize, usize) -> i32;
/// `opus_encode_float(st, pcm, frame_size, data, max_data_bytes)`.
type EncodeFn = unsafe extern "C" fn(*mut c_void, *const f32, i32, *mut u8, i32) -> i32;

static ORIG_NEW: OnceLock<NewFn> = OnceLock::new();
static ORIG_CREATE: OnceLock<CreateFn> = OnceLock::new();
static ORIG_CTL: OnceLock<CtlFn> = OnceLock::new();
static ORIG_ENCODE: OnceLock<EncodeFn> = OnceLock::new();
static HOOKED: AtomicBool = AtomicBool::new(false);
static HOME: OnceLock<PathBuf> = OnceLock::new();

const OPUS_AUTO: i32 = -1000;
const BANDWIDTH_FULLBAND: i32 = 1105;
const SIGNAL_MUSIC: i32 = 3002;
const MODE_CELT_ONLY: i32 = 1002;
const GET_BITRATE: i32 = 4003;
const VOICE_RATE: i32 = 48000;

/// The bitrate steps the − and + buttons walk, in kbps.
pub const BITRATE_STEPS: [u16; 20] = [
   8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 510,
];
pub const GAIN_MIN_DB: i8 = -12;
pub const GAIN_MAX_DB: i8 = 30;
/// Room in the encode path's stack buffer: a 60 ms stereo frame at 48 kHz.
const GAIN_SAMPLES: usize = 5760;
/// How many frames apart verbose stats log, 5 s of 20 ms frames.
const STATS_EVERY: u32 = 250;

/// The values picked in Voice & Video. Stereo, Lossless, Unfiltered and the
/// Mic Test are on the page; the bitrate, gain and stats sit under More.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
   /// Two channels from the encoder's constructor on, from the next call.
   pub stereo:       bool,
   /// [`Settings::bitrate_kbps`], constant bitrate, the music codec at full
   /// band with no silence gaps.
   pub lossless:     bool,
   /// Discord's voice filters off, at each start and as it runs.
   pub unfiltered:   bool,
   /// Stereo and Lossless as buttons beside Mute at the foot of the channel
   /// list.
   pub buttons:      bool,
   /// The bitrate Lossless holds.
   pub bitrate_kbps: u16,
   pub gain_db:      i8,
   /// Levels and the bitrate in the log every few seconds.
   pub verbose:      bool,
}

impl Settings {
   pub const DEFAULT: Self = Self {
      stereo:       true,
      lossless:     true,
      unfiltered:   true,
      buttons:      true,
      bitrate_kbps: 510,
      gain_db:      0,
      verbose:      false,
   };

   /// Each value pulled into its range.
   #[must_use]
   pub fn clamped(mut self) -> Self {
      self.bitrate_kbps = nearest_step(self.bitrate_kbps);
      self.gain_db = self.gain_db.clamp(GAIN_MIN_DB, GAIN_MAX_DB);
      self
   }

   /// Reads `stereo.conf`. A file from before Lossless with its master
   /// switch off turns both Stereo and Lossless off, and a file from before
   /// Unfiltered takes Lossless's value for it.
   fn parse(text: &str) -> Self {
      let mut out = Self::DEFAULT;
      let mut lossless = None;
      let mut unfiltered = None;
      let mut master = true;
      for line in text.lines() {
         let Some((key, value)) = line.split_once('=') else {
            continue;
         };
         let (key, value) = (key.trim(), value.trim());
         let flag = matches!(value, "1" | "true" | "on");
         match key {
            "enabled" => master = flag,
            "stereo" => out.stereo = flag,
            "lossless" => lossless = Some(flag),
            "unfiltered" => unfiltered = Some(flag),
            "buttons" => out.buttons = flag,
            "bitrate_kbps" => out.bitrate_kbps = value.parse().unwrap_or(510),
            "gain_db" => out.gain_db = value.parse().unwrap_or(0),
            "verbose" => out.verbose = flag,
            _ => {},
         }
      }
      out.lossless = lossless.unwrap_or(master);
      out.unfiltered = unfiltered.unwrap_or(out.lossless);
      if !master {
         out.stereo = false;
      }
      out.clamped()
   }

   fn render(&self) -> String {
      let b = |flag: bool| i32::from(flag);
      let fields: [(&str, i32); 7] = [
         ("stereo", b(self.stereo)),
         ("lossless", b(self.lossless)),
         ("unfiltered", b(self.unfiltered)),
         ("buttons", b(self.buttons)),
         ("bitrate_kbps", i32::from(self.bitrate_kbps)),
         ("gain_db", i32::from(self.gain_db)),
         ("verbose", b(self.verbose)),
      ];
      let mut out = String::new();
      for (key, value) in fields {
         let _ = writeln!(out, "{key}={value}");
      }
      out
   }
}

/// The step closest to `kbps`.
#[must_use]
pub fn nearest_step(kbps: u16) -> u16 {
   BITRATE_STEPS
      .iter()
      .copied()
      .min_by_key(|step| step.abs_diff(kbps))
      .unwrap_or(510)
}

/// The step `by` places from `kbps`, held at the ends.
#[must_use]
pub fn step_bitrate(kbps: u16, by: isize) -> u16 {
   let at = BITRATE_STEPS
      .iter()
      .position(|&step| step == nearest_step(kbps))
      .unwrap_or(BITRATE_STEPS.len() - 1);
   let to = at.saturating_add_signed(by).min(BITRATE_STEPS.len() - 1);
   BITRATE_STEPS[to]
}

/// `db` as a linear factor.
#[must_use]
pub fn db_to_linear(db: i8) -> f32 {
   10.0_f32.powf(f32::from(db) / 20.0)
}

/// Phoenix Stereo's limiter: straight up to 0.985, then a tanh knee that
/// never passes 1.0.
#[must_use]
pub fn soft_limit(v: f32) -> f32 {
   const KNEE: f32 = 0.985;
   const ROOM: f32 = 0.015;
   let a = v.abs();
   if a <= KNEE {
      v
   } else {
      v.signum() * ((a - KNEE) / ROOM).tanh().mul_add(ROOM, KNEE)
   }
}

// What the hooks read, one atomic per value, so the encode path never locks.
static STEREO: AtomicBool = AtomicBool::new(true);
static LOSSLESS: AtomicBool = AtomicBool::new(true);
static VERBOSE: AtomicBool = AtomicBool::new(false);
static BITRATE_KBPS: AtomicU32 = AtomicU32::new(510);
/// The gain factor as `f32` bits.
static GAIN: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
/// Bumped on every change, so live encoders pick the change up next frame.
static GEN: AtomicU32 = AtomicU32::new(1);
/// The page's copy.
static CURRENT: std::sync::Mutex<Settings> = std::sync::Mutex::new(Settings::DEFAULT);

/// The values in effect.
#[must_use]
pub fn current() -> Settings {
   *CURRENT
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn publish(s: &Settings) {
   STEREO.store(s.stereo, Ordering::Relaxed);
   LOSSLESS.store(s.lossless, Ordering::Relaxed);
   VERBOSE.store(s.verbose, Ordering::Relaxed);
   BITRATE_KBPS.store(u32::from(s.bitrate_kbps), Ordering::Relaxed);
   GAIN.store(db_to_linear(s.gain_db).to_bits(), Ordering::Relaxed);
   GEN.fetch_add(1, Ordering::Release);
}

/// Applies `next`, saves it and redraws the page.
pub fn set(next: Settings) {
   let next = next.clamped();
   let prev = {
      let mut held = CURRENT
         .lock()
         .unwrap_or_else(std::sync::PoisonError::into_inner);
      if *held == next {
         return;
      }
      std::mem::replace(&mut *held, next)
   };
   publish(&next);
   save(&next);
   if prev.unfiltered != next.unfiltered
      && let Some(home) = HOME.get()
   {
      filters::switch_live(home.clone(), next.unfiltered);
   }
   crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::Settings]);
   crate::accessories::invalidate_discord_windows();
}

fn conf_path(home: &Path) -> PathBuf {
   home.join("stereo.conf")
}

fn save(s: &Settings) {
   let Some(home) = HOME.get() else { return };
   let path = conf_path(home);
   let tmp = path.with_extension("conf.tmp");
   if let Err(err) = std::fs::write(&tmp, s.render()).and_then(|()| std::fs::rename(&tmp, &path)) {
      log::info!("stereo: could not save the settings: {err}");
   }
}

/// Whether the encoder hooks are in, which the page shows.
pub fn ready() -> bool {
   HOOKED.load(Ordering::Acquire)
}

/// The ctls kept on the picked values, in the order their Discord values are
/// stored per encoder, with libopus's own default for each.
const CTLS: [(i32, i32); 10] = [
   (4002, OPUS_AUTO),          // SET_BITRATE
   (4006, 1),                  // SET_VBR
   (4016, 0),                  // SET_DTX
   (4022, OPUS_AUTO),          // SET_FORCE_CHANNELS
   (11002, OPUS_AUTO),         // SET_FORCE_MODE
   (4024, OPUS_AUTO),          // SET_SIGNAL
   (4004, BANDWIDTH_FULLBAND), // SET_MAX_BANDWIDTH
   (4008, OPUS_AUTO),          // SET_BANDWIDTH
   (4010, 9),                  // SET_COMPLEXITY
   (4036, 24),                 // SET_LSB_DEPTH
];
const UNSEEN: i32 = i32::MIN;
const SLOTS: usize = 16;

/// One tracked encoder: its state pointer, channels, the generation its ctls
/// were last applied at and the values Discord asked for.
struct Slot {
   st:       AtomicUsize,
   channels: AtomicU8,
   applied:  AtomicU32,
   logged:   AtomicBool,
   frames:   AtomicU32,
   discord:  [AtomicI32; CTLS.len()],
}

impl Slot {
   const fn empty() -> Self {
      Self {
         st:       AtomicUsize::new(0),
         channels: AtomicU8::new(0),
         applied:  AtomicU32::new(0),
         logged:   AtomicBool::new(false),
         frames:   AtomicU32::new(0),
         discord:  [const { AtomicI32::new(UNSEEN) }; CTLS.len()],
      }
   }
}

static TABLE: [Slot; SLOTS] = [const { Slot::empty() }; SLOTS];

fn slot_of(st: *mut c_void) -> Option<&'static Slot> {
   let key = st as usize;
   if key == 0 {
      return None;
   }
   TABLE
      .iter()
      .find(|slot| slot.st.load(Ordering::Acquire) == key)
}

fn track(st: *mut c_void, channels: u8) -> Option<&'static Slot> {
   let key = st as usize;
   for slot in &TABLE {
      if slot
         .st
         .compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire)
         .is_ok()
      {
         slot.channels.store(channels, Ordering::Relaxed);
         slot.applied.store(0, Ordering::Relaxed);
         slot.logged.store(false, Ordering::Relaxed);
         slot.frames.store(0, Ordering::Relaxed);
         for value in &slot.discord {
            value.store(UNSEEN, Ordering::Relaxed);
         }
         return Some(slot);
      }
   }
   None
}

/// Forgets `st`, which libopus just handed out again after a free.
fn untrack(st: *mut c_void) {
   let key = st as usize;
   for slot in &TABLE {
      let _ = slot
         .st
         .compare_exchange(key, 0, Ordering::AcqRel, Ordering::Acquire);
   }
}

/// What the switches ask of the encoder.
#[derive(Clone, Copy, Debug)]
pub struct Picked {
   pub stereo:       bool,
   pub lossless:     bool,
   pub bitrate_kbps: u32,
}

impl Picked {
   fn now() -> Self {
      Self {
         stereo:       STEREO.load(Ordering::Relaxed),
         lossless:     LOSSLESS.load(Ordering::Relaxed),
         bitrate_kbps: BITRATE_KBPS.load(Ordering::Relaxed),
      }
   }
}

/// The value ctl `at` (its place in [`CTLS`]) holds on an encoder of
/// `channels`, when Discord asked for `discord`.
#[must_use]
pub fn pick(at: usize, channels: u8, discord: i32, p: Picked) -> i32 {
   if at == 3 && p.stereo && channels == 2 {
      return 2;
   }
   if !p.lossless {
      return discord;
   }
   match at {
      0 => i32::try_from(p.bitrate_kbps.saturating_mul(1000)).unwrap_or(510_000),
      1 | 2 => 0,
      4 => MODE_CELT_ONLY,
      5 => SIGNAL_MUSIC,
      6 | 7 => BANDWIDTH_FULLBAND,
      8 => 10,
      9 => 24,
      _ => discord,
   }
}

/// The stereo byte the constructor gets: 1 while Stereo is on, else
/// Discord's own.
#[must_use]
pub const fn stereo_arg(stereo: bool, discord: usize) -> usize {
   if stereo { (discord & !0xFF) | 1 } else { discord }
}

fn wanted(at: usize, slot: &Slot) -> i32 {
   let discord = match slot.discord[at].load(Ordering::Relaxed) {
      UNSEEN => CTLS[at].1,
      value => value,
   };
   pick(at, slot.channels.load(Ordering::Relaxed), discord, Picked::now())
}

/// Sets every kept ctl on `st` and notes the generation.
fn apply(st: *mut c_void, slot: &Slot, generation: u32) {
   let Some(ctl) = ORIG_CTL.get() else { return };
   for (at, &(request, _)) in CTLS.iter().enumerate() {
      let value = wanted(at, slot);
      // SAFETY: `st` is a live encoder of this thread, and every kept request
      // takes one `opus_int32`, passed sign-extended in its register.
      unsafe { ctl(st, request, reg(value), 0) };
   }
   slot.applied.store(generation, Ordering::Release);
}

/// `value` sign-extended into a 64-bit register, as C passes an `int`.
#[expect(
   clippy::cast_sign_loss,
   reason = "the register holds the value's two's complement bits"
)]
const fn reg(value: i32) -> usize {
   value as isize as usize
}

fn bitrate_of(st: *mut c_void) -> i32 {
   let Some(ctl) = ORIG_CTL.get() else { return 0 };
   let mut bps = 0_i32;
   // SAFETY: `GET_BITRATE` writes one `opus_int32` through its pointer.
   unsafe { ctl(st, GET_BITRATE, (&raw mut bps) as usize, 0) };
   bps
}

thread_local! {
   /// Whether this thread is inside the voice encoder's constructor.
   static IN_NEW: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C" fn new_detour(out: usize, rate: usize, stereo: usize, config: usize) -> usize {
   let orig = *ORIG_NEW
      .get()
      .expect("the detour only runs once ORIG_NEW is set");
   let stereo = stereo_arg(STEREO.load(Ordering::Relaxed), stereo);
   IN_NEW.set(true);
   // SAFETY: forwards the constructor's own arguments, its stereo byte 1 or 0
   // as Discord passes it.
   let made = unsafe { orig(out, rate, stereo, config) };
   IN_NEW.set(false);
   made
}

unsafe extern "C" fn create_detour(
   fs: i32,
   channels: i32,
   application: i32,
   error: *mut i32,
) -> *mut c_void {
   let orig = *ORIG_CREATE
      .get()
      .expect("the detour only runs once ORIG_CREATE is set");
   // SAFETY: forwards `opus_encoder_create`'s own arguments.
   let st = unsafe { orig(fs, channels, application, error) };
   if st.is_null() {
      return st;
   }
   untrack(st);
   if !IN_NEW.get() || fs != VOICE_RATE {
      return st;
   }
   let Ok(channels) = u8::try_from(channels) else {
      return st;
   };
   if let Some(slot) = track(st, channels) {
      apply(st, slot, GEN.load(Ordering::Acquire));
      log::info!(
         "stereo: voice encoder {fs} Hz, {channels} channel(s), bitrate {}",
         bitrate_of(st)
      );
   } else {
      log::info!("stereo: more than {SLOTS} voice encoders at once, this one is left as is");
   }
   st
}

unsafe extern "C" fn ctl_detour(st: *mut c_void, request: i32, arg1: usize, arg2: usize) -> i32 {
   let orig = *ORIG_CTL
      .get()
      .expect("the detour only runs once ORIG_CTL is set");
   let mut arg1 = arg1;
   if let Some(slot) = slot_of(st)
      && let Some(at) = CTLS.iter().position(|&(kept, _)| kept == request)
   {
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_possible_wrap,
         reason = "an `opus_int32` in a 64-bit register"
      )]
      slot.discord[at].store(arg1 as i32, Ordering::Relaxed);
      arg1 = reg(wanted(at, slot));
   }
   // SAFETY: forwards the ctl's own arguments, the value swapped for the
   // picked one of the same type.
   unsafe { orig(st, request, arg1, arg2) }
}

unsafe extern "C" fn encode_detour(
   st: *mut c_void,
   pcm: *const f32,
   frame_size: i32,
   data: *mut u8,
   max_bytes: i32,
) -> i32 {
   let orig = *ORIG_ENCODE
      .get()
      .expect("the detour only runs once ORIG_ENCODE is set");
   let Some(slot) = slot_of(st) else {
      // SAFETY: forwards the call as Discord made it.
      return unsafe { orig(st, pcm, frame_size, data, max_bytes) };
   };
   let generation = GEN.load(Ordering::Acquire);
   if slot.applied.load(Ordering::Acquire) != generation {
      apply(st, slot, generation);
   }
   let channels = usize::from(slot.channels.load(Ordering::Relaxed));
   let samples = usize::try_from(frame_size).unwrap_or(0) * channels;
   if !slot.logged.swap(true, Ordering::Relaxed) {
      log::info!(
         "stereo: encoding {channels} channel(s), {frame_size} samples per frame, bitrate {}",
         bitrate_of(st)
      );
   }
   if VERBOSE.load(Ordering::Relaxed) && !pcm.is_null() && samples > 0 {
      let frame = slot.frames.fetch_add(1, Ordering::Relaxed);
      if frame % STATS_EVERY == 0 {
         // SAFETY: libopus reads `frame_size * channels` samples from `pcm`.
         let input = unsafe { std::slice::from_raw_parts(pcm, samples) };
         log_stats(input, channels, bitrate_of(st));
      }
   }
   let gain = f32::from_bits(GAIN.load(Ordering::Relaxed));
   #[expect(clippy::float_cmp, reason = "1.0 exactly is the untouched gain")]
   let flat = gain == 1.0;
   if flat || pcm.is_null() || samples > GAIN_SAMPLES {
      // SAFETY: forwards the call as Discord made it.
      return unsafe { orig(st, pcm, frame_size, data, max_bytes) };
   }
   #[expect(
      clippy::large_stack_arrays,
      reason = "the largest frame libopus takes, kept off the heap on the voice thread"
   )]
   let mut scaled = [MaybeUninit::<f32>::uninit(); GAIN_SAMPLES];
   // SAFETY: libopus reads `samples` floats from `pcm`, which fit the buffer.
   let input = unsafe { std::slice::from_raw_parts(pcm, samples) };
   for (out, &sample) in scaled.iter_mut().zip(input) {
      out.write(soft_limit(sample * gain));
   }
   // SAFETY: the first `samples` floats were just written, and libopus reads
   // no more than that.
   unsafe { orig(st, scaled.as_ptr().cast(), frame_size, data, max_bytes) }
}

/// Logs the frame's peaks and how alike its two sides are.
#[cold]
fn log_stats(input: &[f32], channels: usize, bps: i32) {
   if channels != 2 {
      let peak = input.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
      log::info!("stereo stats: mono, peak {peak:.3}, bitrate {bps}");
      return;
   }
   let (mut l_peak, mut r_peak, mut diff) = (0.0_f32, 0.0_f32, 0.0_f32);
   for pair in input.as_chunks::<2>().0 {
      l_peak = l_peak.max(pair[0].abs());
      r_peak = r_peak.max(pair[1].abs());
      diff = diff.max((pair[0] - pair[1]).abs());
   }
   log::info!(
      "stereo stats: left peak {l_peak:.3}, right peak {r_peak:.3}, widest side gap {diff:.3}, \
       bitrate {bps}"
   );
}

/// The media engine library Discord 2.0 builds run voice from. The main
/// program links no engine there, and Discord runs the library in a helper
/// process unless [`MODE_VAR`] says otherwise.
const MEDIA_LIBRARY: &str = "discord_media_core.dll";

/// Picks where Discord 2.0 runs its media engine: `oop`, `in_process` or
/// `linked`.
const MODE_VAR: &str = "LIBDISCORD_MEDIA_MODE";

/// Where the encoder's offsets in [`MEDIA_LIBRARY`] are saved, so a start
/// after the first skips indexing the library.
const MEDIA_CACHE: &str = "stereo-media.txt";

/// Hooks the encoder from [`crate::prepare`], before Discord's threads run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>, home: &Path) {
   let _ = HOME.set(home.to_path_buf());
   let loaded = std::fs::read_to_string(conf_path(home))
      .map_or(Settings::DEFAULT, |text| Settings::parse(&text));
   *CURRENT
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner) = loaded;
   publish(&loaded);
   filters::at_start(home, loaded.unfiltered);
   let on = loaded.stereo || loaded.lossless;
   match crate::located::get("opus::encoder", || phoenix_sigs::locate::opus::encoder(ix)) {
      Ok(enc) => hook_encoder(image, &enc, on),
      Err(err) => media_library(home, &err, on),
   }
}

/// Hooks the four entry points, all or none.
fn hook_encoder(image: &Image<'static>, enc: &phoenix_sigs::locate::opus::Encoder, on: bool) {
   // SAFETY: runs before Discord's threads call into the encoder, and each
   // detour has its target's ABI.
   let hooked = unsafe {
      (
         crate::hook::<NewFn>(
            image,
            enc.new,
            new_detour as *const () as usize,
            "stereo: new",
         ),
         crate::hook::<CreateFn>(
            image,
            enc.create,
            create_detour as *const () as usize,
            "stereo: create",
         ),
         crate::hook::<CtlFn>(
            image,
            enc.ctl,
            ctl_detour as *const () as usize,
            "stereo: ctl",
         ),
         crate::hook::<EncodeFn>(
            image,
            enc.encode_float,
            encode_detour as *const () as usize,
            "stereo: encode",
         ),
      )
   };
   let (Some(new), Some(create), Some(ctl), Some(encode)) = hooked else {
      log::warn!("stereo: not every encoder hook went in, voice stays as Discord sends it");
      return;
   };
   let _ = ORIG_NEW.set(new);
   let _ = ORIG_CREATE.set(create);
   let _ = ORIG_CTL.set(ctl);
   let _ = ORIG_ENCODE.set(encode);
   HOOKED.store(true, Ordering::Release);
   log::info!(
      "stereo: hooked the Opus encoder in {}: new {:#x}, create {:#x}, ctl {:#x}, encode {:#x}, {}",
      image.file_name(),
      enc.new,
      enc.create,
      enc.ctl,
      enc.encode_float,
      if on { "on" } else { "off" }
   );
}

/// Discord 2.0: loads the media engine library now, so its encoder is hooked
/// before the voice engine first calls it, and keeps the engine in this
/// process while Stereo or Lossless is on.
#[cfg(windows)]
fn media_library(home: &Path, main_err: &str, on: bool) {
   use std::os::windows::ffi::OsStrExt as _;

   #[link(name = "kernel32")]
   unsafe extern "system" {
      fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
   }
   /// Resolves the library's own imports from its folder first.
   const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x8;

   let Some(path) = std::env::current_exe()
      .ok()
      .and_then(|exe| Some(exe.parent()?.join(MEDIA_LIBRARY)))
      .filter(|path| path.is_file())
   else {
      log::info!("stereo: {main_err}, voice stays as Discord sends it");
      return;
   };
   if on && std::env::var_os(MODE_VAR).is_none() {
      // SAFETY: runs from `prepare`, before Discord's threads read the
      // environment.
      unsafe { std::env::set_var(MODE_VAR, "in_process") };
      log::info!("stereo: voice engine runs inside Discord ({MODE_VAR}=in_process)");
   }
   let wide = path
      .as_os_str()
      .encode_wide()
      .chain(Some(0))
      .collect::<Vec<u16>>();
   // SAFETY: `wide` is a NUL-terminated path, and the library is Discord's
   // own, which its voice engine loads from this same file later.
   let module = unsafe {
      LoadLibraryExW(
         wide.as_ptr(),
         std::ptr::null_mut(),
         LOAD_WITH_ALTERED_SEARCH_PATH,
      )
   };
   if module.is_null() {
      log::warn!(
         "stereo: could not load {MEDIA_LIBRARY}: {}, voice stays as Discord sends it",
         std::io::Error::last_os_error()
      );
      return;
   }
   // SAFETY: the library was just loaded and is never freed, and nothing runs
   // its code before the hooks below go in.
   let Some(image) = unsafe { Image::loaded() }
      .into_iter()
      .find(|image| image.file_name().eq_ignore_ascii_case(MEDIA_LIBRARY))
   else {
      log::warn!("stereo: {MEDIA_LIBRARY} loaded but not listed, voice stays as Discord sends it");
      return;
   };
   let image: &'static Image<'static> = Box::leak(Box::new(image));
   let base = module as usize;
   let started = std::time::Instant::now();
   let enc = if let Some(enc) = media_offsets(home, &path, base) {
      enc
   } else {
      let ix = phoenix_sigs::index::Index::new(image, phoenix_sigs::index::Isa::HOST);
      match phoenix_sigs::locate::opus::encoder(&ix) {
         Ok(enc) => {
            save_media_offsets(home, &path, base, &enc);
            enc
         },
         Err(err) => {
            log::info!("stereo: {err} in {MEDIA_LIBRARY}, voice stays as Discord sends it");
            return;
         },
      }
   };
   log::info!(
      "stereo: found the encoder in {MEDIA_LIBRARY} in {:?}",
      started.elapsed()
   );
   hook_encoder(image, &enc, on);
}

#[cfg(not(windows))]
fn media_library(_home: &Path, main_err: &str, _on: bool) {
   log::info!("stereo: {main_err}, voice stays as Discord sends it");
}

/// The library file's size and write time, which change with every Discord
/// update.
fn media_stamp(path: &Path) -> Option<(u64, u64)> {
   let meta = std::fs::metadata(path).ok()?;
   let written = meta
      .modified()
      .ok()?
      .duration_since(std::time::UNIX_EPOCH)
      .ok()?
      .as_secs();
   Some((meta.len(), written))
}

/// The saved offsets moved to `base`, when they were saved for this file.
fn media_offsets(
   home: &Path,
   path: &Path,
   base: usize,
) -> Option<phoenix_sigs::locate::opus::Encoder> {
   let (size, written) = media_stamp(path)?;
   let text = std::fs::read_to_string(home.join(MEDIA_CACHE)).ok()?;
   let mut words = text.split_whitespace();
   if words.next()?.parse::<u64>().ok()? != size || words.next()?.parse::<u64>().ok()? != written {
      return None;
   }
   let mut next = || {
      let offset = usize::from_str_radix(words.next()?.trim_start_matches("0x"), 16).ok()?;
      base.checked_add(offset)
   };
   Some(phoenix_sigs::locate::opus::Encoder {
      new:          next()?,
      create:       next()?,
      ctl:          next()?,
      encode_float: next()?,
   })
}

fn save_media_offsets(
   home: &Path,
   path: &Path,
   base: usize,
   enc: &phoenix_sigs::locate::opus::Encoder,
) {
   let Some((size, written)) = media_stamp(path) else {
      return;
   };
   let text = format!(
      "{size} {written} {:#x} {:#x} {:#x} {:#x}\n",
      enc.new.wrapping_sub(base),
      enc.create.wrapping_sub(base),
      enc.ctl.wrapping_sub(base),
      enc.encode_float.wrapping_sub(base)
   );
   if let Err(err) = std::fs::write(home.join(MEDIA_CACHE), text) {
      log::warn!("stereo: could not save {MEDIA_CACHE}: {err}");
   }
}


/// Discord's own voice filters. Unfiltered puts Discord's input profile on
/// Studio, which has noise suppression, echo cancelling and auto gain off,
/// and keeps what the filters were in Sunbird's home so turning Unfiltered
/// off puts them back. Discord reads `device_prefs.json` once at start and
/// writes its copy back while it runs, so the file is set before Discord
/// reads it and the profile is switched live through Discord's own command.
pub mod filters {
   use std::path::{
      Path,
      PathBuf,
   };

   use serde_json::{
      Map,
      Value,
   };

   const PREFS: &str = "device_prefs.json";
   /// Discord 2.0's voice settings, a JSON object stored as a string.
   const PREFERENCES: &str = "libdiscord.voice.preferences";
   const INPUT_MODE: &str = "libdiscord.voice.input_mode";
   /// The older desktop copy, kept in step so either reader agrees.
   const DESKTOP: &str = "desktop.voice";
   /// Discord's filters as they were before Unfiltered, in Sunbird's home.
   const SNAPSHOT: &str = "voice-filters.json";
   /// The input profile with noise suppression, echo cancelling and auto
   /// gain off.
   pub const STUDIO: &str = "studio";
   /// Discord's default profile, put back when nothing older is known.
   pub const STANDARD: &str = "voice_isolation";
   const PROCESSING: [&str; 4] = [
      "echo_cancellation",
      "noise_suppression",
      "noise_cancellation",
      "automatic_gain_control",
   ];

   /// Discord's input profile and filters, each filter only when it was set.
   #[derive(Clone, Debug, PartialEq, Eq)]
   pub struct Snapshot {
      pub profile:       String,
      pub processing:    [Option<bool>; 4],
      pub vad_use_krisp: Option<bool>,
   }

   impl Snapshot {
      /// Unfiltered: Studio, every filter off and Krisp's voice detection off.
      #[must_use]
      pub fn unfiltered() -> Self {
         Self {
            profile:       STUDIO.to_owned(),
            processing:    [Some(false); 4],
            vad_use_krisp: Some(false),
         }
      }

      /// The filters `prefs` holds. A profile already on Studio counts as
      /// Discord's default, so Unfiltered off never puts Studio back.
      #[must_use]
      pub fn of(prefs: &Map<String, Value>) -> Self {
         let voice = inner(prefs, PREFERENCES).unwrap_or_default();
         let profile = voice
            .get("input_profile")
            .and_then(Value::as_str)
            .filter(|profile| *profile != STUDIO)
            .unwrap_or(STANDARD)
            .to_owned();
         let block = voice.get("processing").and_then(Value::as_object);
         Self {
            profile,
            processing: PROCESSING.map(|key| block.and_then(|b| b.get(key)).and_then(Value::as_bool)),
            vad_use_krisp: voice
               .get("input_mode")
               .and_then(|mode| mode.get("vad_use_krisp"))
               .and_then(Value::as_bool),
         }
      }

      fn to_json(&self) -> String {
         let mut processing = Map::new();
         for (key, on) in PROCESSING.iter().zip(self.processing) {
            if let Some(on) = on {
               processing.insert((*key).to_owned(), Value::Bool(on));
            }
         }
         let mut out = Map::new();
         out.insert("input_profile".to_owned(), Value::String(self.profile.clone()));
         out.insert("processing".to_owned(), Value::Object(processing));
         if let Some(vad) = self.vad_use_krisp {
            out.insert("vad_use_krisp".to_owned(), Value::Bool(vad));
         }
         Value::Object(out).to_string()
      }

      fn from_json(text: &str) -> Option<Self> {
         let Value::Object(map) = serde_json::from_str::<Value>(text).ok()? else {
            return None;
         };
         let block = map.get("processing").and_then(Value::as_object);
         Some(Self {
            profile:       map.get("input_profile")?.as_str()?.to_owned(),
            processing:    PROCESSING.map(|key| block.and_then(|b| b.get(key)).and_then(Value::as_bool)),
            vad_use_krisp: map.get("vad_use_krisp").and_then(Value::as_bool),
         })
      }
   }

   /// The profile `prefs` holds now.
   fn profile_of(prefs: &Map<String, Value>) -> Option<String> {
      inner(prefs, PREFERENCES)?
         .get("input_profile")?
         .as_str()
         .map(str::to_owned)
   }

   /// `prefs` set to `snap`, and whether anything changed.
   #[must_use]
   pub fn write(prefs: &mut Map<String, Value>, snap: &Snapshot) -> bool {
      let mut changed = false;
      edit_inner(prefs, PREFERENCES, |voice| {
         changed |= set_str(voice, "input_profile", &snap.profile);
         if snap.processing.iter().any(Option::is_some)
            && let Some(block) = voice
               .entry("processing")
               .or_insert_with(|| Value::Object(Map::new()))
               .as_object_mut()
         {
            for (key, on) in PROCESSING.iter().zip(snap.processing) {
               if let Some(on) = on {
                  changed |= set_bool(block, key, on);
               }
            }
         }
         if let Some(vad) = snap.vad_use_krisp
            && let Some(mode) = voice
               .entry("input_mode")
               .or_insert_with(|| Value::Object(Map::new()))
               .as_object_mut()
         {
            changed |= set_bool(mode, "vad_use_krisp", vad);
         }
      });
      if let Some(vad) = snap.vad_use_krisp {
         edit_inner(prefs, INPUT_MODE, |mode| {
            changed |= set_bool(mode, "vad_use_krisp", vad);
         });
      }
      edit_inner(prefs, DESKTOP, |voice| {
         if voice.contains_key("input_profile") {
            changed |= set_str(voice, "input_profile", &snap.profile);
         }
         for (key, on) in PROCESSING.iter().zip(snap.processing) {
            if let Some(on) = on
               && voice.contains_key(*key)
            {
               changed |= set_bool(voice, key, on);
            }
         }
      });
      changed
   }

   fn set_bool(map: &mut Map<String, Value>, key: &str, on: bool) -> bool {
      if map.get(key).and_then(Value::as_bool) == Some(on) {
         return false;
      }
      map.insert(key.to_owned(), Value::Bool(on));
      true
   }

   fn set_str(map: &mut Map<String, Value>, key: &str, value: &str) -> bool {
      if map.get(key).and_then(Value::as_str) == Some(value) {
         return false;
      }
      map.insert(key.to_owned(), Value::String(value.to_owned()));
      true
   }

   /// The object stored as a JSON string under `key`.
   fn inner(prefs: &Map<String, Value>, key: &str) -> Option<Map<String, Value>> {
      let Value::String(text) = prefs.get(key)? else {
         return None;
      };
      match serde_json::from_str::<Value>(text).ok()? {
         Value::Object(map) => Some(map),
         _ => None,
      }
   }

   /// Runs `edit` on the object stored as a JSON string under `key`.
   fn edit_inner(prefs: &mut Map<String, Value>, key: &str, edit: impl FnOnce(&mut Map<String, Value>)) {
      let Some(mut voice) = inner(prefs, key) else {
         return;
      };
      edit(&mut voice);
      if let Ok(text) = serde_json::to_string(&Value::Object(voice)) {
         prefs.insert(key.to_owned(), Value::String(text));
      }
   }

   fn prefs_path(home: &Path) -> Option<PathBuf> {
      Some(home.parent()?.join(PREFS))
   }

   fn backup_path(home: &Path) -> Option<PathBuf> {
      Some(home.parent()?.join(format!("{PREFS}.sunbird-bak")))
   }

   fn read_prefs(path: &Path) -> Option<(Vec<u8>, Map<String, Value>)> {
      let bytes = std::fs::read(path).ok()?;
      match serde_json::from_slice::<Value>(&bytes).ok()? {
         Value::Object(prefs) => Some((bytes, prefs)),
         _ => None,
      }
   }

   /// Writes `prefs` over Discord's file, first keeping one copy of the file
   /// as it was before Sunbird ever changed it.
   fn write_prefs(home: &Path, before: &[u8], prefs: Map<String, Value>) -> std::io::Result<()> {
      let (Some(path), Some(backup)) = (prefs_path(home), backup_path(home)) else {
         return Ok(());
      };
      if !backup.exists() {
         std::fs::write(&backup, before)?;
      }
      let text = serde_json::to_string_pretty(&Value::Object(prefs)).map_err(std::io::Error::other)?;
      let tmp = path.with_extension("json.sunbird-tmp");
      std::fs::write(&tmp, text)?;
      std::fs::rename(&tmp, &path)
   }

   fn load_snapshot(home: &Path) -> Option<Snapshot> {
      Snapshot::from_json(&std::fs::read_to_string(home.join(SNAPSHOT)).ok()?)
   }

   /// The filters from before Unfiltered, saved the first time Unfiltered turns
   /// them off: from the copy of Discord's file kept before Sunbird first
   /// changed it, else from `prefs`.
   fn keep_snapshot(home: &Path, prefs: &Map<String, Value>) -> Snapshot {
      if let Some(snap) = load_snapshot(home) {
         return snap;
      }
      let snap = backup_path(home)
         .and_then(|path| read_prefs(&path))
         .map_or_else(|| Snapshot::of(prefs), |(_, before)| Snapshot::of(&before));
      if let Err(err) = std::fs::write(home.join(SNAPSHOT), snap.to_json()) {
         log::warn!("stereo: could not save {SNAPSHOT}: {err}");
      }
      snap
   }

   /// Sets Discord's file before Discord reads it: Unfiltered on turns the
   /// filters off, Unfiltered off puts back the ones it turned off, once.
   pub fn at_start(home: &Path, unfiltered: bool) {
      let Some((before, mut prefs)) = prefs_path(home).and_then(|path| read_prefs(&path)) else {
         log::info!("stereo: no readable {PREFS} yet, Discord's voice filters stay as they are");
         return;
      };
      let (changed, said) = if unfiltered {
         let was = keep_snapshot(home, &prefs);
         (
            write(&mut prefs, &Snapshot::unfiltered()),
            format!("off for Unfiltered, input profile {STUDIO} (was {})", was.profile),
         )
      } else {
         let Some(snap) = load_snapshot(home) else { return };
         let _ = std::fs::remove_file(home.join(SNAPSHOT));
         if profile_of(&prefs).as_deref() != Some(STUDIO) {
            return;
         }
         (
            write(&mut prefs, &snap),
            format!("back as before Unfiltered, input profile {}", snap.profile),
         )
      };
      if !changed {
         log::info!("stereo: Discord's voice filters already {said}");
         return;
      }
      match write_prefs(home, &before, prefs) {
         Ok(()) => log::info!("stereo: Discord's voice filters {said}"),
         Err(err) => log::warn!("stereo: could not set Discord's voice filters: {err}"),
      }
   }

   /// Unfiltered turned on or off while Discord runs: switches the input
   /// profile now. Runs on a thread of its own, since Discord's command runner
   /// must not be called under the page's lock.
   pub fn switch_live(home: PathBuf, on: bool) {
      let spawned = std::thread::Builder::new()
         .name("sunbird-voice-profile".to_owned())
         .spawn(move || {
            let profile = if on {
               if let Some((_, prefs)) = prefs_path(&home).and_then(|path| read_prefs(&path)) {
                  keep_snapshot(&home, &prefs);
               }
               STUDIO.to_owned()
            } else {
               load_snapshot(&home).map_or_else(|| STANDARD.to_owned(), |snap| snap.profile)
            };
            let was = phoenix_runtime::discord::command("voice_input_profile", "{}")
               .unwrap_or_else(|err| err.to_string());
            let args = serde_json::json!({ "profile": profile }).to_string();
            match phoenix_runtime::discord::command("set_voice_input_profile", &args) {
               Ok(_) => log::info!("stereo: input profile {profile} (was {was})"),
               Err(err) => log::warn!("stereo: could not set the input profile to {profile}: {err}"),
            }
         });
      if let Err(err) = spawned {
         log::warn!("stereo: could not switch the input profile: {err}");
      }
   }

   #[cfg(test)]
   mod tests {
      use super::*;

      const VOICE: &str = r#"{"input_profile":"custom","input_mode":{"vad_use_krisp":true,"ptt_release_delay_ms":20},"processing":{"echo_cancellation":true,"noise_suppression":false,"noise_cancellation":true,"automatic_gain_control":true},"qos":false}"#;

      fn prefs() -> Map<String, Value> {
         let mut prefs = Map::new();
         prefs.insert(PREFERENCES.into(), Value::String(VOICE.into()));
         prefs.insert(INPUT_MODE.into(), Value::String(r#"{"vad_use_krisp":true}"#.into()));
         prefs.insert(
            DESKTOP.into(),
            Value::String(r#"{"input_profile":"custom","echo_cancellation":true}"#.into()),
         );
         prefs.insert("other".into(), Value::String("kept".into()));
         prefs
      }

      fn inner_of(prefs: &Map<String, Value>, key: &str) -> Value {
         Value::Object(inner(prefs, key).unwrap_or_default())
      }

      #[test]
      fn unfiltered_turns_every_filter_off_and_keeps_the_rest() {
         let mut prefs = prefs();
         assert!(write(&mut prefs, &Snapshot::unfiltered()));
         let voice = inner_of(&prefs, PREFERENCES);
         assert_eq!(voice["input_profile"], STUDIO);
         for key in PROCESSING {
            assert_eq!(voice["processing"][key], Value::Bool(false), "{key}");
         }
         assert_eq!(voice["input_mode"]["vad_use_krisp"], Value::Bool(false));
         assert_eq!(voice["input_mode"]["ptt_release_delay_ms"], 20);
         assert_eq!(voice["qos"], Value::Bool(false));
         assert_eq!(inner_of(&prefs, INPUT_MODE)["vad_use_krisp"], Value::Bool(false));
         let desktop = inner_of(&prefs, DESKTOP);
         assert_eq!(desktop["input_profile"], STUDIO);
         assert_eq!(desktop["echo_cancellation"], Value::Bool(false));
         assert!(desktop.get("noise_suppression").is_none(), "only keys Discord wrote");
         assert_eq!(prefs["other"], "kept");
         assert!(!write(&mut prefs, &Snapshot::unfiltered()), "a second pass changes nothing");
      }

      #[test]
      fn unfiltered_off_puts_the_old_filters_back() {
         let mut prefs = prefs();
         let was = Snapshot::of(&prefs);
         assert_eq!(was.profile, "custom");
         assert_eq!(was.processing, [Some(true), Some(false), Some(true), Some(true)]);
         assert_eq!(was.vad_use_krisp, Some(true));
         assert_eq!(Snapshot::from_json(&was.to_json()), Some(was.clone()));
         assert!(write(&mut prefs, &Snapshot::unfiltered()));
         assert_eq!(profile_of(&prefs).as_deref(), Some(STUDIO));
         assert!(write(&mut prefs, &was));
         assert_eq!(Snapshot::of(&prefs), was);
         for key in [PREFERENCES, INPUT_MODE, DESKTOP] {
            assert_eq!(inner_of(&prefs, key), inner_of(&self::prefs(), key), "{key}");
         }
      }

      #[test]
      fn a_studio_profile_is_never_kept_as_the_old_one() {
         let mut prefs = Map::new();
         prefs.insert(
            PREFERENCES.into(),
            Value::String(r#"{"input_profile":"studio"}"#.into()),
         );
         assert_eq!(Snapshot::of(&prefs).profile, STANDARD);
         assert_eq!(Snapshot::of(&Map::new()).profile, STANDARD);
      }

      #[test]
      fn start_switches_the_file_and_back() {
         let dir = std::env::temp_dir().join(format!("sunbird-voice-test-{}", std::process::id()));
         let home = dir.join("sunbird");
         std::fs::create_dir_all(&home).expect("a temp folder");
         let file = dir.join(PREFS);
         let original = serde_json::to_string_pretty(&Value::Object(prefs())).expect("json");
         std::fs::write(&file, &original).expect("the prefs file");

         at_start(&home, true);
         let (_, now) = read_prefs(&file).expect("still JSON");
         assert_eq!(profile_of(&now).as_deref(), Some(STUDIO));
         assert!(home.join(SNAPSHOT).is_file());
         assert!(backup_path(&home).is_some_and(|b| b.is_file()));

         at_start(&home, false);
         let (_, back) = read_prefs(&file).expect("still JSON");
         assert_eq!(Snapshot::of(&back), Snapshot::of(&prefs()));
         assert!(!home.join(SNAPSHOT).exists());
         let _ = std::fs::remove_dir_all(&dir);
      }
   }
}

/// The section in Voice & Video, above Discord's Mic Test: Stereo, Lossless
/// and a More fold for the rest.
pub mod ui {
   use std::{
      ffi::c_void,
      ptr,
      sync::atomic::{
         AtomicBool,
         Ordering,
      },
   };

   use super::{
      GAIN_MAX_DB,
      GAIN_MIN_DB,
      Settings,
      current,
      set,
      step_bitrate,
   };
   use crate::gpui::{
      BtnSize,
      BtnVariant,
      RawDiv,
      RcFnVtbl,
      W_FULL,
      build_raw_button,
      build_raw_switch,
      gpui_px,
      h_row,
      push_div,
      push_raw_button,
      style_div,
      text_block,
      v_stack,
   };

   /// The wrapper around Discord's Mic Test, which the section goes into.
   pub const ANCHOR: &[u8] = b"mic-test-wrap";
   const FLEX_WRAP: u8 = 1;
   /// Whether More is open. Not saved: the page opens folded.
   static MORE: AtomicBool = AtomicBool::new(false);
   /// Whether our Mic Test switch started Discord's mic test.
   static MIC_TEST: AtomicBool = AtomicBool::new(false);

   #[derive(Clone, Copy, Debug, PartialEq, Eq)]
   #[repr(u8)]
   enum Control {
      Stereo,
      Lossless,
      Unfiltered,
      MicTest,
      Buttons,
      Verbose,
      Bitrate,
      Gain,
      All,
      More,
   }

   const CONTROLS: [Control; 10] = [
      Control::Stereo,
      Control::Lossless,
      Control::Unfiltered,
      Control::MicTest,
      Control::Buttons,
      Control::Verbose,
      Control::Bitrate,
      Control::Gain,
      Control::All,
      Control::More,
   ];

   const DOWN: u64 = 0;
   const UP: u64 = 1;
   const RESET: u64 = 2;

   const fn action(control: Control, op: u64) -> u64 {
      ((control as u64) << 8) | op
   }

   const fn flag(s: &mut Settings, control: Control) -> Option<&mut bool> {
      Some(match control {
         Control::Stereo => &mut s.stereo,
         Control::Lossless => &mut s.lossless,
         Control::Unfiltered => &mut s.unfiltered,
         Control::Buttons => &mut s.buttons,
         Control::Verbose => &mut s.verbose,
         _ => return None,
      })
   }

   fn control_of(id: u64) -> Option<Control> {
      CONTROLS.into_iter().find(|&c| c as u64 == id >> 8)
   }

   /// `s` after `op` on the number `control`.
   fn stepped(mut s: Settings, control: Control, op: u64) -> Settings {
      let d = Settings::DEFAULT;
      let by: i8 = if op == UP { 1 } else { -1 };
      match (control, op) {
         (Control::Bitrate, RESET) => s.bitrate_kbps = d.bitrate_kbps,
         (Control::Bitrate, _) => s.bitrate_kbps = step_bitrate(s.bitrate_kbps, isize::from(by)),
         (Control::Gain, RESET) => s.gain_db = d.gain_db,
         (Control::Gain, _) => s.gain_db = s.gain_db.saturating_add(by),
         (Control::All, _) => s = d,
         _ => {},
      }
      s.clamped()
   }

   /// Opens or folds More and redraws the page.
   fn toggle_more() {
      MORE.fetch_xor(true, Ordering::Relaxed);
      crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::Settings]);
   }

   /// Starts or stops Discord's own mic test, which plays the captured mic
   /// through the speakers. Discord's command runner must not run on the UI
   /// thread, so it runs on a thread of its own.
   fn mic_test(on: bool) {
      let was = MIC_TEST.swap(on, Ordering::Relaxed);
      let args = if on {
         r#"{"enabled":true}"#
      } else {
         r#"{"enabled":false}"#
      };
      let spawned = std::thread::Builder::new()
         .name("sunbird-mic-test".to_owned())
         .spawn(move || {
            match phoenix_runtime::discord::command("set_mic_test", args) {
               Ok(_) => log::info!("stereo: mic test {}", if on { "on" } else { "off" }),
               Err(err) => {
                  MIC_TEST.store(was, Ordering::Relaxed);
                  log::warn!("stereo: could not switch the mic test: {err}");
               },
            }
            crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::Settings]);
         });
      if let Err(err) = spawned {
         MIC_TEST.store(was, Ordering::Relaxed);
         log::warn!("stereo: could not start the mic test thread: {err}");
      }
   }

   unsafe fn switch_changed(
      self_ptr: *const u64,
      checked: u8,
      _window: *mut c_void,
      _app: *mut c_void,
   ) {
      if self_ptr.is_null() {
         return;
      }
      let _ = std::panic::catch_unwind(|| {
         // SAFETY: `self_ptr` points to `RcInner.action_id`.
         let id = unsafe { *self_ptr };
         let Some(control) = control_of(id) else {
            return;
         };
         if control == Control::MicTest {
            mic_test(checked != 0);
            return;
         }
         let mut s = current();
         if let Some(value) = flag(&mut s, control) {
            *value = checked != 0;
            set(s);
         }
      });
   }

   unsafe extern "C" fn button_pressed(
      self_ptr: *const u64,
      _event: *const c_void,
      _window: *mut c_void,
      _app: *mut c_void,
   ) {
      if self_ptr.is_null() {
         return;
      }
      let _ = std::panic::catch_unwind(|| {
         // SAFETY: `self_ptr` points to `RcInner.action_id`.
         let id = unsafe { *self_ptr };
         match control_of(id) {
            Some(Control::More) => toggle_more(),
            Some(control) => set(stepped(current(), control, id & 0xFF)),
            None => {},
         }
      });
   }

   static SWITCH_VTBL: RcFnVtbl = RcFnVtbl::for_u64(switch_changed as *const c_void);
   static BUTTON_VTBL: RcFnVtbl = RcFnVtbl::for_u64(button_pressed as *const c_void);

   fn button(row: RawDiv, id: &str, label: &str, action_id: u64) -> RawDiv {
      match build_raw_button(
         id,
         label,
         BtnVariant::Secondary,
         BtnSize::Small,
         &raw const BUTTON_VTBL,
         action_id,
      ) {
         Some(btn) => push_raw_button(row, btn),
         None => row,
      }
   }

   /// A switch row: its label, the line under it and whether it is on.
   fn switch(section: RawDiv, control: Control, id: &str, text: (&str, &str), checked: bool) -> RawDiv {
      match build_raw_switch(
         id,
         text.0,
         Some(text.1),
         checked,
         &raw const SWITCH_VTBL,
         action(control, 0),
      ) {
         Some(row) => push_div(section, row),
         None => section,
      }
   }

   /// A number's label and value, then its −, + and reset buttons.
   fn number(section: RawDiv, control: Control, key: &str, label: &str, value: &str) -> RawDiv {
      let (Some(mut row), Some(text), Some(mut buttons)) = (
         h_row(8.0, true),
         text_block(label, value),
         h_row(6.0, false),
      ) else {
         return section;
      };
      style_div(&mut row, |s| s.length(s.at.size[0], W_FULL));
      row = push_div(row, text);
      for (op, sign, name) in [(DOWN, "−", "down"), (UP, "+", "up"), (RESET, "Reset", "reset")] {
         buttons = button(
            buttons,
            &format!("sunbird-voice-{key}-{name}"),
            sign,
            action(control, op),
         );
      }
      push_div(section, push_div(row, buttons))
   }

   fn note(section: RawDiv, title: &str, body: &str) -> RawDiv {
      match text_block(title, body) {
         Some(text) => push_div(section, text),
         None => section,
      }
   }

   /// The words under Lossless, which name the bitrate it holds.
   fn lossless_text(s: &Settings) -> String {
      format!(
         "{} kbps, constant, tuned for music at full band with quiet parts kept.",
         s.bitrate_kbps
      )
   }

   fn section() -> Option<RawDiv> {
      let s = current();
      let d = Settings::DEFAULT;
      let mut section = v_stack(12.0)?;
      style_div(&mut section, |st| {
         st.length(st.at.size[0], W_FULL);
         st.length(st.at.padding[2], gpui_px(16.0));
      });
      section = switch(
         section,
         Control::Stereo,
         "sunbird-voice-stereo",
         (
            "Stereo sound",
            "Sends your voice in two channels, left and right. Starts with your next call.",
         ),
         s.stereo,
      );
      section = switch(
         section,
         Control::Lossless,
         "sunbird-voice-lossless",
         ("Lossless audio", &lossless_text(&s)),
         s.lossless,
      );
      section = switch(
         section,
         Control::Unfiltered,
         "sunbird-voice-unfiltered",
         (
            "Unfiltered mic",
            "Turns Discord's noise suppression, echo cancelling, auto gain and Krisp off. The \
             Mic Test plays you back the same way.",
         ),
         s.unfiltered,
      );
      section = switch(
         section,
         Control::MicTest,
         "sunbird-voice-mic-test",
         (
            "Mic Test",
            "Plays your mic back through your speakers so you hear yourself. Stop it when you \
             are done.",
         ),
         MIC_TEST.load(Ordering::Relaxed),
      );
      if !super::ready() {
         section = note(
            section,
            "Voice encoder not found",
            "This Discord build's encoder was not found, so stereo and the bitrate stay as \
             Discord sends them. Unfiltered still turns Discord's filters off.",
         );
      }
      let open = MORE.load(Ordering::Relaxed);
      if let Some(row) = h_row(8.0, false) {
         let label = if open { "Fewer options" } else { "More options" };
         section = push_div(
            section,
            button(row, "sunbird-voice-more", label, action(Control::More, 0)),
         );
      }
      if !open {
         return Some(section);
      }
      let mark = |differs: bool| if differs { "" } else { ", default" };
      section = number(
         section,
         Control::Bitrate,
         "bitrate",
         "Lossless bitrate",
         &format!(
            "{} kbps{}",
            s.bitrate_kbps,
            mark(s.bitrate_kbps != d.bitrate_kbps)
         ),
      );
      section = number(
         section,
         Control::Gain,
         "gain",
         "Mic gain",
         &format!(
            "{:+} dB, {GAIN_MIN_DB} to +{GAIN_MAX_DB}{}",
            s.gain_db,
            mark(s.gain_db != d.gain_db)
         ),
      );
      section = switch(
         section,
         Control::Buttons,
         "sunbird-voice-buttons",
         (
            "Buttons by your name",
            "Stereo and Lossless as buttons next to Mute and Deafen, at the bottom left.",
         ),
         s.buttons,
      );
      section = switch(
         section,
         Control::Verbose,
         "sunbird-voice-verbose",
         (
            "Stats in the log",
            "Writes your levels and the bitrate to Sunbird's log every 5 seconds.",
         ),
         s.verbose,
      );
      section = note(
         section,
         "From Phoenix Stereo",
         "Stereo and the encoder settings come from Phoenix Stereo by Zak (99f9).",
      );
      let Some(row) = h_row(8.0, false) else {
         return Some(section);
      };
      Some(push_div(
         section,
         button(
            row,
            "sunbird-voice-reset-all",
            "Reset all",
            action(Control::All, RESET),
         ),
      ))
   }

   /// Puts the section first in the Mic Test wrapper, on a line of its own.
   pub fn join(wrap: *mut RawDiv) {
      let Some(ours) = section() else { return };
      // SAFETY: `wrap` holds the div `Div::id` just returned, and gets back
      // the div it becomes.
      let mut div = unsafe { ptr::read(wrap) };
      style_div(&mut div, |s| s.set(s.at.flex_wrap, FLEX_WRAP));
      // SAFETY: as above.
      unsafe { ptr::write(wrap, push_div(div, ours)) };
   }

   #[cfg(test)]
   mod tests {
      use super::*;

      #[test]
      fn steps_hold_at_the_ends() {
         let top = stepped(Settings::DEFAULT, Control::Bitrate, UP);
         assert_eq!(top.bitrate_kbps, 510);
         let down = stepped(top, Control::Bitrate, DOWN);
         assert_eq!(down.bitrate_kbps, 448);
         let reset = stepped(down, Control::Bitrate, RESET);
         assert_eq!(reset.bitrate_kbps, 510);
         let mut s = Settings::DEFAULT;
         for _ in 0..60 {
            s = stepped(s, Control::Gain, UP);
         }
         assert_eq!(s.gain_db, GAIN_MAX_DB);
      }

      #[test]
      fn reset_all_puts_every_default_back() {
         let s = Settings {
            stereo:       false,
            lossless:     false,
            unfiltered:   false,
            buttons:      false,
            bitrate_kbps: 128,
            gain_db:      6,
            verbose:      true,
         };
         assert_eq!(stepped(s, Control::All, RESET), Settings::DEFAULT);
      }

      #[test]
      fn every_action_finds_its_control() {
         for control in CONTROLS {
            for op in [DOWN, UP, RESET] {
               assert_eq!(control_of(action(control, op)), Some(control));
            }
         }
         let mut s = Settings::DEFAULT;
         for control in [
            Control::Stereo,
            Control::Lossless,
            Control::Unfiltered,
            Control::Buttons,
            Control::Verbose,
         ] {
            assert!(flag(&mut s, control).is_some(), "{control:?} is a switch");
         }
         assert!(flag(&mut s, Control::More).is_none());
         assert!(flag(&mut s, Control::MicTest).is_none());
         assert!(lossless_text(&s).starts_with("510 kbps"));
      }
   }
}

/// Stereo and Lossless as buttons in the account row at the foot of the
/// channel list, beside Mute and Deafen, lit while on.
pub mod buttons {
   use std::sync::OnceLock;

   use super::{
      Settings,
      current,
      set,
   };
   use crate::composer::buttons::{
      BUILTIN,
      Button,
   };

   pub const STEREO: u64 = BUILTIN | 1;
   pub const LOSSLESS: u64 = BUILTIN | 2;
   /// Discord's blurple, the tint a plugin button takes while on.
   const ACCENT: u32 = 0xFF58_65F2;

   const STEREO_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 18v-6a9 9 0 0 1 18 0v6"/><path d="M21 19a2 2 0 0 1-2 2h-1a2 2 0 0 1-2-2v-3a2 2 0 0 1 2-2h3zM3 19a2 2 0 0 0 2 2h1a2 2 0 0 0 2-2v-3a2 2 0 0 0-2-2H3z"/></svg>"#;
   const LOSSLESS_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12h2M6 8v8M10 4v16M14 7v10M18 10v4M21 12h1"/></svg>"#;

   /// `svg`'s asset path, filed once icons can be drawn.
   fn icon(svg: &'static str, cache: &'static OnceLock<&'static str>) -> Option<&'static str> {
      if let Some(path) = cache.get() {
         return Some(*path);
      }
      let path = crate::icons::register(svg)?;
      Some(*cache.get_or_init(|| path))
   }

   fn one(id: u64, name: &str, on: bool, svg: &'static str, cache: &'static OnceLock<&'static str>) -> Button {
      Button {
         id,
         label: format!("{name} is {}", if on { "on" } else { "off" }),
         tint: on.then_some(ACCENT),
         background: None,
         icon: icon(svg, cache),
      }
   }

   /// The buttons to draw, none while they are switched off under More.
   #[must_use]
   pub fn account() -> Vec<Button> {
      static STEREO_ICON: OnceLock<&'static str> = OnceLock::new();
      static LOSSLESS_ICON: OnceLock<&'static str> = OnceLock::new();
      let s = current();
      if !s.buttons {
         return Vec::new();
      }
      vec![
         one(STEREO, "Stereo sound", s.stereo, STEREO_SVG, &STEREO_ICON),
         one(LOSSLESS, "Lossless audio", s.lossless, LOSSLESS_SVG, &LOSSLESS_ICON),
      ]
   }

   /// `s` after the button `id` is pressed.
   #[must_use]
   pub const fn toggled(mut s: Settings, id: u64) -> Settings {
      match id {
         STEREO => s.stereo = !s.stereo,
         LOSSLESS => s.lossless = !s.lossless,
         _ => {},
      }
      s
   }

   /// Runs on the composer's worker thread, off the render.
   pub fn pressed(id: u64) {
      set(toggled(current(), id));
   }

   #[cfg(test)]
   mod tests {
      use super::*;

      #[test]
      fn each_button_flips_its_own_switch() {
         let d = Settings::DEFAULT;
         let s = toggled(d, STEREO);
         assert!(!s.stereo && s.lossless);
         let s = toggled(s, LOSSLESS);
         assert!(!s.stereo && !s.lossless);
         assert_eq!(toggled(toggled(s, STEREO), LOSSLESS), d);
         assert_eq!(toggled(d, BUILTIN | 99), d);
         assert_eq!(STEREO & phoenix_runtime::wasm::OWNED, 0, "never taken for a plugin's");
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   const ON: Picked = Picked {
      stereo:       true,
      lossless:     true,
      bitrate_kbps: 510,
   };

   /// What Discord itself asks of a voice encoder.
   const DISCORD: [i32; CTLS.len()] = [64_000, 1, 1, OPUS_AUTO, OPUS_AUTO, 3001, 1103, OPUS_AUTO, 5, 16];

   fn picks(p: Picked, channels: u8) -> [i32; CTLS.len()] {
      std::array::from_fn(|at| pick(at, channels, DISCORD[at], p))
   }

   #[test]
   fn stereo_and_lossless_reach_the_encoder() {
      let [bitrate, vbr, dtx, channels, mode, signal, max_band, band, complexity, lsb] = picks(ON, 2);
      assert_eq!(channels, 2, "two channels forced");
      assert_eq!(bitrate, 510_000, "the picked bitrate in bits per second");
      assert_eq!((vbr, dtx), (0, 0), "constant bitrate, no silence gaps");
      assert_eq!(mode, MODE_CELT_ONLY);
      assert_eq!(signal, SIGNAL_MUSIC);
      assert_eq!((max_band, band), (BANDWIDTH_FULLBAND, BANDWIDTH_FULLBAND));
      assert_eq!((complexity, lsb), (10, 24));
      assert_eq!(stereo_arg(true, 0x1200), 0x1201, "the constructor asks for stereo");
      let low = Picked {
         bitrate_kbps: 128,
         ..ON
      };
      assert_eq!(pick(0, 2, 64_000, low), 128_000);
   }

   #[test]
   fn switches_off_leave_discords_values() {
      let off = Picked {
         stereo:       false,
         lossless:     false,
         bitrate_kbps: 510,
      };
      assert_eq!(picks(off, 2), DISCORD);
      assert_eq!(stereo_arg(false, 0x1200), 0x1200);
      let stereo_only = Picked {
         lossless: false,
         ..ON
      };
      let mut want = DISCORD;
      want[3] = 2;
      assert_eq!(picks(stereo_only, 2), want, "stereo alone keeps Discord's bitrate");
      let lossless_only = Picked {
         stereo: false,
         ..ON
      };
      assert_eq!(picks(lossless_only, 2)[3], OPUS_AUTO, "Stereo off never forces two");
      assert_eq!(picks(ON, 1)[3], OPUS_AUTO, "a mono encoder is never forced");
   }

   #[test]
   fn settings_reach_the_hooks() {
      let s = Settings {
         bitrate_kbps: 320,
         ..Settings::DEFAULT
      };
      publish(&s);
      let p = Picked::now();
      assert!(p.stereo && p.lossless);
      assert_eq!(pick(0, 2, 64_000, p), 320_000);
      assert_eq!(pick(3, 2, OPUS_AUTO, p), 2);
      publish(&Settings::DEFAULT);
   }

   #[test]
   fn conf_round_trips() {
      let s = Settings {
         stereo:       false,
         lossless:     true,
         unfiltered:   false,
         buttons:      false,
         bitrate_kbps: 128,
         gain_db:      -6,
         verbose:      true,
      };
      assert_eq!(Settings::parse(&s.render()), s);
      assert_eq!(
         Settings::parse("bitrate_kbps=999\ngain_db=90\n").bitrate_kbps,
         510
      );
      assert_eq!(Settings::parse("garbage\n=\n"), Settings::DEFAULT);
   }

   #[test]
   fn an_old_conf_still_reads() {
      let old = "enabled=1\nstereo=1\ncapture_channels=2\nbitrate_kbps=510\ncbr=1\ncelt_only=1\n\
                 music=1\nfullband=1\nno_dtx=1\ncomplexity=10\nlsb_depth=24\ngain_db=0\n\
                 stereo_guard=1\nraw_pcm=1\nverbose=0\nmanage_filters=1\necho=0\nnoise=0\n";
      assert_eq!(Settings::parse(old), Settings::DEFAULT);
      let off = Settings::parse("enabled=0\nstereo=1\n");
      assert!(!off.stereo && !off.lossless && !off.unfiltered);
      let quiet = Settings::parse("lossless=0\n");
      assert!(!quiet.lossless && !quiet.unfiltered, "Unfiltered follows Lossless");
      let split = Settings::parse("lossless=1\nunfiltered=0\n");
      assert!(split.lossless && !split.unfiltered);
   }

   #[test]
   fn limiter_never_passes_one() {
      assert!((soft_limit(0.5) - 0.5).abs() < f32::EPSILON);
      assert!(soft_limit(4.0) <= 1.0 && soft_limit(-4.0) >= -1.0);
      assert!((db_to_linear(0) - 1.0).abs() < f32::EPSILON);
      assert!((db_to_linear(20) - 10.0).abs() < 1.0e-4);
   }
}
