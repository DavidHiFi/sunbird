//! Stereo voice, from Phoenix Stereo by Zak (99f9, <https://github.com/99f9>).
//!
//! Discord builds its voice encoder mono. This makes the media engine's Opus
//! constructor ask for two channels, keeps every `opus_encoder_ctl` Discord
//! sends to that encoder on the values picked in Voice & Video, and scales
//! the samples by the chosen gain before they are encoded. Discord's own
//! values are kept per encoder, so turning the master switch off mid-call
//! puts them back.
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
#[cfg(windows)]
type CtlFn = unsafe extern "C" fn(*mut c_void, i32, usize, usize) -> i32;
/// `opus_encoder_ctl(st, request, ...)`. Called as variadic, since System V
/// callers set `al` to the vector registers used; its detour takes the same
/// integer registers as two plain arguments.
#[cfg(not(windows))]
type CtlFn = unsafe extern "C" fn(*mut c_void, i32, ...) -> i32;
/// `opus_encode_float(st, pcm, frame_size, data, max_data_bytes)`.
type EncodeFn = unsafe extern "C" fn(*mut c_void, *const f32, i32, *mut u8, i32) -> i32;

static ORIG_NEW: OnceLock<NewFn> = OnceLock::new();
static ORIG_CREATE: OnceLock<CreateFn> = OnceLock::new();
static ORIG_CTL: OnceLock<CtlFn> = OnceLock::new();
/// `opus_encoder_ctl`'s entry, which Discord's own calls reach through their
/// slot detour while [`CTL_SLOT`] holds.
static CTL_ENTRY: AtomicUsize = AtomicUsize::new(0);
/// Whether Discord's own ctl calls come through [`ctl_slot_detour`], so the
/// entry detour sees only other callers (a plugin's native library).
static CTL_SLOT: AtomicBool = AtomicBool::new(false);
static ORIG_ENCODE: OnceLock<EncodeFn> = OnceLock::new();
static HOOKED: AtomicBool = AtomicBool::new(false);
static HOME: OnceLock<PathBuf> = OnceLock::new();

const OPUS_AUTO: i32 = -1000;
const BANDWIDTH_FULLBAND: i32 = 1105;
const SIGNAL_MUSIC: i32 = 3002;
const MODE_CELT_ONLY: i32 = 1002;
const GET_BITRATE: i32 = 4003;
const VOICE_RATE: i32 = 48000;
/// Discord's microphone encoder. Its constructor picks `AUDIO` (2049) for a
/// stereo encoder, Go Live's sound.
#[cfg(target_os = "linux")]
const APPLICATION_VOIP: i32 = 2048;
#[cfg(target_os = "linux")]
const APPLICATION_AUDIO: i32 = 2049;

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
/// Frames counted for the one check line each encoder logs, 10 s of 20 ms
/// frames.
const CHECK_FRAMES: u32 = 500;
/// The stereo flag in an Opus packet's first (TOC) byte.
const TOC_STEREO: u8 = 0x04;

/// The values picked in Voice & Video. Capture channels, the stereo guard
/// and raw pass-through are kept for builds where their hooks are found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
   clippy::struct_excessive_bools,
   reason = "one switch per field, as the page shows"
)]
pub struct Settings {
   pub enabled:          bool,
   pub stereo:           bool,
   pub capture_channels: u8,
   pub bitrate_kbps:     u16,
   pub cbr:              bool,
   pub celt_only:        bool,
   pub music:            bool,
   pub fullband:         bool,
   pub no_dtx:           bool,
   pub complexity:       u8,
   pub lsb_depth:        u8,
   pub gain_db:          i8,
   pub stereo_guard:     bool,
   pub raw_pcm:          bool,
   pub verbose:          bool,
   /// Whether Sunbird sets Discord's own voice filters below at each start.
   pub manage_filters:   bool,
   /// Discord's echo cancelling.
   pub echo:             bool,
   /// Discord's standard noise suppression.
   pub noise:            bool,
   /// Krisp noise removal.
   pub krisp:            bool,
   /// Discord's automatic gain control.
   pub agc:              bool,
   /// Krisp deciding when you speak, instead of the level alone.
   pub krisp_vad:        bool,
}

impl Settings {
   /// Phoenix Stereo's own defaults.
   pub const DEFAULT: Self = Self {
      enabled:          true,
      stereo:           true,
      capture_channels: 2,
      bitrate_kbps:     510,
      cbr:              true,
      celt_only:        true,
      music:            true,
      fullband:         true,
      no_dtx:           true,
      complexity:       10,
      lsb_depth:        24,
      gain_db:          0,
      stereo_guard:     true,
      raw_pcm:          true,
      verbose:          false,
      manage_filters:   true,
      echo:             false,
      noise:            false,
      krisp:            false,
      agc:              false,
      krisp_vad:        false,
   };

   /// Each value pulled into its range.
   #[must_use]
   pub fn clamped(mut self) -> Self {
      self.capture_channels = self.capture_channels.clamp(1, 2);
      self.bitrate_kbps = nearest_step(self.bitrate_kbps);
      self.complexity = self.complexity.min(10);
      self.lsb_depth = self.lsb_depth.clamp(8, 24);
      self.gain_db = self.gain_db.clamp(GAIN_MIN_DB, GAIN_MAX_DB);
      self
   }

   fn parse(text: &str) -> Self {
      let mut out = Self::DEFAULT;
      for line in text.lines() {
         let Some((key, value)) = line.split_once('=') else {
            continue;
         };
         let (key, value) = (key.trim(), value.trim());
         let flag = matches!(value, "1" | "true" | "on");
         match key {
            "enabled" => out.enabled = flag,
            "stereo" => out.stereo = flag,
            "capture_channels" => out.capture_channels = value.parse().unwrap_or(2),
            "bitrate_kbps" => out.bitrate_kbps = value.parse().unwrap_or(510),
            "cbr" => out.cbr = flag,
            "celt_only" => out.celt_only = flag,
            "music" => out.music = flag,
            "fullband" => out.fullband = flag,
            "no_dtx" => out.no_dtx = flag,
            "complexity" => out.complexity = value.parse().unwrap_or(10),
            "lsb_depth" => out.lsb_depth = value.parse().unwrap_or(24),
            "gain_db" => out.gain_db = value.parse().unwrap_or(0),
            "stereo_guard" => out.stereo_guard = flag,
            "raw_pcm" => out.raw_pcm = flag,
            "verbose" => out.verbose = flag,
            "manage_filters" => out.manage_filters = flag,
            "echo" => out.echo = flag,
            "noise" => out.noise = flag,
            "krisp" => out.krisp = flag,
            "agc" => out.agc = flag,
            "krisp_vad" => out.krisp_vad = flag,
            _ => {},
         }
      }
      out.clamped()
   }

