//! The `volume-boost` tweak: the User Volume slider goes to 400%, and a user
//! set past 200% plays louder than the media engine's 2x cap.
//!
//! Discord saves each user's volume to the synced settings, which the API
//! refuses past 200, so a boost never reaches Discord's store. The setter's
//! detour keeps it here (and in `user-volumes.json`) and hands Discord 200.
//! While the menu item builds, the getter's detour notes the boosted user's
//! slider position, and the slider constructor's shim gets the raised maximum
//! and that position. When Discord sends 200 for a boosted user to its media
//! connection (the in-process engine's, or the helper's proxy), the detours on
//! that connection's vtable follow it with a source gain of the boost over
//! 200, which the engine multiplies into the participant's gain.

use std::{
   collections::HashMap,
   fs,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU8,
         AtomicU32,
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::user_volume::{
   self,
   Connection,
   UserVolume,
};

/// The slider's top position, 400%.
const MOST_POSITION: f32 = 400.0;
/// The amplitude Discord saves and the helper plays at most, 2x.
const CAP: f32 = 200.0;
/// Below this, a stored or sent 200 was set by hand to 199.5 (slider 200) or
/// less, so no boost stands behind it.
const BOOSTED_FLOOR: f32 = 199.9;
/// Slider 400 on Discord's curve, `100 * 10^((4 - 1) * 6 / 20)`, under the
/// helper's 10x render cap at 2x times about 3.97x.
const MOST_AMPLITUDE: f32 = 794.4;
const FILE: &str = "user-volumes.json";

/// `get(store, user) -> amplitude`.
type GetFn = unsafe extern "C" fn(usize, u64) -> f32;
/// `set(store, flag, user, amplitude)`.
type SetFn = unsafe extern "C" fn(usize, usize, u64, f32);
/// `connect_user(self, user: &str, ssrc, video: &[u32], flag, volume)`.
type ConnectFn =
   unsafe extern "C" fn(usize, *const u8, usize, usize, usize, usize, usize, f32);
/// `set_user_volume` and `set_user_source_gain`, `(self, user: &str, value)`.
type ValueFn = unsafe extern "C" fn(usize, *const u8, usize, f32);

/// Whether a plugin holds the tweak.
static BOOSTING: AtomicBool = AtomicBool::new(false);
static HOOKED: AtomicBool = AtomicBool::new(false);
/// Set by the menu item's shim for User Volume, cleared by the first getter
/// call and slider after it, so no other caller sees the boost.
static USER_ITEM_GET: AtomicU8 = AtomicU8::new(0);
static USER_ITEM_SLIDER: AtomicU8 = AtomicU8::new(0);
/// The slider maximum the shim puts in place of 200.0, as `f32` bits, or 0
/// while nothing is boosted.
static SLIDER_MOST: AtomicU32 = AtomicU32::new(0);
/// The boosted user's position the shim puts in place of the slider's value,
/// as `f32` bits, or 0 to keep Discord's.
static SLIDER_VALUE: AtomicU32 = AtomicU32::new(0);
/// The item's function that calls the slider constructor, whose calls alone
/// the shim changes.
static BUILDER_START: AtomicUsize = AtomicUsize::new(0);
static BUILDER_END: AtomicUsize = AtomicUsize::new(0);
static MENU: AtomicUsize = AtomicUsize::new(0);
static SLIDER: AtomicUsize = AtomicUsize::new(0);

// Each original is set right after its hook goes in, before Discord's
// threads run, so a detour never waits on one.
static GET: OnceLock<GetFn> = OnceLock::new();
static SET: OnceLock<SetFn> = OnceLock::new();
/// Each connection's originals, by its index in
/// [`UserVolume::connections`].
static CONNECTIONS: [OnceLock<Methods>; 2] = [OnceLock::new(), OnceLock::new()];
/// Boosted users' amplitudes, past [`CAP`].
static BOOSTS: Mutex<Option<HashMap<u64, f32>>> = Mutex::new(None);
static PATH: OnceLock<PathBuf> = OnceLock::new();

struct Methods {
   connect: ConnectFn,
   volume:  ValueFn,
   gain:    ValueFn,
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>, home: &Path) {
   let found =
      match crate::located::get("user_volume::user_volume", || user_volume::user_volume(ix)) {
         Ok(found) => found,
         Err(err) => return log::warn!("user volume: {err}"),
      };
   let path = home.join(FILE);
   *BOOSTS.lock().unwrap_or_else(PoisonError::into_inner) = Some(load(&path));
   let _ = PATH.set(path);
   BUILDER_START.store(found.builder.0, Ordering::Release);
   BUILDER_END.store(found.builder.1, Ordering::Release);
   if hook_all(image, &found).is_some() {
      HOOKED.store(true, Ordering::Release);
      log::info!("user volume: hooked");
   }
}

fn hook_all(image: &Image<'static>, found: &UserVolume) -> Option<()> {
   // SAFETY: runs before Discord's threads, and each shim keeps its target's
   // registers and ABI.
   let menu = unsafe {
      crate::hook::<usize>(
         image,
         found.menu,
         menu_shim as *const () as usize,
         "volume menu",
      )
   }?;
   MENU.store(menu, Ordering::Release);
   // SAFETY: as above.
   let slider = unsafe {
      crate::hook::<usize>(
         image,
         found.slider,
         slider_shim as *const () as usize,
         "slider",
      )
   }?;
   SLIDER.store(slider, Ordering::Release);
   // SAFETY: as above, and the detour takes the getter's arguments.
   let get = unsafe { crate::hook::<GetFn>(image, found.get, get as *const () as usize, "get") }?;
   let _ = GET.set(get);
   // SAFETY: as above, and the detour takes the setter's arguments.
   let set = unsafe { crate::hook::<SetFn>(image, found.set, set as *const () as usize, "set") }?;
   let _ = SET.set(set);
   // Windows Discord 2.0 builds have the helper's proxy alone.
   match found.connections[..] {
      [first, second] => {
         hook_connection::<0>(image, first)?;
         hook_connection::<1>(image, second)
      },
      [only] => hook_connection::<0>(image, only),
      _ => {
         log::warn!("user volume: {} media connections", found.connections.len());
         None
      },
   }
}

fn hook_connection<const K: usize>(image: &Image<'static>, found: Connection) -> Option<()> {
   let connect = image.read_usize(found.connect_slot)?;
   let volume = image.read_usize(found.volume_slot)?;
   // SAFETY: the slots were verified to hold this connection's
   // `connect_user` and `set_user_volume`, and `source_gain` is its
   // `set_user_source_gain`, each of its type's signature.
   let methods = unsafe {
      Methods {
         connect: std::mem::transmute::<usize, ConnectFn>(connect),
         volume:  std::mem::transmute::<usize, ValueFn>(volume),
         gain:    std::mem::transmute::<usize, ValueFn>(found.source_gain),
      }
   };
   let _ = CONNECTIONS[K].set(methods);
   let writes = [
      (
         found.connect_slot,
         connect_detour::<K> as *const () as usize,
      ),
      (found.volume_slot, volume_detour::<K> as *const () as usize),
   ];
   // SAFETY: both are slots of the connection's vtable, verified to hold its
   // `connect_user` and `set_user_volume`, and the detours take their
   // arguments.
   if let Err(err) = unsafe { image.swap_words(&writes) } {
      log::warn!("user volume: connection slots: {err}");
      return None;
   }
   Some(())
}

pub fn ready() -> bool {
   HOOKED.load(Ordering::Acquire)
}

/// Boosts while `on`, which only lifts the slider: users boosted before keep
/// playing as Discord's 200 until their volume is sent again.
pub fn boost(on: bool) {
   if !ready() || BOOSTING.swap(on, Ordering::AcqRel) == on {
      return;
   }
   let most = if on { MOST_POSITION.to_bits() } else { 0 };
   SLIDER_MOST.store(most, Ordering::Release);
   log::info!("user volume: boost {}", if on { "on" } else { "off" });
}

fn boosted(user: u64) -> Option<f32> {
   BOOSTS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()?
      .get(&user)
      .copied()
}

/// Keeps `amplitude` for `user` when it is past [`CAP`], or forgets theirs.
fn remember(user: u64, amplitude: f32) {
   let mut boosts = BOOSTS.lock().unwrap_or_else(PoisonError::into_inner);
   let Some(map) = boosts.as_mut() else {
      return;
   };
   let changed = if amplitude > CAP {
      map.insert(user, amplitude) != Some(amplitude)
   } else {
      map.remove(&user).is_some()
   };
   if !changed {
      return;
   }
   log::info!("user volume: {} boosted users", map.len());
   let saved = map
      .iter()
      .map(|(user, amplitude)| (user.to_string(), *amplitude))
      .collect::<HashMap<_, _>>();
   drop(boosts);
   if let Some(path) = PATH.get()
      && let Err(err) = serde_json::to_vec(&saved)
         .map_err(|err| err.to_string())
         .and_then(|bytes| fs::write(path, bytes).map_err(|err| err.to_string()))
   {
      log::warn!("user volume: saving {FILE}: {err}");
   }
}

fn load(path: &Path) -> HashMap<u64, f32> {
   let Ok(bytes) = fs::read(path) else {
      return HashMap::new();
   };
   serde_json::from_slice::<HashMap<String, f32>>(&bytes)
      .unwrap_or_default()
      .into_iter()
      .filter_map(|(user, amplitude)| {
         let amplitude = amplitude.min(MOST_AMPLITUDE);
         (amplitude > CAP).then_some((user.parse().ok()?, amplitude))
      })
      .collect()
}

/// The slider position of `amplitude` on Discord's curve, the inverse of
/// `100 * p^2.8` below 100 and `100 * 10^((p - 1) * 6 / 20)` above, for
/// `p` the position over 100.
fn position(amplitude: f32) -> f32 {
   let gain = amplitude / 100.0;
   let at = if gain < 1.0 {
      gain.max(0.0).powf(1.0 / 2.8)
   } else {
      gain.log10().mul_add(20.0 / 6.0, 1.0)
   };
   (at * 100.0).clamp(0.0, MOST_POSITION)
}

extern "C" fn get(store: usize, user: u64) -> f32 {
   // SAFETY: the trampoline runs the getter with Discord's arguments.
   let stored = unsafe { GET.wait()(store, user) };
   if USER_ITEM_GET.swap(0, Ordering::AcqRel) != 0 {
      let boost = (BOOSTING.load(Ordering::Acquire) && stored >= BOOSTED_FLOOR)
         .then(|| boosted(user))
         .flatten();
      SLIDER_VALUE.store(boost.map_or(0, |boost| position(boost).to_bits()), Ordering::Release);
   }
   stored
}

extern "C" fn set(store: usize, flag: usize, user: u64, amplitude: f32) {
   let mut amplitude = amplitude;
   if BOOSTING.load(Ordering::Acquire) && amplitude.is_finite() {
      amplitude = amplitude.min(MOST_AMPLITUDE);
      remember(user, amplitude);
      amplitude = amplitude.min(CAP);
   }
   // SAFETY: the trampoline runs the setter with Discord's arguments.
   unsafe { SET.wait()(store, flag, user, amplitude) };
}

/// The user id of a connection call, a decimal `&str`.
fn user_of(ptr: *const u8, len: usize) -> Option<u64> {
   if ptr.is_null() || len == 0 || len > 20 {
      return None;
   }
   // SAFETY: Discord passes the id as a live `&str` of `len` bytes.
   let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
   std::str::from_utf8(bytes).ok()?.parse().ok()
}

/// What `volume` stands for: the boost behind a 200 Discord sends.
fn effective(ptr: *const u8, len: usize, volume: f32) -> Option<f32> {
   if !BOOSTING.load(Ordering::Acquire) || volume < BOOSTED_FLOOR {
      return None;
   }
   boosted(user_of(ptr, len)?)
}

/// Sends `gain` after Discord's request for the same user, which the engine
/// keeps per participant and multiplies into the volume.
fn send_gain<const K: usize>(this: usize, ptr: *const u8, len: usize, gain: f32) {
   if gain > 1.0 {
      log::info!("user volume: source gain {gain:.2} on connection {K}");
   }
   let methods = CONNECTIONS[K].wait();
   // SAFETY: `this` and the id are the live arguments of the connection call
   // this runs inside, on its thread.
   unsafe { (methods.gain)(this, ptr, len, gain) };
}

extern "C" fn connect_detour<const K: usize>(
   this: usize,
   ptr: *const u8,
   len: usize,
   ssrc: usize,
   video: usize,
   videos: usize,
   flag: usize,
   volume: f32,
) {
   let methods = CONNECTIONS[K].wait();
   let boost = effective(ptr, len, volume);
   // SAFETY: the original method with Discord's arguments.
   unsafe { (methods.connect)(this, ptr, len, ssrc, video, videos, flag, volume) };
   if let Some(boost) = boost {
      send_gain::<K>(this, ptr, len, boost / CAP);
   }
}

extern "C" fn volume_detour<const K: usize>(this: usize, ptr: *const u8, len: usize, volume: f32) {
   let methods = CONNECTIONS[K].wait();
   let boost = effective(ptr, len, volume);
   // SAFETY: the original method with Discord's arguments.
   unsafe { (methods.volume)(this, ptr, len, volume) };
   // A user lowered from a boost needs the gain put back to 1.
   if BOOSTING.load(Ordering::Acquire) {
      send_gain::<K>(this, ptr, len, boost.map_or(1.0, |boost| boost / CAP));
   }
}

// The menu item's entry marks a User Volume build (its third argument, after
// the return slot on x86, false) for the getter and the slider, then runs the
// item.
//
// The slider constructor's entry, for the first call from the item's builder
// after a User Volume entry: when the maximum (the second float, after the
// return slot on Win64) is 200.0, it gets the raised maximum, and the value
// (the third float) gets the boosted user's position if there is one.

#[cfg(target_arch = "x86_64")]
macro_rules! x86_shims {
   ($stream:literal, $most:literal, $value:literal) => {
      #[unsafe(naked)]
      extern "C" fn menu_shim() {
         core::arch::naked_asm!(
            concat!("mov r11d, ", $stream),
            "and r11d, 1",
            "xor r11d, 1",
            "mov byte ptr [rip + {get}], r11b",
            "mov byte ptr [rip + {slider}], r11b",
            "mov dword ptr [rip + {value}], 0",
            "jmp qword ptr [rip + {menu}]",
            get = sym USER_ITEM_GET,
            slider = sym USER_ITEM_SLIDER,
            value = sym SLIDER_VALUE,
            menu = sym MENU,
         );
      }

      #[unsafe(naked)]
      extern "C" fn slider_shim() {
         core::arch::naked_asm!(
            "mov r11, qword ptr [rsp]",
            "cmp r11, qword ptr [rip + {start}]",
            "jb 2f",
            "cmp r11, qword ptr [rip + {end}]",
            "jae 2f",
            "cmp byte ptr [rip + {item}], 0",
            "je 2f",
            "mov byte ptr [rip + {item}], 0",
            "mov r11d, dword ptr [rip + {most}]",
            "test r11d, r11d",
            "jz 2f",
            concat!("movd r10d, ", $most),
            "cmp r10d, 0x43480000",
            "jne 2f",
            concat!("movd ", $most, ", r11d"),
            "mov r11d, dword ptr [rip + {value}]",
            "test r11d, r11d",
            "jz 2f",
            concat!("movd ", $value, ", r11d"),
            "2:",
            "jmp qword ptr [rip + {slider}]",
            start = sym BUILDER_START,
            end = sym BUILDER_END,
            item = sym USER_ITEM_SLIDER,
            most = sym SLIDER_MOST,
            value = sym SLIDER_VALUE,
            slider = sym SLIDER,
         );
      }
   };
}

// Win64 passes arguments by position, so the return slot moves each one on.
#[cfg(all(windows, target_arch = "x86_64"))]
x86_shims!("r8d", "xmm2", "xmm3");
#[cfg(all(not(windows), target_arch = "x86_64"))]
x86_shims!("edx", "xmm1", "xmm2");

/// Builds the arm64 shims from a symbol's page suffix and the prefix and
/// suffix of its low 12 bits, which Mach-O spells differently from ELF and
/// COFF.
#[cfg(target_arch = "aarch64")]
macro_rules! arm64_shims {
   ($page:literal, $low:literal, $off:literal) => {
      #[unsafe(naked)]
      extern "C" fn menu_shim() {
         core::arch::naked_asm!(
            "and w16, w1, #1",
            "eor w16, w16, #1",
            concat!("adrp x17, {get}", $page),
            concat!("strb w16, [x17, ", $low, "{get}", $off, "]"),
            concat!("adrp x17, {slider}", $page),
            concat!("strb w16, [x17, ", $low, "{slider}", $off, "]"),
            concat!("adrp x17, {value}", $page),
            concat!("str wzr, [x17, ", $low, "{value}", $off, "]"),
            concat!("adrp x16, {menu}", $page),
            concat!("ldr x16, [x16, ", $low, "{menu}", $off, "]"),
            "br x16",
            get = sym USER_ITEM_GET,
            slider = sym USER_ITEM_SLIDER,
            value = sym SLIDER_VALUE,
            menu = sym MENU,
         );
      }

      #[unsafe(naked)]
      extern "C" fn slider_shim() {
         core::arch::naked_asm!(
            concat!("adrp x16, {start}", $page),
            concat!("ldr x16, [x16, ", $low, "{start}", $off, "]"),
            "cmp x30, x16",
            "b.lo 2f",
            concat!("adrp x16, {end}", $page),
            concat!("ldr x16, [x16, ", $low, "{end}", $off, "]"),
            "cmp x30, x16",
            "b.hs 2f",
            concat!("adrp x16, {item}", $page),
            concat!("ldrb w17, [x16, ", $low, "{item}", $off, "]"),
            "cbz w17, 2f",
            concat!("strb wzr, [x16, ", $low, "{item}", $off, "]"),
            concat!("adrp x16, {most}", $page),
            concat!("ldr w17, [x16, ", $low, "{most}", $off, "]"),
            "cbz w17, 2f",
            "fmov w9, s1",
            "mov w16, #0x43480000",
            "cmp w9, w16",
            "b.ne 2f",
            "fmov s1, w17",
            concat!("adrp x16, {value}", $page),
            concat!("ldr w17, [x16, ", $low, "{value}", $off, "]"),
            "cbz w17, 2f",
            "fmov s2, w17",
            "2:",
            concat!("adrp x16, {slider}", $page),
            concat!("ldr x16, [x16, ", $low, "{slider}", $off, "]"),
            "br x16",
            start = sym BUILDER_START,
            end = sym BUILDER_END,
            item = sym USER_ITEM_SLIDER,
            most = sym SLIDER_MOST,
            value = sym SLIDER_VALUE,
            slider = sym SLIDER,
         );
      }
   };
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
arm64_shims!("@PAGE", "", "@PAGEOFF");
#[cfg(all(not(target_os = "macos"), target_arch = "aarch64"))]
arm64_shims!("", ":lo12:", "");
