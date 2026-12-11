//! Puts the chosen icon on Discord's and Sunbird's shortcuts in the Start
//! Menu, on the Desktop and pinned to the taskbar, through the shell's
//! `IShellLinkW`, as the launcher's own shortcut code does. Each shortcut is
//! copied to Sunbird's home before its first change.

use std::{
   ffi::{
      OsStr,
      OsString,
      c_void,
   },
   fs,
   os::windows::ffi::{
      OsStrExt as _,
      OsStringExt as _,
   },
   path::{
      Path,
      PathBuf,
   },
   ptr,
   slice,
   sync::{
      Mutex,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use super::super::WindowConfig;

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

impl Guid {
   #[expect(
      clippy::cast_possible_truncation,
      reason = "splits the u128 into its fields"
   )]
   const fn new(value: u128) -> Self {
      Self(
         (value >> 96) as u32,
         (value >> 80) as u16,
         (value >> 64) as u16,
         (value as u64).to_be_bytes(),
      )
   }
}

const FOLDER_PROGRAMS: Guid = Guid::new(0xA77F_5D77_2E2B_44C3_A6A2_ABA6_0105_4A51);
const FOLDER_DESKTOP: Guid = Guid::new(0xB4BF_CC3A_DB2C_424C_B029_7FE9_9A87_C641);
const FOLDER_USER_PINNED: Guid = Guid::new(0x9E39_95AB_1F9C_4F13_B827_48B2_4B6C_7174);
const SHELL_LINK: Guid = Guid::new(0x0002_1401_0000_0000_C000_0000_0000_0046);
const ISHELL_LINK_W: Guid = Guid::new(0x0002_14F9_0000_0000_C000_0000_0000_0046);
const IPERSIST_FILE: Guid = Guid::new(0x0000_010B_0000_0000_C000_0000_0000_0046);

const APARTMENT_THREADED: u32 = 2;
const INPROC_SERVER: u32 = 1;
const MAX_PATH: usize = 260;
const SHCNE_UPDATEITEM: i32 = 0x2000;
const SHCNF_PATHW: u32 = 5;

/// `IShellLinkW`'s vtable, with the slots this does not call left as padding.
#[repr(C)]
struct ShellLink {
   query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
   _add_ref:        usize,
   release:         unsafe extern "system" fn(*mut c_void) -> u32,
   get_path:        unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut c_void, u32) -> i32,
   _middle:         [usize; 12],
   get_icon:        unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut i32) -> i32,
   set_icon:        unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32,
}

/// `IPersistFile`'s vtable up to `Save`.
#[repr(C)]
struct PersistFile {
   _unknown: [usize; 5],
   load:     unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32,
   save:     unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32,
}

#[link(name = "ole32")]
unsafe extern "system" {
   fn CoInitializeEx(reserved: *mut c_void, model: u32) -> i32;
   fn CoUninitialize();
   fn CoCreateInstance(
      class: *const Guid,
      outer: *mut c_void,
      context: u32,
      interface: *const Guid,
      out: *mut *mut c_void,
   ) -> i32;
   fn CoTaskMemFree(ptr: *mut c_void);
}

#[link(name = "shell32")]
unsafe extern "system" {
   fn SHGetKnownFolderPath(
      folder: *const Guid,
      flags: u32,
      token: *mut c_void,
      path: *mut *mut u16,
   ) -> i32;
   fn SHChangeNotify(event: i32, flags: u32, item1: *const c_void, item2: *const c_void);
}

/// A COM object, released on drop.
struct Com(*mut c_void);

impl Com {
   fn vtable<T>(&self) -> &T {
      // SAFETY: a COM object starts with a pointer to its vtable.
      unsafe { &**self.0.cast::<*const T>() }
   }
}

impl Drop for Com {
   fn drop(&mut self) {
      // SAFETY: the object is live and this guard holds its reference;
      // `release` is `IUnknown`'s third slot in every vtable.
      unsafe { (self.vtable::<ShellLink>().release)(self.0) };
   }
}

fn check(result: i32, call: &str) -> Result<(), String> {
   if result < 0 {
      return Err(format!("{call} failed ({result:#x})"));
   }
   Ok(())
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
   text.as_ref().encode_wide().chain([0]).collect()
}

fn until_nul(units: &[u16]) -> &[u16] {
   &units[..units.iter().position(|&unit| unit == 0).unwrap_or(units.len())]
}