   fn render(&self) -> String {
      let b = |flag: bool| i32::from(flag);
      let fields: [(&str, i32); 21] = [
         ("enabled", b(self.enabled)),
         ("stereo", b(self.stereo)),
         ("capture_channels", i32::from(self.capture_channels)),
         ("bitrate_kbps", i32::from(self.bitrate_kbps)),
         ("cbr", b(self.cbr)),
         ("celt_only", b(self.celt_only)),
         ("music", b(self.music)),
         ("fullband", b(self.fullband)),
         ("no_dtx", b(self.no_dtx)),
         ("complexity", i32::from(self.complexity)),
         ("lsb_depth", i32::from(self.lsb_depth)),
         ("gain_db", i32::from(self.gain_db)),
         ("stereo_guard", b(self.stereo_guard)),
         ("raw_pcm", b(self.raw_pcm)),
         ("verbose", b(self.verbose)),
         ("manage_filters", b(self.manage_filters)),
         ("echo", b(self.echo)),
         ("noise", b(self.noise)),
         ("krisp", b(self.krisp)),
         ("agc", b(self.agc)),
         ("krisp_vad", b(self.krisp_vad)),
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
static ENABLED: AtomicBool = AtomicBool::new(true);
static STEREO: AtomicBool = AtomicBool::new(true);
static CBR: AtomicBool = AtomicBool::new(true);
static CELT: AtomicBool = AtomicBool::new(true);
static MUSIC: AtomicBool = AtomicBool::new(true);
static FULLBAND: AtomicBool = AtomicBool::new(true);
static NO_DTX: AtomicBool = AtomicBool::new(true);
static VERBOSE: AtomicBool = AtomicBool::new(false);
static BITRATE_KBPS: AtomicU32 = AtomicU32::new(510);
static COMPLEXITY: AtomicI32 = AtomicI32::new(10);
static LSB: AtomicI32 = AtomicI32::new(24);
/// The gain factor as `f32` bits.
static GAIN: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
/// Bumped on every change, so live encoders pick the change up next frame.
static GEN: AtomicU32 = AtomicU32::new(1);
/// The page's copy, which only the UI thread writes.
static CURRENT: std::sync::Mutex<Settings> = std::sync::Mutex::new(Settings::DEFAULT);

/// The values in effect.
#[must_use]
pub fn current() -> Settings {
   *CURRENT
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn publish(s: &Settings) {
   ENABLED.store(s.enabled, Ordering::Relaxed);
   STEREO.store(s.stereo, Ordering::Relaxed);
   CBR.store(s.cbr, Ordering::Relaxed);
   CELT.store(s.celt_only, Ordering::Relaxed);
   MUSIC.store(s.music, Ordering::Relaxed);
   FULLBAND.store(s.fullband, Ordering::Relaxed);
   NO_DTX.store(s.no_dtx, Ordering::Relaxed);
   VERBOSE.store(s.verbose, Ordering::Relaxed);
   BITRATE_KBPS.store(u32::from(s.bitrate_kbps), Ordering::Relaxed);
   COMPLEXITY.store(i32::from(s.complexity), Ordering::Relaxed);
   LSB.store(i32::from(s.lsb_depth), Ordering::Relaxed);
   GAIN.store(db_to_linear(s.gain_db).to_bits(), Ordering::Relaxed);
   GEN.fetch_add(1, Ordering::Release);
}

/// Applies `next`, saves it and redraws the page.
pub fn set(next: Settings) {
   let next = next.clamped();
   {
      let mut held = CURRENT
         .lock()
         .unwrap_or_else(std::sync::PoisonError::into_inner);
      if *held == next {
         return;
      }
      *held = next;
   }
   publish(&next);
   save(&next);
   #[cfg(x86_desktop)]
   crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::Settings]);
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
   st:             AtomicUsize,
   channels:       AtomicU8,
   applied:        AtomicU32,
   logged:         AtomicBool,
   frames:         AtomicU32,
   discord:        [AtomicI32; CTLS.len()],
   /// Packets of the first [`CHECK_FRAMES`] whose TOC byte says stereo.
   stereo_packets: AtomicU32,
   /// The widest gap between left and right in those frames, as `f32` bits.
   side_gap:       AtomicU32,
}

impl Slot {
   const fn empty() -> Self {
      Self {
         st:             AtomicUsize::new(0),
         channels:       AtomicU8::new(0),
         applied:        AtomicU32::new(0),
         logged:         AtomicBool::new(false),
         frames:         AtomicU32::new(0),
         discord:        [const { AtomicI32::new(UNSEEN) }; CTLS.len()],
         stereo_packets: AtomicU32::new(0),
         side_gap:       AtomicU32::new(0),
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
         slot.stereo_packets.store(0, Ordering::Relaxed);
         slot.side_gap.store(0, Ordering::Relaxed);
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

/// The value ctl `at` should hold on `slot`: the picked one while the master
/// switch is on, else what Discord asked for.
fn wanted(at: usize, slot: &Slot) -> i32 {
   let discord = match slot.discord[at].load(Ordering::Relaxed) {
      UNSEEN => CTLS[at].1,
      value => value,
   };
   if !ENABLED.load(Ordering::Relaxed) {
      return discord;
   }
   let on = |flag: &AtomicBool, value: i32| {
      if flag.load(Ordering::Relaxed) {
         value
      } else {
         discord
      }
   };
   match at {
      0 => i32::try_from(BITRATE_KBPS.load(Ordering::Relaxed) * 1000).unwrap_or(510_000),
      1 => on(&CBR, 0),
      2 => on(&NO_DTX, 0),
      3 if slot.channels.load(Ordering::Relaxed) == 2 => on(&STEREO, 2),
      4 => on(&CELT, MODE_CELT_ONLY),
      5 => on(&MUSIC, SIGNAL_MUSIC),
      6 | 7 => on(&FULLBAND, BANDWIDTH_FULLBAND),
      8 => COMPLEXITY.load(Ordering::Relaxed),
      9 => LSB.load(Ordering::Relaxed),
      _ => discord,
   }
}

/// Sets every kept ctl on `st` and notes the generation.
fn apply(st: *mut c_void, slot: &Slot, generation: u32) {
   let Some(ctl) = ORIG_CTL.get() else { return };
   for (at, &(request, _)) in CTLS.iter().enumerate() {
      let value = wanted(at, slot);
      // SAFETY: `st` is a live encoder of this thread, and every kept request
      // takes one `opus_int32`, passed sign-extended in its register.
      unsafe { ctl(st, request, reg(value), 0_usize) };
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
   unsafe { ctl(st, GET_BITRATE, (&raw mut bps) as usize, 0_usize) };
   bps
}

thread_local! {
   /// Whether this thread is inside the voice encoder's constructor.
   static IN_NEW: Cell<bool> = const { Cell::new(false) };
   /// Whether that constructor was asked for mono and made stereo here.
   static MADE_STEREO: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C" fn new_detour(out: usize, rate: usize, stereo: usize, config: usize) -> usize {
   let orig = *ORIG_NEW
      .get()
      .expect("the detour only runs once ORIG_NEW is set");
   let on = ENABLED.load(Ordering::Relaxed) && STEREO.load(Ordering::Relaxed);
   let made_stereo = on && stereo.to_le_bytes()[0] == 0;
   let stereo = if on { (stereo & !0xFF) | 1 } else { stereo };
   IN_NEW.set(true);
   MADE_STEREO.set(made_stereo);
   // SAFETY: forwards the constructor's own arguments, its stereo byte 1 or 0
   // as Discord passes it.
   let made = unsafe { orig(out, rate, stereo, config) };
   IN_NEW.set(false);
   MADE_STEREO.set(false);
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
   // A microphone made stereo here stays a voice encoder, as Discord asked:
   // the constructor would make it Go Live's kind, and HaloCord Engine knows
   // the microphone's encoder (its silence switch, equalizer) by this.
   #[cfg(target_os = "linux")]
   let application = if MADE_STEREO.get() && application == APPLICATION_AUDIO {
      APPLICATION_VOIP
   } else {
      application
   };
   // SAFETY: forwards `opus_encoder_create`'s own arguments, the application
   // one of libopus's own.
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

/// Keeps `value` as Discord's own for kept ctl `at`.
fn note_discord(slot: &Slot, at: usize, value: usize) {
   #[expect(
      clippy::cast_possible_truncation,
      clippy::cast_possible_wrap,
      reason = "an `opus_int32` in a 64-bit register"
   )]
   slot.discord[at].store(value as i32, Ordering::Relaxed);
}

/// Every caller's ctl. Without [`CTL_SLOT`] all of them are Discord's, whose
/// values are kept. With it only other callers come here: their setters are
/// held to the picked values while stereo is on and never kept as Discord's,
/// so switching off puts back Discord's own.
unsafe extern "C" fn ctl_detour(st: *mut c_void, request: i32, arg1: usize, arg2: usize) -> i32 {
   let orig = *ORIG_CTL
      .get()
      .expect("the detour only runs once ORIG_CTL is set");
   let mut arg1 = arg1;
   if let Some(slot) = slot_of(st)
      && let Some(at) = CTLS.iter().position(|&(kept, _)| kept == request)
   {
      if !CTL_SLOT.load(Ordering::Acquire) {
         note_discord(slot, at, arg1);
         arg1 = reg(wanted(at, slot));
      } else if ENABLED.load(Ordering::Relaxed) {
         arg1 = reg(wanted(at, slot));
      }
   }
   // SAFETY: forwards the ctl's own arguments, the value swapped for the
   // picked one of the same type.
   unsafe { orig(st, request, arg1, arg2) }
}

/// Discord's own ctl calls, through the slot its wrappers call through: keeps
/// Discord's value, then goes on through the entry.
unsafe extern "C" fn ctl_slot_detour(
   st: *mut c_void,
   request: i32,
   arg1: usize,
   arg2: usize,
) -> i32 {
   let mut arg1 = arg1;
   if let Some(slot) = slot_of(st)
      && let Some(at) = CTLS.iter().position(|&(kept, _)| kept == request)
   {
      note_discord(slot, at, arg1);
      arg1 = reg(wanted(at, slot));
   }
   // SAFETY: `CTL_ENTRY` is `opus_encoder_ctl`, set before the slot pointed
   // here; its own detour forwards the call.
   let entry = unsafe { std::mem::transmute::<usize, CtlFn>(CTL_ENTRY.load(Ordering::Acquire)) };
   // SAFETY: forwards the ctl's own arguments, the value swapped for the
   // picked one of the same type.
   unsafe { entry(st, request, arg1, arg2) }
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
   let frame = slot.frames.fetch_add(1, Ordering::Relaxed);
   let checking = frame < CHECK_FRAMES;
   if !pcm.is_null() && samples > 0 && samples <= GAIN_SAMPLES {
      if checking && channels == 2 {
         // SAFETY: libopus reads `frame_size * channels` samples from `pcm`.
         let input = unsafe { std::slice::from_raw_parts(pcm, samples) };
         slot
            .side_gap
            .fetch_max(side_gap(input).to_bits(), Ordering::Relaxed);
      }
      if VERBOSE.load(Ordering::Relaxed) && frame % STATS_EVERY == 0 {
         // SAFETY: as above.
         let input = unsafe { std::slice::from_raw_parts(pcm, samples) };
         log_stats(input, channels, bitrate_of(st));
      }
   }
   let gain = f32::from_bits(GAIN.load(Ordering::Relaxed));
   #[expect(clippy::float_cmp, reason = "1.0 exactly is the untouched gain")]
   let flat = gain == 1.0;
   let written =
      if flat || !ENABLED.load(Ordering::Relaxed) || pcm.is_null() || samples > GAIN_SAMPLES {
         // SAFETY: forwards the call as Discord made it.
         unsafe { orig(st, pcm, frame_size, data, max_bytes) }
      } else {
         #[expect(
            clippy::large_stack_arrays,
            reason = "the largest frame libopus takes, kept off the heap on the voice thread"
         )]
         let mut scaled = [MaybeUninit::<f32>::uninit(); GAIN_SAMPLES];
         // SAFETY: libopus reads `samples` floats from `pcm`, which fit the
         // buffer.
         let input = unsafe { std::slice::from_raw_parts(pcm, samples) };
         for (out, &sample) in scaled.iter_mut().zip(input) {
            out.write(soft_limit(sample * gain));
         }
         // SAFETY: the first `samples` floats were just written, and libopus
         // reads no more than that.
         unsafe { orig(st, scaled.as_ptr().cast(), frame_size, data, max_bytes) }
      };
   if checking {
      // SAFETY: a packet of `written` bytes, its TOC byte first, was just
      // written to `data`.
      if written > 0 && !data.is_null() && unsafe { *data } & TOC_STEREO != 0 {
         slot.stereo_packets.fetch_add(1, Ordering::Relaxed);
      }
      if frame + 1 == CHECK_FRAMES {
         log_check(slot, channels, frame_size, bitrate_of(st));
      }
   }
   written
}

/// The widest gap between the two sides of an interleaved stereo frame.
#[must_use]
pub fn side_gap(input: &[f32]) -> f32 {
   input
      .as_chunks::<2>()
      .0
      .iter()
      .fold(0.0_f32, |gap, pair| gap.max((pair[0] - pair[1]).abs()))
}

/// What [`CHECK_FRAMES`] packets from one encoder showed: how many Opus marked
/// stereo, and whether the two sides it was given ever differed.
#[cold]
fn log_check(slot: &Slot, channels: usize, frame_size: i32, bps: i32) {
   let stereo = slot.stereo_packets.load(Ordering::Relaxed);
   let gap = f32::from_bits(slot.side_gap.load(Ordering::Relaxed));
   let sides = match channels {
      2 if gap > 0.0 => "left and right differ",
      2 => "left and right identical, so the microphone side is mono",
      _ => "one channel",
   };
   log::info!(
      "stereo: check, {CHECK_FRAMES} packets: {stereo} sent as stereo, {channels} channel(s) at \
       {frame_size} samples per frame, bitrate {bps}, widest side gap {gap:.4} ({sides})"
   );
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
#[cfg(windows)]
const MEDIA_LIBRARY: &str = "discord_media_core.dll";
/// The media engine library Linux builds run voice from, inside Discord's own
/// process, from `lib/discord-phoenix` beside the program's `bin`.
#[cfg(target_os = "linux")]
const MEDIA_LIBRARY: &str = "libdiscord_media_core.so";

/// Picks where Discord 2.0 runs its media engine: `oop`, `in_process` or
/// `linked`.
const MODE_VAR: &str = "LIBDISCORD_MEDIA_MODE";

/// Where the encoder's offsets in [`MEDIA_LIBRARY`] are saved, so a start
/// after the first skips indexing the library.
#[cfg(windows)]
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
   if loaded.manage_filters {
      filters::apply(home, &loaded);
   }
   #[cfg(windows)]
   match crate::located::get("opus::encoder", || phoenix_sigs::locate::opus::encoder(ix)) {
      Ok(enc) => hook_encoder(image, &enc, loaded.enabled, None),
      Err(err) => media_library(home, &err, loaded.enabled),
   }
   #[cfg(target_os = "linux")]
   {
      let _ = (image, ix);
      media_library(
         home,
         "the main program has no voice encoder",
         loaded.enabled,
      );
   }
}

/// The pointer slots Discord's own calls into libopus go through, on builds
/// that call it through the GOT (Linux).
#[derive(Clone, Copy)]
struct Slots {
   encode: usize,
   ctl:    usize,
}

/// Hooks the four entry points. The ctl, create and encode hooks go in first
/// and the constructor's last, only when the other three are in, so Discord
/// never gets a stereo encoder without them. Each original is kept before
/// anything can reach its detour. With `slots`, Discord's encode calls are
/// taken at their slot instead of the function's entry, which stays free for a
/// plugin's own hook, and Discord's ctl calls at theirs, so only Discord's own
/// values are kept as Discord's.
fn hook_encoder(
   image: &Image<'static>,
   enc: &phoenix_sigs::locate::opus::Encoder,
   on: bool,
   slots: Option<Slots>,
) {
   // SAFETY: runs before Discord's threads call into the encoder, and each
   // detour has its target's ABI.
   let ctl = unsafe {
      crate::hook::<CtlFn>(
         image,
         enc.ctl,
         ctl_detour as *const () as usize,
         "stereo: ctl",
      )
   };
   if let Some(ctl) = ctl {
      let _ = ORIG_CTL.set(ctl);
   }
   CTL_ENTRY.store(enc.ctl, Ordering::Release);
   let ctl_slot = slots.is_none_or(|slots| {
      let swapped = swap_slot(
         image,
         slots.ctl,
         enc.ctl,
         ctl_slot_detour as *const () as usize,
      );
      CTL_SLOT.store(swapped, Ordering::Release);
      swapped
   });
   // SAFETY: as above.
   let create = unsafe {
      crate::hook::<CreateFn>(
         image,
         enc.create,
         create_detour as *const () as usize,
         "stereo: create",
      )
   };
   if let Some(create) = create {
      let _ = ORIG_CREATE.set(create);
   }
   let encode = slots.map_or_else(
      || {
         // SAFETY: as above.
         let encode = unsafe {
            crate::hook::<EncodeFn>(
               image,
               enc.encode_float,
               encode_detour as *const () as usize,
               "stereo: encode",
            )
         };
         if let Some(encode) = encode {
            let _ = ORIG_ENCODE.set(encode);
         }
         encode.is_some()
      },
      |slots| {
         // SAFETY: `encode_float` is `opus_encode_float`, which the slot
         // holds; the detour can run as soon as the slot changes, so it needs
         // this first.
         let orig = unsafe { std::mem::transmute::<usize, EncodeFn>(enc.encode_float) };
         let _ = ORIG_ENCODE.set(orig);
         swap_slot(
            image,
            slots.encode,
            enc.encode_float,
            encode_detour as *const () as usize,
         )
      },
   );
   if ctl.is_none() || !ctl_slot || create.is_none() || !encode {
      log::warn!("stereo: not every encoder hook went in, voice stays as Discord sends it");
      return;
   }
   // SAFETY: as above.
   let Some(new) = (unsafe {
      crate::hook::<NewFn>(
         image,
         enc.new,
         new_detour as *const () as usize,
         "stereo: new",
      )
   }) else {
      log::warn!(
         "stereo: the encoder constructor's hook did not go in, voice stays as Discord sends it"
      );
      return;
   };
   let _ = ORIG_NEW.set(new);
   HOOKED.store(true, Ordering::Release);
   log::info!(
      "stereo: hooked the Opus encoder in {}: new {:#x}, create {:#x}, ctl {:#x}, encode {:#x}{}, \
       {}",
      image.file_name(),
      enc.new,
      enc.create,
      enc.ctl,
      enc.encode_float,
      slots.map_or_else(String::new, |slots| {
         format!(
            " through slot {:#x}, ctl slot {:#x}",
            slots.encode, slots.ctl
         )
      }),
      if on { "on" } else { "off" }
   );
}

/// Points the pointer slot `slot`, which must hold `holds`, at `detour`.
#[cfg(target_os = "linux")]
fn swap_slot(image: &Image<'static>, slot: usize, holds: usize, detour: usize) -> bool {
   if !slot.is_multiple_of(size_of::<usize>()) {
      log::warn!("stereo: {slot:#x} is not a pointer slot");
      return false;
   }
   // SAFETY: `slot` is a pointer slot of this library, found by the locator
   // as the one Discord's calls into `holds` read, and only Discord's voice
   // threads read it, which haven't started.
   match unsafe { image.swap_words(&[(slot, detour)]) } {
      Ok(held) if held == [holds] => true,
      Ok(held) => {
         // SAFETY: as above, putting back what it held.
         let _ = unsafe { image.swap_words(&[(slot, held[0])]) };
         log::warn!("stereo: slot {slot:#x} held {:#x}, not {holds:#x}", held[0]);
         false
      },
      Err(err) => {
         log::warn!("stereo: could not point slot {slot:#x} at its detour: {err}");
         false
      },
   }
}

#[cfg(windows)]
fn swap_slot(_image: &Image<'static>, _slot: usize, _holds: usize, _detour: usize) -> bool {
   false
}

/// Discord 2.0: loads the media engine library now, so its encoder is hooked
/// before the voice engine first calls it, and keeps the engine in this
/// process while stereo is on.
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
   hook_encoder(image, &enc, on, None);
}

/// Linux: loads the media engine library now (the same file and object
/// Discord's own load gets later), so its encoder is hooked before the voice
/// engine first calls it, and keeps the engine in this process while stereo is
/// on. Misses are warnings, so a Discord update that moves the encoder shows
/// in patch health.
#[cfg(target_os = "linux")]
fn media_library(_home: &Path, main_err: &str, on: bool) {
   use std::os::unix::ffi::OsStrExt as _;

   if std::env::var_os(MODE_VAR).is_some_and(|mode| mode == "oop") {
      log::warn!(
         "stereo: {MODE_VAR}=oop runs voice in a helper process these hooks can't reach, voice \
          stays as Discord sends it"
      );
      return;
   }
   let Some(path) = std::env::current_exe()
      .ok()
      .and_then(|exe| {
         Some(
            exe.parent()?
               .parent()?
               .join("lib/discord-phoenix")
               .join(MEDIA_LIBRARY),
         )
      })
      .filter(|path| path.is_file())
   else {
      log::warn!(
         "stereo: {main_err} and {MEDIA_LIBRARY} is not beside it, voice stays as Discord sends it"
      );
      return;
   };
   if on && std::env::var_os(MODE_VAR).is_none() {
      // SAFETY: runs from `prepare`, in this library's constructor, before
      // Discord's threads start.
      unsafe { std::env::set_var(MODE_VAR, "in_process") };
      log::info!("stereo: voice engine runs inside Discord ({MODE_VAR}=in_process)");
   }
   let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
      return;
   };
   // SAFETY: a NUL-terminated path to Discord's own library, which its voice
   // engine loads from this same file later. Never closed, so the hooks below
   // outlive any unload of Discord's own handle.
   let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
   if handle.is_null() {
      log::warn!("stereo: could not load {MEDIA_LIBRARY}, voice stays as Discord sends it");
      return;
   }
   // SAFETY: the library was just loaded and is never freed, and nothing runs
   // its code before the hooks below go in.
   let Some(image) = unsafe { Image::loaded() }
      .into_iter()
      .find(|image| image.file_name() == MEDIA_LIBRARY)
   else {
      log::warn!("stereo: {MEDIA_LIBRARY} loaded but not listed, voice stays as Discord sends it");
      return;
   };
   let image: &'static Image<'static> = Box::leak(Box::new(image));
   // Found afresh at every start (no offsets file), so a detour only ever goes
   // on a function the locator just checked.
   let started = std::time::Instant::now();
   let ix = phoenix_sigs::index::Index::new(image, phoenix_sigs::index::Isa::HOST);
   let found = phoenix_sigs::locate::opus::encoder(&ix).and_then(|enc| {
      let slots = Slots {
         encode: phoenix_sigs::locate::opus::call_slot(&ix, enc.encode_float)?,
         ctl:    phoenix_sigs::locate::opus::call_slot(&ix, enc.ctl)?,
      };
      Ok((enc, slots))
   });
   drop(ix);
   let (enc, slots) = match found {
      Ok(found) => found,
      Err(err) => {
         log::warn!("stereo: {err} in {MEDIA_LIBRARY}, voice stays as Discord sends it");
         return;
      },
   };
   log::info!(
      "stereo: found the encoder in {MEDIA_LIBRARY} in {:?}",
      started.elapsed()
   );
   hook_encoder(image, &enc, on, Some(slots));
   capture::install(image, handle);
}

/// The library file's size and write time, which change with every Discord
/// update.
#[cfg(windows)]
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
#[cfg(windows)]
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

#[cfg(windows)]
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

/// What the microphone opens with on Linux, where the media library records
/// through `PulseAudio` (`PipeWire`'s pulse server on most desktops). Only
/// logs: a stereo encoder fed by a one-channel recording sends the same sound
/// on both sides.
#[cfg(target_os = "linux")]
pub mod capture {
   use std::{
      ffi::{
         c_char,
         c_int,
         c_void,
      },
      sync::{
         OnceLock,
         atomic::{
            AtomicU8,
            Ordering,
         },
      },
   };

   use phoenix_hook::image::Image;

   /// `pa_stream_connect_record(stream, device, attr, flags)`.
   type ConnectFn = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_void, c_int) -> c_int;
   /// `pa_stream_get_sample_spec(stream)`.
   type SpecFn = unsafe extern "C" fn(*mut c_void) -> *const SampleSpec;

   /// `pa_sample_spec`.
   #[repr(C)]
   struct SampleSpec {
      format:   c_int,
      rate:     u32,
      channels: u8,
   }

   static ORIG: OnceLock<ConnectFn> = OnceLock::new();
   static SPEC: OnceLock<SpecFn> = OnceLock::new();
   /// Channels of the last microphone recording opened, 0 before one.
   static CHANNELS: AtomicU8 = AtomicU8::new(0);

   /// Channels of the last microphone recording, 0 before one opened.
   pub fn channels() -> u8 {
      CHANNELS.load(Ordering::Relaxed)
   }

   unsafe extern "C" fn connect_detour(
      stream: *mut c_void,
      device: *const c_char,
      attr: *const c_void,
      flags: c_int,
   ) -> c_int {
      let orig = *ORIG.get().expect("the detour only runs once ORIG is set");
      // SAFETY: forwards the call as the media library made it.
      let result = unsafe { orig(stream, device, attr, flags) };
      if result != 0 || stream.is_null() {
         return result;
      }
      // SAFETY: `device`, when given, is a NUL-terminated source name.
      let monitor = !device.is_null()
         && unsafe { std::ffi::CStr::from_ptr(device) }
            .to_bytes()
            .ends_with(b".monitor");
      // SAFETY: the stream was just connected, and its sample spec lives as
      // long as it does.
      let spec = SPEC
         .get()
         .map(|get| unsafe { get(stream) })
         .filter(|spec| !spec.is_null());
      if let Some(spec) = spec {
         // SAFETY: a valid `pa_sample_spec`, as above.
         let spec = unsafe { &*spec };
         if !monitor {
            CHANNELS.store(spec.channels, Ordering::Relaxed);
         }
         log::info!(
            "stereo: {} recording opened with {} channel(s) at {} Hz, sample format {}",
            if monitor {
               "a sound output's"
            } else {
               "the microphone's"
            },
            spec.channels,
            spec.rate,
            spec.format
         );
      }
      result
   }