fn known_folder(id: &Guid) -> Option<PathBuf> {
   let mut raw = ptr::null_mut::<u16>();
   // SAFETY: `raw` receives a CoTaskMem string, freed below.
   let result = unsafe { SHGetKnownFolderPath(id, 0, ptr::null_mut(), &raw mut raw) };
   if result < 0 {
      return None;
   }
   // SAFETY: the call succeeded, so `raw` is a NUL-terminated string.
   let path = unsafe {
      let mut len = 0;
      while *raw.add(len) != 0 {
         len += 1;
      }
      OsString::from_wide(slice::from_raw_parts(raw, len))
   };
   // SAFETY: allocated by `SHGetKnownFolderPath`.
   unsafe { CoTaskMemFree(raw.cast()) };
   Some(path.into())
}

/// A saved shortcut, loaded with its target and icon.
struct Shortcut {
   link:   Com,
   file:   Com,
   target: PathBuf,
   icon:   PathBuf,
   index:  i32,
}

impl Shortcut {
   fn load(path: &Path) -> Result<Self, String> {
      let mut raw = ptr::null_mut();
      // SAFETY: COM is initialized on this thread.
      check(
         unsafe {
            CoCreateInstance(&SHELL_LINK, ptr::null_mut(), INPROC_SERVER, &ISHELL_LINK_W, &raw mut raw)
         },
         "CoCreateInstance",
      )?;
      let link = Com(raw);
      let mut raw = ptr::null_mut();
      // SAFETY: a live `IShellLinkW`.
      check(
         unsafe {
            (link.vtable::<ShellLink>().query_interface)(link.0, &IPERSIST_FILE, &raw mut raw)
         },
         "QueryInterface",
      )?;
      let file = Com(raw);
      let path = wide(path);
      // SAFETY: a live `IPersistFile` and a NUL-terminated path; 0 is
      // STGM_READ.
      check(
         unsafe { (file.vtable::<PersistFile>().load)(file.0, path.as_ptr(), 0) },
         "Load",
      )?;
      let shell = link.vtable::<ShellLink>();
      let (mut target, mut icon, mut index) = ([0u16; MAX_PATH], [0u16; MAX_PATH], 0);
      let len = i32::try_from(MAX_PATH).unwrap_or(i32::MAX);
      // SAFETY: a live `IShellLinkW` and buffers of the length passed. A
      // shortcut to a non-file target has no path, which is not an error.
      unsafe {
         (shell.get_path)(link.0, target.as_mut_ptr(), len, ptr::null_mut(), 0);
         check(
            (shell.get_icon)(link.0, icon.as_mut_ptr(), len, &raw mut index),
            "GetIconLocation",
         )?;
      }
      Ok(Self {
         target: OsString::from_wide(until_nul(&target)).into(),
         icon: OsString::from_wide(until_nul(&icon)).into(),
         index,
         link,
         file,
      })
   }

   fn set_icon(&self, icon: &Path, index: i32) -> Result<(), String> {
      let icon = wide(icon);
      // SAFETY: a live `IShellLinkW` and a NUL-terminated string.
      check(
         unsafe { (self.link.vtable::<ShellLink>().set_icon)(self.link.0, icon.as_ptr(), index) },
         "SetIconLocation",
      )
   }

   fn save(&self) -> Result<(), String> {
      // SAFETY: a live `IPersistFile`; null saves to the file it loaded.
      check(
         unsafe { (self.file.vtable::<PersistFile>().save)(self.file.0, ptr::null(), 1) },
         "Save",
      )
   }
}

fn same_path(left: &Path, right: &Path) -> bool {
   left.as_os_str().eq_ignore_ascii_case(right.as_os_str())
}