   /// Points the media library's import slot for `pa_stream_connect_record`
   /// at the detour, when exactly one slot holds it.
   pub fn install(image: &Image<'static>, handle: *mut c_void) {
      // SAFETY: `handle` is the media library's, whose imports include
      // libpulse's.
      let lookup = |name: &std::ffi::CStr| unsafe { libc::dlsym(handle, name.as_ptr()) } as usize;
      let (connect, spec) = (
         lookup(c"pa_stream_connect_record"),
         lookup(c"pa_stream_get_sample_spec"),
      );
      if connect == 0 || spec == 0 {
         log::info!(
            "stereo: no PulseAudio recording in the media library, its channels aren't logged"
         );
         return;
      }
      let slots = image
         .pointers_to(connect)
         .into_iter()
         .filter(|&slot| {
            image.segments.iter().any(|segment| {
               segment.writable
                  && (segment.addr..segment.addr + segment.bytes.len()).contains(&slot)
            })
         })
         .collect::<Vec<usize>>();
      let [slot] = slots[..] else {
         log::info!(
            "stereo: {} slots hold pa_stream_connect_record, the microphone's channels aren't \
             logged",
            slots.len()
         );
         return;
      };
      // SAFETY: both are libpulse's own functions of these types.
      let _ = SPEC.set(unsafe { std::mem::transmute::<usize, SpecFn>(spec) });
      // SAFETY: as above.
      let _ = ORIG.set(unsafe { std::mem::transmute::<usize, ConnectFn>(connect) });
      // SAFETY: `slot` is the library's resolved import slot for the function,
      // which nothing calls before Discord's voice starts.
      match unsafe { image.swap_words(&[(slot, connect_detour as *const () as usize)]) } {
         Ok(held) if held == [connect] => {},
         Ok(held) => {
            // SAFETY: as above, putting back what it held.
            let _ = unsafe { image.swap_words(&[(slot, held[0])]) };
         },
         Err(err) => log::info!("stereo: the microphone's channels aren't logged: {err}"),
      }
   }
}

/// Discord's own voice filters. Discord 2.0 has no switch for them, reads them
/// from `device_prefs.json` once at start and writes its copy back while it
/// runs, so they are set in that file before Discord reads it.
pub mod filters {
   use std::path::Path;

   use serde_json::{
      Map,
      Value,
   };

   use super::Settings;

   const PREFS: &str = "device_prefs.json";
   /// Discord 2.0's voice settings, a JSON object stored as a string.
   const PREFERENCES: &str = "libdiscord.voice.preferences";
   const INPUT_MODE: &str = "libdiscord.voice.input_mode";
   /// The older desktop copy, kept in step so either reader agrees.
   const DESKTOP: &str = "desktop.voice";

   /// `prefs` with the filters `s` picks, and whether anything changed.
   #[must_use]
   pub fn rewrite(prefs: &mut Map<String, Value>, s: &Settings) -> bool {
      let processing = [
         ("echo_cancellation", s.echo),
         ("noise_suppression", s.noise),
         ("noise_cancellation", s.krisp),
         ("automatic_gain_control", s.agc),
      ];
      let mut changed = false;
      edit_inner(prefs, PREFERENCES, |voice| {
         if let Some(block) = voice.get_mut("processing").and_then(Value::as_object_mut) {
            for (key, on) in processing {
               changed |= set_bool(block, key, on);
            }
         }
         if let Some(mode) = voice.get_mut("input_mode").and_then(Value::as_object_mut) {
            changed |= set_bool(mode, "vad_use_krisp", s.krisp_vad);
         }
      });
      edit_inner(prefs, INPUT_MODE, |mode| {
         changed |= set_bool(mode, "vad_use_krisp", s.krisp_vad);
      });
      edit_inner(prefs, DESKTOP, |voice| {
         for (key, on) in processing {
            if voice.contains_key(key) {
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

   /// Runs `edit` on the object stored as a JSON string under `key`.
   fn edit_inner(prefs: &mut Map<String, Value>, key: &str, edit: impl FnOnce(&mut Map<String, Value>)) {
      let Some(Value::String(text)) = prefs.get(key) else {
         return;
      };
      let Ok(Value::Object(mut inner)) = serde_json::from_str::<Value>(text) else {
         return;
      };
      edit(&mut inner);
      if let Ok(text) = serde_json::to_string(&Value::Object(inner)) {
         prefs.insert(key.to_owned(), Value::String(text));
      }
   }

   /// Sets the filters in Discord's file next to Sunbird's home, keeping one
   /// copy of the file as it was before Sunbird last changed it.
   pub fn apply(home: &Path, s: &Settings) {
      let Some(dir) = home.parent() else { return };
      let path = dir.join(PREFS);
      let Ok(bytes) = std::fs::read(&path) else {
         log::info!("stereo: no {PREFS} yet, Discord's voice filters stay as they are");
         return;
      };
      let Ok(Value::Object(mut prefs)) = serde_json::from_slice::<Value>(&bytes) else {
         log::warn!("stereo: could not read {PREFS}, Discord's voice filters stay as they are");
         return;
      };
      if !rewrite(&mut prefs, s) {
         log::info!("stereo: Discord's voice filters already as picked");
         return;
      }
      let Ok(text) = serde_json::to_string_pretty(&Value::Object(prefs)) else {
         return;
      };
      let backup = dir.join(format!("{PREFS}.sunbird-bak"));
      let tmp = dir.join(format!("{PREFS}.sunbird-tmp"));
      let written = std::fs::write(&backup, &bytes)
         .and_then(|()| std::fs::write(&tmp, text))
         .and_then(|()| std::fs::rename(&tmp, &path));
      match written {
         Ok(()) => log::info!(
            "stereo: Discord's voice filters set: echo {}, noise {}, krisp {}, gain {}, krisp voice detect {}",
            s.echo,
            s.noise,
            s.krisp,
            s.agc,
            s.krisp_vad
         ),
         Err(err) => log::warn!("stereo: could not set Discord's voice filters: {err}"),
      }
   }

   #[cfg(test)]
   mod tests {
      use super::*;

      #[test]
      fn turns_the_filters_off_and_keeps_the_rest() {
         let voice = r#"{"input_profile":"custom","input_mode":{"vad_use_krisp":true,"ptt_release_delay_ms":20},"processing":{"echo_cancellation":true,"noise_suppression":false,"noise_cancellation":true,"automatic_gain_control":true},"qos":false}"#;
         let mut prefs = Map::new();
         prefs.insert(PREFERENCES.into(), Value::String(voice.into()));
         prefs.insert(INPUT_MODE.into(), Value::String(r#"{"vad_use_krisp":true}"#.into()));
         prefs.insert("other".into(), Value::String("kept".into()));
         assert!(rewrite(&mut prefs, &Settings::DEFAULT));
         let Some(Value::String(text)) = prefs.get(PREFERENCES) else { panic!() };
         let inner: Value = serde_json::from_str(text).unwrap_or_default();
         for key in ["echo_cancellation", "noise_suppression", "noise_cancellation", "automatic_gain_control"] {
            assert_eq!(inner["processing"][key], Value::Bool(false), "{key}");
         }
         assert_eq!(inner["input_mode"]["vad_use_krisp"], Value::Bool(false));
         assert_eq!(inner["input_mode"]["ptt_release_delay_ms"], 20);
         assert_eq!(inner["input_profile"], "custom");
         assert_eq!(prefs["other"], "kept");
         assert!(!rewrite(&mut prefs, &Settings::DEFAULT), "a second pass changes nothing");
      }

      #[test]
      fn keeps_a_filter_the_user_wants() {
         let mut prefs = Map::new();
         prefs.insert(
            PREFERENCES.into(),
            Value::String(r#"{"processing":{"echo_cancellation":false}}"#.into()),
         );
         let s = Settings { echo: true, ..Settings::DEFAULT };
         assert!(rewrite(&mut prefs, &s));
         let Some(Value::String(text)) = prefs.get(PREFERENCES) else { panic!() };
         assert!(text.contains(r#""echo_cancellation":true"#));
      }
   }
}

/// The section in Voice & Video, above Discord's Mic Test.
pub mod ui {
   use std::{
      ffi::c_void,
      ptr,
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

   #[derive(Clone, Copy)]
   #[repr(u8)]
   enum Control {
      Enabled,
      Stereo,
      Cbr,
      Celt,
      Music,
      Fullband,
      NoDtx,
      Verbose,
      ManageFilters,
      Echo,
      Noise,
      Krisp,
      Agc,
      KrispVad,
      Bitrate,
      Complexity,
      Lsb,
      Gain,
      All,
   }

   const SWITCHES: [(Control, &str, &str, &str); 8] = [
      (
         Control::Enabled,
         "sunbird-stereo-enabled",
         "Stereo voice",
         "Sends your voice through the settings below. Off puts Discord's own back.",
      ),
      (
         Control::Stereo,
         "sunbird-stereo-stereo",
         "Two channels",
         "Encodes left and right apart. Applies on next call.",
      ),
      (
         Control::Cbr,
         "sunbird-stereo-cbr",
         "Constant bitrate",
         "Holds the bitrate steady.",
      ),
      (
         Control::Celt,
         "sunbird-stereo-celt",
         "Music codec only",
         "Keeps Opus on its music mode, never the speech one.",
      ),
      (
         Control::Music,
         "sunbird-stereo-music",
         "Tuned for music",
         "Tells Opus the sound is music.",
      ),
      (
         Control::Fullband,
         "sunbird-stereo-fullband",
         "Full band",
         "Keeps the top end up to 20 kHz.",
      ),
      (
         Control::NoDtx,
         "sunbird-stereo-nodtx",
         "Send silence too",
         "Turns off the gaps Opus leaves when you are quiet.",
      ),
      (
         Control::Verbose,
         "sunbird-stereo-verbose",
         "Stats in the log",
         "Writes levels and the bitrate to Sunbird's log every 5 seconds.",
      ),
   ];

   /// Discord's own filters, set in its saved settings at each start.
   const FILTERS: [(Control, &str, &str, &str); 6] = [
      (
         Control::ManageFilters,
         "sunbird-voice-filters",
         "Set Discord's voice filters",
         "Sunbird sets the five below each time Discord starts. Off leaves Discord's own.",
      ),
      (
         Control::Echo,
         "sunbird-voice-echo",
         "Echo cancelling",
         "Off sends your mic untouched. Applies when Discord next starts.",
      ),
      (
         Control::Noise,
         "sunbird-voice-noise",
         "Noise suppression",
         "Discord's standard noise filter. Applies when Discord next starts.",
      ),
      (
         Control::Krisp,
         "sunbird-voice-krisp",
         "Krisp noise removal",
         "Krisp strips music and background sound. Applies when Discord next starts.",
      ),
      (
         Control::Agc,
         "sunbird-voice-agc",
         "Automatic gain",
         "Discord evens out your volume. Applies when Discord next starts.",
      ),
      (
         Control::KrispVad,
         "sunbird-voice-krisp-vad",
         "Krisp voice detection",
         "Off opens your mic on level alone, so music is never cut. Applies when Discord next starts.",
      ),
   ];

   const DOWN: u64 = 0;
   const UP: u64 = 1;
   const RESET: u64 = 2;

   const fn action(control: Control, op: u64) -> u64 {
      ((control as u64) << 8) | op
   }

   const fn flag(s: &mut Settings, control: Control) -> Option<&mut bool> {
      Some(match control {
         Control::Enabled => &mut s.enabled,
         Control::Stereo => &mut s.stereo,
         Control::Cbr => &mut s.cbr,
         Control::Celt => &mut s.celt_only,
         Control::Music => &mut s.music,
         Control::Fullband => &mut s.fullband,
         Control::NoDtx => &mut s.no_dtx,
         Control::Verbose => &mut s.verbose,
         Control::ManageFilters => &mut s.manage_filters,
         Control::Echo => &mut s.echo,
         Control::Noise => &mut s.noise,
         Control::Krisp => &mut s.krisp,
         Control::Agc => &mut s.agc,
         Control::KrispVad => &mut s.krisp_vad,
         _ => return None,
      })
   }

   fn control_of(id: u64) -> Option<Control> {
      let all = [
         Control::Enabled,
         Control::Stereo,
         Control::Cbr,
         Control::Celt,
         Control::Music,
         Control::Fullband,
         Control::NoDtx,
         Control::Verbose,
         Control::ManageFilters,
         Control::Echo,
         Control::Noise,
         Control::Krisp,
         Control::Agc,
         Control::KrispVad,
         Control::Bitrate,
         Control::Complexity,
         Control::Lsb,
         Control::Gain,
         Control::All,
      ];
      all.into_iter().find(|&c| c as u64 == id >> 8)
   }

   /// `s` after `op` on the number `control`.
   fn stepped(mut s: Settings, control: Control, op: u64) -> Settings {
      let d = Settings::DEFAULT;
      let by: i8 = if op == UP { 1 } else { -1 };
      match (control, op) {
         (Control::Bitrate, RESET) => s.bitrate_kbps = d.bitrate_kbps,
         (Control::Bitrate, _) => s.bitrate_kbps = step_bitrate(s.bitrate_kbps, isize::from(by)),
         (Control::Complexity, RESET) => s.complexity = d.complexity,
         (Control::Complexity, _) => s.complexity = s.complexity.saturating_add_signed(by),
         (Control::Lsb, RESET) => s.lsb_depth = d.lsb_depth,
         (Control::Lsb, _) => s.lsb_depth = s.lsb_depth.saturating_add_signed(by * 8),
         (Control::Gain, RESET) => s.gain_db = d.gain_db,
         (Control::Gain, _) => s.gain_db = s.gain_db.saturating_add(by),
         (Control::All, _) => s = d,
         (other, RESET) => {
            let mut fresh = d;
            let want = flag(&mut fresh, other).map(|v| *v);
            if let (Some(to), Some(want)) = (flag(&mut s, other), want) {
               *to = want;
            }
         },
         _ => {},
      }
      s.clamped()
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
         if let Some(control) = control_of(id) {
            set(stepped(current(), control, id & 0xFF));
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
      buttons = button(
         buttons,
         &format!("sunbird-stereo-{key}-down"),
         "−",
         action(control, DOWN),
      );
      buttons = button(
         buttons,
         &format!("sunbird-stereo-{key}-up"),
         "+",
         action(control, UP),
      );
      buttons = button(
         buttons,
         &format!("sunbird-stereo-{key}-reset"),
         "Reset",
         action(control, RESET),
      );
      push_div(section, push_div(row, buttons))
   }

   fn note(section: RawDiv, title: &str, body: &str) -> RawDiv {
      match text_block(title, body) {
         Some(text) => push_div(section, text),
         None => section,
      }
   }

   #[expect(clippy::too_many_lines, reason = "one row per switch, in page order")]
   fn section() -> Option<RawDiv> {
      let s = current();
      let d = Settings::DEFAULT;
      let mut section = v_stack(12.0)?;
      style_div(&mut section, |st| {
         st.length(st.at.size[0], W_FULL);
         st.length(st.at.padding[2], gpui_px(16.0));
      });
      section = note(
         section,
         "Stereo voice",
         "From Phoenix Stereo by Zak (99f9). Changes apply live unless they say next call.",
      );
      for (control, id, label, desc) in FILTERS {
         let mut probe = s;
         let checked = flag(&mut probe, control).is_some_and(|v| *v);
         if let Some(row) = build_raw_switch(
            id,
            label,
            Some(desc),
            checked,
            &raw const SWITCH_VTBL,
            action(control, 0),
         ) {
            section = push_div(section, row);
         }
      }
      if !super::ready() {
         return Some(note(
            section,
            "Not available",
            "This Discord build's voice encoder was not found, so the encoder settings stay as Discord sends them. The filter switches above still work.",
         ));
      }
      for (control, id, label, desc) in SWITCHES {
         let mut probe = s;
         let checked = flag(&mut probe, control).is_some_and(|v| *v);
         if let Some(row) = build_raw_switch(
            id,
            label,
            Some(desc),
            checked,
            &raw const SWITCH_VTBL,
            action(control, 0),
         ) {
            section = push_div(section, row);
         }
      }
      let mark = |differs: bool| if differs { "" } else { ", default" };
      section = number(
         section,
         Control::Bitrate,
         "bitrate",
         "Bitrate",
         &format!(
            "{} kbps{}",
            s.bitrate_kbps,
            mark(s.bitrate_kbps != d.bitrate_kbps)
         ),
      );
      section = number(
         section,
         Control::Complexity,
         "complexity",
         "Encoder effort",
         &format!(
            "{} of 10{}",
            s.complexity,
            mark(s.complexity != d.complexity)
         ),
      );
      section = number(
         section,
         Control::Lsb,
         "lsb",
         "Sample depth",
         &format!("{} bit{}", s.lsb_depth, mark(s.lsb_depth != d.lsb_depth)),
      );
      section = number(
         section,
         Control::Gain,
         "gain",
         "Gain",
         &format!(
            "{:+} dB, {GAIN_MIN_DB} to +{GAIN_MAX_DB}{}",
            s.gain_db,
            mark(s.gain_db != d.gain_db)
         ),
      );
      section = note(section, "Capture channels", &capture_note());
      for title in ["Stereo guard", "Raw pass-through"] {
         section = note(
            section,
            title,
            "Not found on this Discord build, so Discord's own handling stays.",
         );
      }
      let Some(row) = h_row(8.0, false) else {
         return Some(section);
      };
      let row = button(
         row,
         "sunbird-stereo-reset-all",
         "Reset all",
         action(Control::All, RESET),
      );
      Some(push_div(section, row))
   }

   #[cfg(target_os = "linux")]
   fn capture_note() -> String {
      match super::capture::channels() {
         0 => "Shown here once a call opens your microphone.".to_owned(),
         1 => {
            "Your microphone opened with one channel, so both sides carry the same sound."
               .to_owned()
         },
         n => format!("Your microphone opened with {n} channels."),
      }
   }

   #[cfg(windows)]
   fn capture_note() -> String {
      "Not found on this Discord build, so Discord's own handling stays.".to_owned()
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
      }

      #[test]
      fn numbers_stay_in_range() {
         let mut s = Settings::DEFAULT;
         for _ in 0..40 {
            s = stepped(s, Control::Gain, UP);
            s = stepped(s, Control::Lsb, DOWN);
            s = stepped(s, Control::Complexity, UP);
         }
         assert_eq!((s.gain_db, s.lsb_depth, s.complexity), (GAIN_MAX_DB, 8, 10));
      }

      #[test]
      fn reset_all_and_switch_reset() {
         let mut s = Settings::DEFAULT;
         s.cbr = false;
         s.gain_db = 6;
         assert!(stepped(s, Control::Cbr, RESET).cbr);
         assert_eq!(stepped(s, Control::All, RESET), Settings::DEFAULT);
      }

      #[test]
      fn filter_switches_reset_to_off() {
         let s = Settings { krisp: true, manage_filters: false, ..Settings::DEFAULT };
         assert!(!stepped(s, Control::Krisp, RESET).krisp);
         assert!(stepped(s, Control::ManageFilters, RESET).manage_filters);
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn conf_round_trips() {
      let mut s = Settings::DEFAULT;
      s.bitrate_kbps = 128;
      s.gain_db = -6;
      s.cbr = false;
      s.echo = true;
      s.manage_filters = false;
      assert_eq!(Settings::parse(&s.render()), s);
      assert_eq!(
         Settings::parse("bitrate_kbps=999\ngain_db=90\n").bitrate_kbps,
         510
      );
      assert_eq!(Settings::parse("garbage\n=\n"), Settings::DEFAULT);
   }

   #[test]
   fn side_gap_reads_interleaved_pairs() {
      assert!((side_gap(&[0.5, 0.5, -0.25, 0.25]) - 0.5).abs() < f32::EPSILON);
      assert!(side_gap(&[0.1, 0.1, 0.2, 0.2]).abs() < f32::EPSILON);
      assert!(side_gap(&[]).abs() < f32::EPSILON);
   }

   #[test]
   fn limiter_never_passes_one() {
      assert!((soft_limit(0.5) - 0.5).abs() < f32::EPSILON);
      assert!(soft_limit(4.0) <= 1.0 && soft_limit(-4.0) >= -1.0);
      assert!((db_to_linear(0) - 1.0).abs() < f32::EPSILON);
      assert!((db_to_linear(20) - 10.0).abs() < 1.0e-4);
   }
}