/// Every `.lnk` in the Start Menu (and its Discord folders), on the Desktop
/// and pinned to the taskbar.
fn links() -> Vec<PathBuf> {
   let mut folders = Vec::new();
   if let Some(programs) = known_folder(&FOLDER_PROGRAMS) {
      let discord_folders = fs::read_dir(&programs)
         .into_iter()
         .flatten()
         .filter_map(Result::ok)
         .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
         .map(|entry| entry.path())
         .filter(|path| named_for_discord(path))
         .collect::<Vec<_>>();
      folders.push(programs);
      folders.extend(discord_folders);
   }
   folders.extend(known_folder(&FOLDER_DESKTOP));
   folders.extend(known_folder(&FOLDER_USER_PINNED).map(|pinned| pinned.join("TaskBar")));
   folders
      .iter()
      .filter_map(|folder| fs::read_dir(folder).ok())
      .flatten()
      .filter_map(Result::ok)
      .map(|entry| entry.path())
      .filter(|path| path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")))
      .collect()
}

fn named_for_discord(path: &Path) -> bool {
   path
      .file_name()
      .and_then(OsStr::to_str)
      .is_some_and(|name| {
         let name = name.to_ascii_lowercase();
         name.starts_with("discord") || name.starts_with("sunbird")
      })
}

/// Whether `shortcut` starts this Discord or Sunbird's launcher: a target of
/// the running executable, a file beside it, or a `sunbird*` launcher. Names
/// alone don't count, so a stock Discord install's shortcuts stay as they are.
fn is_ours(shortcut: &Shortcut, exe: &Path) -> bool {
   let target = &shortcut.target;
   same_path(target, exe)
      || target
         .parent()
         .zip(exe.parent())
         .is_some_and(|(left, right)| same_path(left, right))
      || target
         .file_name()
         .and_then(OsStr::to_str)
         .is_some_and(|name| name.to_ascii_lowercase().starts_with("sunbird"))
}

/// Copies `path` into `<home>/backups/shortcuts` unless a copy is there.
fn back_up(path: &Path, backups: &Path) -> Result<(), String> {
   let Some(name) = path.file_name() else {
      return Ok(());
   };
   let parent = path
      .parent()
      .and_then(Path::file_name)
      .map_or_else(String::new, |parent| parent.to_string_lossy().into_owned());
   let copy = backups.join(format!("{parent} - {}", name.to_string_lossy()));
   if copy.exists() {
      return Ok(());
   }
   fs::create_dir_all(backups)
      .and_then(|()| fs::copy(path, &copy).map(drop))
      .map_err(|err| format!("{}: {err}", copy.display()))
}

static RUNNING: Mutex<()> = Mutex::new(());
static AGAIN: AtomicBool = AtomicBool::new(false);

/// Points the shortcuts at the chosen icon on a thread of their own, since
/// the shell can take a while. A change while it runs runs once more after.
pub fn follow() {
   AGAIN.store(true, Ordering::Release);
   let spawned = std::thread::Builder::new()
      .name("sunbird-shortcuts".to_owned())
      .spawn(|| {
         loop {
            let Ok(running) = RUNNING.try_lock() else {
               return;
            };
            while AGAIN.swap(false, Ordering::AcqRel) {
               sync(&super::super::load());
            }
            drop(running);
            // A change that came in as the lock was let go.
            if !AGAIN.load(Ordering::Acquire) {
               return;
            }
         }
      });
   if let Err(err) = spawned {
      log::warn!("window: shortcuts: {err}");
   }
}

fn sync(config: &WindowConfig) {
   let Some(state) = phoenix_runtime::state() else {
      return;
   };
   let Ok(exe) = std::env::current_exe() else {
      return;
   };
   let icons = state.home.join("icons");
   let backups = state.home.join("backups").join("shortcuts");
   let wanted = if config.shortcuts {
      super::icon_file(config)
   } else {
      None
   };
   // SAFETY: this thread's own COM, closed below.
   let com = unsafe { CoInitializeEx(ptr::null_mut(), APARTMENT_THREADED) };
   let (mut changed, mut failed) = (0, 0);
   for path in links() {
      match sync_one(&path, wanted.as_deref(), &exe, &icons, &backups) {
         Ok(true) => changed += 1,
         Ok(false) => {},
         Err(err) => {
            failed += 1;
            log::warn!("window: shortcut {}: {err}", path.display());
         },
      }
   }
   if com >= 0 {
      // SAFETY: pairs the successful `CoInitializeEx` above.
      unsafe { CoUninitialize() };
   }
   if changed + failed > 0 {
      log::info!("window: {changed} shortcut icons changed, {failed} failed");
   }
}

/// Gives one shortcut the `wanted` icon, or Discord's back when `wanted` is
/// `None` and its icon is one of Sunbird's. True when it changed.
fn sync_one(
   path: &Path,
   wanted: Option<&Path>,
   exe: &Path,
   icons: &Path,
   backups: &Path,
) -> Result<bool, String> {
   let shortcut = Shortcut::load(path)?;
   if !is_ours(&shortcut, exe) {
      return Ok(false);
   }
   let (icon, index) = match wanted {
      Some(icon) => (icon, 0),
      // Only icons Sunbird set go back; one the owner chose stays.
      None if shortcut.icon.starts_with(icons) => (exe, 0),
      None => return Ok(false),
   };
   if same_path(&shortcut.icon, icon) && shortcut.index == index {
      return Ok(false);
   }
   back_up(path, backups)?;
   shortcut.set_icon(icon, index)?;
   shortcut.save()?;
   let path = wide(path);
   // SAFETY: a NUL-terminated path, read during the call.
   unsafe { SHChangeNotify(SHCNE_UPDATEITEM, SHCNF_PATHW, path.as_ptr().cast(), ptr::null()) };
   Ok(true)
}
