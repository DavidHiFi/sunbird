//! Files dropped on Discord's window or pasted into its message box, for
//! `messages.hook-files`; `messages.attach-files`, which gives files to
//! Discord's upload list the way a drop does; and `ui.pick-files`.
//!
//! GPUI registers an OLE drop target for each window. [`install`] hooks
//! `RegisterDragDrop` so each target is wrapped in a [`Target`]. It keeps the
//! files a plugin takes from Discord and passes the rest on. Attached files
//! are written to a folder of their own. A timer on Discord's UI thread then
//! drops them on its own target, outside any draw.

use std::{
   ffi::{
      OsStr,
      OsString,
      c_void,
   },
   os::windows::ffi::{
      OsStrExt as _,
      OsStringExt as _,
   },
   path::{
      Path,
      PathBuf,
   },
   ptr::{
      NonNull,
      null,
      null_mut,
   },
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicPtr,
         AtomicU32,
         AtomicU64,
         Ordering,
      },
   },
   time::{
      Duration,
      SystemTime,
   },
};

use phoenix_hook::Inline;
use phoenix_runtime::UiRefusal;

type Hresult = i32;
const S_OK: Hresult = 0;
const E_NOINTERFACE: Hresult = 0x8000_4002_u32.cast_signed();
const DROPEFFECT_COPY: u32 = 1;
const MK_LBUTTON: u32 = 1;
const CF_HDROP: u32 = 15;
const TYMED_HGLOBAL: u32 = 1;
const DVASPECT_CONTENT: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid(u32, u16, u16, [u8; 8]);

const fn ole_iid(first: u32) -> Guid {
   Guid(first, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46])
}

const IID_IUNKNOWN: Guid = ole_iid(0);
const IID_IDROPTARGET: Guid = ole_iid(0x0000_0122);
const IID_IDATAOBJECT: Guid = ole_iid(0x0000_010E);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Point {
   x: i32,
   y: i32,
}

#[repr(C)]
#[derive(Default)]
struct Rect {
   left:   i32,
   top:    i32,
   right:  i32,
   bottom: i32,
}

#[repr(C)]
struct UnknownVtbl {
   query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hresult,
   add_ref:         unsafe extern "system" fn(*mut c_void) -> u32,
   release:         unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct DropTargetVtbl {
   unknown:    UnknownVtbl,
   drag_enter: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, Point, *mut u32) -> Hresult,
   drag_over:  unsafe extern "system" fn(*mut c_void, u32, Point, *mut u32) -> Hresult,
   drag_leave: unsafe extern "system" fn(*mut c_void) -> Hresult,
   drop:       unsafe extern "system" fn(*mut c_void, *mut c_void, u32, Point, *mut u32) -> Hresult,
}

/// The start of `IDataObject`'s table, up to the one call read here.
#[repr(C)]
struct DataObjectVtbl {
   unknown:  UnknownVtbl,
   get_data: unsafe extern "system" fn(*mut c_void, *const FormatEtc, *mut StgMedium) -> Hresult,
}

#[repr(C)]
struct FormatEtc {
   format: u32,
   device: *mut c_void,
   aspect: u32,
   index:  i32,
   tymed:  u32,
}

/// `FORMATETC` opens with a 16-bit `CLIPFORMAT`; [`FormatEtc`] widens it to
/// fill the padding after it, which reads the same on little-endian Windows.
const HDROP_FORMAT: FormatEtc = FormatEtc {
   format: CF_HDROP,
   device: null_mut(),
   aspect: DVASPECT_CONTENT,
   index:  -1,
   tymed:  TYMED_HGLOBAL,
};

#[repr(C)]
struct StgMedium {
   tymed:   u32,
   handle:  *mut c_void,
   release: *mut c_void,
}

type RegisterDragDrop = unsafe extern "system" fn(isize, *mut c_void) -> Hresult;
type TimerProc = unsafe extern "system" fn(isize, u32, usize, u32);

#[link(name = "kernel32")]
unsafe extern "system" {
   fn LoadLibraryW(name: *const u16) -> *mut c_void;
   fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

#[link(name = "ole32")]
unsafe extern "system" {
   fn ReleaseStgMedium(medium: *mut StgMedium);
}

#[link(name = "shell32")]
unsafe extern "system" {
   fn DragQueryFileW(drop: *mut c_void, index: u32, file: *mut u16, len: u32) -> u32;
   fn ILCreateFromPathW(path: *const u16) -> *mut c_void;
   fn ILFindLastID(pidl: *const c_void) -> *const c_void;
   fn ILFree(pidl: *mut c_void);
   fn SHCreateDataObject(
      folder: *const c_void,
      count: u32,
      children: *const *const c_void,
      inner: *mut c_void,
      iid: *const Guid,
      out: *mut *mut c_void,
   ) -> Hresult;
}

#[link(name = "user32")]
unsafe extern "system" {
   fn SetTimer(hwnd: isize, id: usize, ms: u32, proc: Option<TimerProc>) -> usize;
   fn KillTimer(hwnd: isize, id: usize) -> i32;
   fn IsWindow(hwnd: isize) -> i32;
   fn IsWindowVisible(hwnd: isize) -> i32;
   fn GetForegroundWindow() -> isize;
   fn GetClientRect(hwnd: isize, rect: *mut Rect) -> i32;
   fn ClientToScreen(hwnd: isize, point: *mut Point) -> i32;
   fn IsClipboardFormatAvailable(format: u32) -> i32;
   fn OpenClipboard(owner: isize) -> i32;
   fn GetClipboardData(format: u32) -> *mut c_void;
   fn CloseClipboard() -> i32;
}

#[link(name = "comdlg32")]
unsafe extern "system" {
   fn GetOpenFileNameW(ofn: *mut OpenFileName) -> i32;
}

/// An owned COM reference.
struct Com(NonNull<c_void>);

// SAFETY: every reference here is called only on Discord's UI thread, where
// OLE delivers drops and the attach timer fires; other threads only move it.
unsafe impl Send for Com {}

impl Com {
   /// A new reference to `raw`.
   ///
   /// # Safety
   ///
   /// `raw` is null or a live COM object.
   unsafe fn retain(raw: *mut c_void) -> Option<Self> {
      let com = Self(NonNull::new(raw)?);
      // SAFETY: a live object, per the caller.
      unsafe { (com.vtbl::<UnknownVtbl>().add_ref)(raw) };
      Some(com)
   }

   /// # Safety
   ///
   /// The object's table opens with `V`'s layout.
   unsafe fn vtbl<V>(&self) -> &V {
      // SAFETY: a COM object opens with its table pointer, per the caller.
      unsafe { &**self.0.as_ptr().cast::<*const V>() }
   }

   fn raw(&self) -> *mut c_void {
      self.0.as_ptr()
   }
}

impl Drop for Com {
   fn drop(&mut self) {
      // SAFETY: this holds one reference, given back here.
      unsafe { (self.vtbl::<UnknownVtbl>().release)(self.raw()) };
   }
}

/// What Discord sees of the current drag.
#[derive(Default)]
enum Shown {
   /// Everything dragged.
   #[default]
   All,
   /// The files no plugin takes.
   Rest(Com),
   /// Nothing, since plugins take every file.
   Nothing,
}

#[derive(Default)]
struct Drag {
   taken: Vec<(u64, PathBuf)>,
   shown: Shown,
}

/// Discord's drop target behind one that keeps the files plugins take.
#[repr(C)]
struct Target {
   vtbl:  &'static DropTargetVtbl,
   refs:  AtomicU32,
   inner: Com,
   drag:  Mutex<Drag>,
}

static TARGET_VTBL: DropTargetVtbl = DropTargetVtbl {
   unknown:    UnknownVtbl {
      query_interface: target_query,
      add_ref:         target_add_ref,
      release:         target_release,
   },
   drag_enter: target_drag_enter,
   drag_over:  target_drag_over,
   drag_leave: target_drag_leave,
   drop:       target_drop,
};

/// # Safety
///
/// `this` is a live [`Target`].
unsafe fn target<'a>(this: *mut c_void) -> &'a Target {
   // SAFETY: per the caller.
   unsafe { &*this.cast::<Target>() }
}

unsafe extern "system" fn target_query(
   this: *mut c_void,
   iid: *const Guid,
   out: *mut *mut c_void,
) -> Hresult {
   if out.is_null() || iid.is_null() {
      return E_NOINTERFACE;
   }
   // SAFETY: OLE passes a readable IID.
   let iid = unsafe { *iid };
   if iid == IID_IUNKNOWN || iid == IID_IDROPTARGET {
      // SAFETY: `this` is live while its caller holds it.
      unsafe { target(this) }.refs.fetch_add(1, Ordering::Relaxed);
      // SAFETY: OLE passes a writable slot.
      unsafe { out.write(this) };
      S_OK
   } else {
      // SAFETY: as above.
      unsafe { out.write(null_mut()) };
      E_NOINTERFACE
   }
}

unsafe extern "system" fn target_add_ref(this: *mut c_void) -> u32 {
   // SAFETY: `this` is live while its caller holds it.
   unsafe { target(this) }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn target_release(this: *mut c_void) -> u32 {
   // SAFETY: `this` is live until its last reference goes.
   let left = unsafe { target(this) }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
   if left == 0 {
      // SAFETY: made by `Box::into_raw` in `wrap`, and this was the last
      // reference.
      drop(unsafe { Box::from_raw(this.cast::<Target>()) });
   }
   left
}

impl Target {
   fn inner(&self) -> &DropTargetVtbl {
      // SAFETY: `inner` is the drop target GPUI registered.
      unsafe { self.inner.vtbl::<DropTargetVtbl>() }
   }

   fn drag(&self) -> std::sync::MutexGuard<'_, Drag> {
      self.drag.lock().unwrap_or_else(PoisonError::into_inner)
   }
}

unsafe extern "system" fn target_drag_enter(
   this: *mut c_void,
   data: *mut c_void,
   keys: u32,
   at: Point,
   effect: *mut u32,
) -> Hresult {
   // SAFETY: `this` is live while OLE calls it.
   let target = unsafe { target(this) };
   // SAFETY: OLE passes the dragged data object or null.
   let (taken, rest) = split(&unsafe { dropped(data) }, false);
   let drag = if taken.is_empty() {
      Drag::default()
   } else if rest.is_empty() {
      Drag {
         taken,
         shown: Shown::Nothing,
      }
   } else if let Some(object) = data_object(&rest) {
      Drag {
         taken,
         shown: Shown::Rest(object),
      }
   } else {
      log::warn!("hook-files: the files left to Discord share no folder, so it gets them all");
      Drag::default()
   };
   let shown = match &drag.shown {
      Shown::All => Some(data),
      Shown::Rest(object) => Some(object.raw()),
      Shown::Nothing => None,
   };
   *target.drag() = drag;
   match shown {
      // SAFETY: Discord's target with OLE's arguments, or the data object
      // `target.drag` keeps alive.
      Some(data) => unsafe { (target.inner().drag_enter)(target.inner.raw(), data, keys, at, effect) },
      None => copy(effect),
   }
}

unsafe extern "system" fn target_drag_over(
   this: *mut c_void,
   keys: u32,
   at: Point,
   effect: *mut u32,
) -> Hresult {
   // SAFETY: `this` is live while OLE calls it.
   let target = unsafe { target(this) };
   if matches!(target.drag().shown, Shown::Nothing) {
      return copy(effect);
   }
   // SAFETY: Discord's target with OLE's arguments.
   unsafe { (target.inner().drag_over)(target.inner.raw(), keys, at, effect) }
}

unsafe extern "system" fn target_drag_leave(this: *mut c_void) -> Hresult {
   // SAFETY: `this` is live while OLE calls it.
   let target = unsafe { target(this) };
   let drag = std::mem::take(&mut *target.drag());
   if matches!(drag.shown, Shown::Nothing) {
      return S_OK;
   }
   // SAFETY: Discord's target, told the drag it saw left.
   unsafe { (target.inner().drag_leave)(target.inner.raw()) }
}

unsafe extern "system" fn target_drop(
   this: *mut c_void,
   data: *mut c_void,
   keys: u32,
   at: Point,
   effect: *mut u32,
) -> Hresult {
   // SAFETY: `this` is live while OLE calls it.
   let target = unsafe { target(this) };
   let drag = std::mem::take(&mut *target.drag());
   let result = match &drag.shown {
      // SAFETY: Discord's target with OLE's arguments.
      Shown::All => unsafe { (target.inner().drop)(target.inner.raw(), data, keys, at, effect) },
      // SAFETY: the same, with the data object `drag` keeps alive.
      Shown::Rest(object) => unsafe {
         (target.inner().drop)(target.inner.raw(), object.raw(), keys, at, effect)
      },
      Shown::Nothing => copy(effect),
   };
   if !drag.taken.is_empty() {
      phoenix_runtime::wasm_files_taken(drag.taken, crate::composer::input::drawn_channel());
   }
   result
}

fn copy(effect: *mut u32) -> Hresult {
   if !effect.is_null() {
      // SAFETY: OLE passes a writable effect, checked above for null.
      unsafe { effect.write(DROPEFFECT_COPY) };
   }
   S_OK
}

/// The files plugins take out of `paths`, by hook, and the rest.
fn split(paths: &[PathBuf], pasted: bool) -> (Vec<(u64, PathBuf)>, Vec<PathBuf>) {
   if paths.is_empty() || !phoenix_runtime::wasm_hooks_files() {
      return (Vec::new(), paths.to_vec());
   }
   let files: Vec<Option<(String, u64)>> = paths
      .iter()
      .map(|path| {
         let meta = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
         Some((path.file_name()?.to_string_lossy().into_owned(), meta.len()))
      })
      .collect();
   let takers = phoenix_runtime::wasm_file_takers(&files, pasted);
   let mut taken = Vec::new();
   let mut rest = Vec::new();
   for (path, taker) in paths.iter().zip(takers) {
      match taker {
         Some(hook) => taken.push((hook, path.clone())),
         None => rest.push(path.clone()),
      }
   }
   (taken, rest)
}

/// The paths in a dropped data object's file list; none without one.
///
/// # Safety
///
/// `data` is null or a live `IDataObject`.
unsafe fn dropped(data: *mut c_void) -> Vec<PathBuf> {
   if !phoenix_runtime::wasm_hooks_files() {
      return Vec::new();
   }
   // SAFETY: per the caller.
   let Some(data) = (unsafe { Com::retain(data) }) else {
      return Vec::new();
   };
   let mut medium = StgMedium {
      tymed:   0,
      handle:  null_mut(),
      release: null_mut(),
   };
   // SAFETY: a live data object, a file list request and a medium to fill.
   let got = unsafe { (data.vtbl::<DataObjectVtbl>().get_data)(data.raw(), &raw const HDROP_FORMAT, &raw mut medium) };
   if got != S_OK {
      return Vec::new();
   }
   // SAFETY: a file list handle the medium owns until released below.
   let paths = unsafe { drop_paths(medium.handle) };
   // SAFETY: the medium `GetData` filled.
   unsafe { ReleaseStgMedium(&raw mut medium) };
   paths
}

/// # Safety
///
/// `drop` is null or a live `HDROP`.
unsafe fn drop_paths(drop: *mut c_void) -> Vec<PathBuf> {
   if drop.is_null() {
      return Vec::new();
   }
   // SAFETY: a live file list; index `u32::MAX` asks for its length.
   let count = unsafe { DragQueryFileW(drop, u32::MAX, null_mut(), 0) };
   (0..count.min(1024))
      .filter_map(|index| {
         // SAFETY: an index below the count; a null buffer asks for the length.
         let len = unsafe { DragQueryFileW(drop, index, null_mut(), 0) };
         let mut name = vec![0u16; usize::try_from(len).ok()? + 1];
         // SAFETY: `name` holds the path and its NUL.
         let wrote = unsafe { DragQueryFileW(drop, index, name.as_mut_ptr(), len + 1) };
         name.truncate(usize::try_from(wrote).ok()?);
         (!name.is_empty()).then(|| OsString::from_wide(&name).into())
      })
      .collect()
}

fn wide(text: &OsStr) -> Vec<u16> {
   text.encode_wide().chain([0]).collect()
}

/// A shell data object listing `paths` as Explorer's drags do, when they all
/// sit in one folder.
fn data_object(paths: &[PathBuf]) -> Option<Com> {
   let folder = paths.first()?.parent()?;
   if paths.iter().any(|path| path.parent() != Some(folder)) {
      return None;
   }
   let item = |path: &Path| {
      // SAFETY: a NUL-terminated path.
      NonNull::new(unsafe { ILCreateFromPathW(wide(path.as_os_str()).as_ptr()) })
   };
   let parent = Pidl(item(folder)?);
   let items: Vec<Pidl> = paths.iter().map(|path| item(path).map(Pidl)).collect::<Option<_>>()?;
   // SAFETY: each child's last ID lives as long as `items`.
   let children: Vec<*const c_void> = items.iter().map(|pidl| unsafe { ILFindLastID(pidl.0.as_ptr()) }).collect();
   let mut out = null_mut();
   // SAFETY: a folder ID, IDs relative to it, and a slot for the object.
   let made = unsafe {
      SHCreateDataObject(
         parent.0.as_ptr(),
         u32::try_from(children.len()).ok()?,
         children.as_ptr(),
         null_mut(),
         &raw const IID_IDATAOBJECT,
         &raw mut out,
      )
   };
   (made == S_OK).then(|| NonNull::new(out).map(Com)).flatten()
}

/// An item ID list the shell allocated.
struct Pidl(NonNull<c_void>);

impl Drop for Pidl {
   fn drop(&mut self) {
      // SAFETY: allocated by `ILCreateFromPathW` and freed once.
      unsafe { ILFree(self.0.as_ptr()) };
   }
}

/// Discord's windows and their own drop targets, for attached files.
static WINDOWS: Mutex<Vec<(isize, Com)>> = Mutex::new(Vec::new());
static REGISTER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Hooks `RegisterDragDrop` so the windows GPUI opens get wrapped targets,
/// and clears attached files an earlier Discord left.
pub fn install() {
   std::thread::Builder::new()
      .name("sunbird-attach-clean".to_owned())
      .spawn(clean)
      .map(drop)
      .unwrap_or_else(|err| log::warn!("attach-files: no cleaning thread: {err}"));
   let ole = wide(OsStr::new("ole32.dll"));
   // SAFETY: a NUL-terminated name.
   let module = unsafe { LoadLibraryW(ole.as_ptr()) };
   // SAFETY: a loaded module and a NUL-terminated name.
   let target = NonNull::new(unsafe { GetProcAddress(module, c"RegisterDragDrop".as_ptr().cast()) });
   let detour = NonNull::new((register_detour as *const ()).cast_mut().cast());
   let (Some(target), Some(detour)) = (target, detour) else {
      log::warn!("hook-files: no RegisterDragDrop in ole32");
      return;
   };
   // SAFETY: before GPUI opens a window; the detour has RegisterDragDrop's
   // signature and reads the original from the slot filled first.
   if let Err(err) = unsafe { Inline::attach_into(target, detour, &REGISTER) } {
      log::warn!("hook-files: {err}");
   }
}

unsafe extern "system" fn register_detour(hwnd: isize, inner: *mut c_void) -> Hresult {
   // SAFETY: filled before the jump goes in.
   let original = unsafe {
      std::mem::transmute::<*mut c_void, RegisterDragDrop>(REGISTER.load(Ordering::Acquire))
   };
   // SAFETY: GPUI registers a live drop target.
   let Some(inner) = (unsafe { Com::retain(inner) }) else {
      // SAFETY: the caller's arguments.
      return unsafe { original(hwnd, null_mut()) };
   };
   let raw = inner.raw();
   // SAFETY: the same live target.
   if let Some(kept) = unsafe { Com::retain(raw) } {
      let mut windows = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
      // SAFETY: a window handle or junk; IsWindow tells them apart.
      windows.retain(|&(old, _)| old != hwnd && unsafe { IsWindow(old) } != 0);
      windows.push((hwnd, kept));
   }
   let wrapped = Box::into_raw(Box::new(Target {
      vtbl:  &TARGET_VTBL,
      refs:  AtomicU32::new(1),
      inner,
      drag:  Mutex::new(Drag::default()),
   }));
   // SAFETY: the window and a live target, which OLE holds its own reference
   // to once registered.
   let result = unsafe { original(hwnd, wrapped.cast()) };
   // SAFETY: gives back the reference `Box::into_raw` made.
   unsafe { target_release(wrapped.cast()) };
   result
}

/// File lists waiting for the timer to drop them on Discord.
static PENDING: Mutex<Vec<Vec<PathBuf>>> = Mutex::new(Vec::new());
static ARMED: AtomicBool = AtomicBool::new(false);
static BATCH: AtomicU64 = AtomicU64::new(0);

/// The most files one `attach-files` call gives Discord, as many as a
/// message holds.
pub const ATTACH_MOST: usize = 10;

/// Writes `files` to a folder of their own and drops them on Discord on its
/// next draw, so they join the open channel's upload list.
pub fn attach(files: Vec<(String, Vec<u8>)>) -> Result<(), UiRefusal> {
   if files.is_empty() || files.len() > ATTACH_MOST {
      return Err(UiRefusal::Failed);
   }
   if WINDOWS.lock().unwrap_or_else(PoisonError::into_inner).is_empty() {
      return Err(UiRefusal::NotFoundInThisBuild);
   }
   let batch = BATCH.fetch_add(1, Ordering::Relaxed);
   let folder = root().join(format!("{}-{batch}", std::process::id()));
   std::fs::create_dir_all(&folder).map_err(|err| {
      log::warn!("attach-files: {}", err.kind());
      UiRefusal::Failed
   })?;
   let mut paths = Vec::with_capacity(files.len());
   for (name, bytes) in files {
      let path = folder.join(unique(&folder, &name));
      std::fs::write(&path, bytes).map_err(|err| {
         log::warn!("attach-files: {}", err.kind());
         UiRefusal::Failed
      })?;
      paths.push(path);
   }
   queue(paths);
   crate::composer::buttons::invalidate_composers();
   Ok(())
}

/// `name`, or `name` with a number before its extension when the folder
/// already holds one by that name.
fn unique(folder: &Path, name: &str) -> String {
   if !folder.join(name).exists() {
      return name.to_owned();
   }
   let (stem, extension) = match name.rsplit_once('.') {
      Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
      _ => (name, None),
   };
   (2..)
      .map(|n| match extension {
         Some(extension) => format!("{stem} ({n}).{extension}"),
         None => format!("{stem} ({n})"),
      })
      .find(|candidate| !folder.join(candidate).exists())
      .unwrap_or_else(|| name.to_owned())
}

fn queue(paths: Vec<PathBuf>) {
   PENDING.lock().unwrap_or_else(PoisonError::into_inner).push(paths);
}

/// Where attached files are written.
fn root() -> PathBuf {
   std::env::temp_dir().join("sunbird-attach")
}

/// How long attached files are kept, long enough for any upload to finish.
const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

/// Removes attached files older than [`KEEP`].
fn clean() {
   let Ok(entries) = std::fs::read_dir(root()) else {
      return;
   };
   let now = SystemTime::now();
   for entry in entries.flatten() {
      let old = entry
         .metadata()
         .and_then(|meta| meta.modified())
         .ok()
         .and_then(|modified| now.duration_since(modified).ok())
         .is_some_and(|age| age > KEEP);
      if old {
         let _ = std::fs::remove_dir_all(entry.path());
      }
   }
}

/// Starts the timer that drops waiting files, from Discord's UI thread. The
/// timer fires from its message loop, outside any draw or event GPUI is in.
pub fn arm() {
   if PENDING.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
      || ARMED.swap(true, Ordering::AcqRel)
   {
      return;
   }
   // SAFETY: a thread timer on the calling UI thread, with a matching proc.
   if unsafe { SetTimer(0, 0, 0, Some(fire)) } == 0 {
      ARMED.store(false, Ordering::Release);
   }
}

unsafe extern "system" fn fire(_hwnd: isize, _message: u32, id: usize, _time: u32) {
   // SAFETY: the thread timer this proc was set for.
   unsafe { KillTimer(0, id) };
   ARMED.store(false, Ordering::Release);
   let pending = std::mem::take(&mut *PENDING.lock().unwrap_or_else(PoisonError::into_inner));
   for paths in pending {
      if !drop_on_discord(&paths) {
         log::warn!("attach-files: Discord took no drop for {} files", paths.len());
      }
   }
}

/// Drops `paths` in the middle of Discord's front window, as a drag from
/// Explorer would. Runs on the UI thread.
fn drop_on_discord(paths: &[PathBuf]) -> bool {
   let Some(object) = data_object(paths) else {
      return false;
   };
   let (hwnd, inner) = {
      let mut windows = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
      // SAFETY: window handles or junk; IsWindow tells them apart.
      windows.retain(|&(hwnd, _)| unsafe { IsWindow(hwnd) } != 0);
      // SAFETY: no arguments.
      let front = unsafe { GetForegroundWindow() };
      let Some(index) = windows
         .iter()
         .position(|&(hwnd, _)| hwnd == front)
         // SAFETY: live windows.
         .or_else(|| windows.iter().position(|&(hwnd, _)| unsafe { IsWindowVisible(hwnd) } != 0))
      else {
         return false;
      };
      let (hwnd, inner) = &windows[index];
      // SAFETY: a live target.
      let Some(inner) = (unsafe { Com::retain(inner.raw()) }) else {
         return false;
      };
      (*hwnd, inner)
   };
   let mut rect = Rect::default();
   // SAFETY: a live window and a rect to fill.
   if unsafe { GetClientRect(hwnd, &raw mut rect) } == 0 {
      return false;
   }
   let mut at = Point {
      x: (rect.right - rect.left) / 2,
      y: (rect.bottom - rect.top) / 2,
   };
   // SAFETY: as above.
   unsafe { ClientToScreen(hwnd, &raw mut at) };
   // SAFETY: Discord's drop target is a live IDropTarget.
   let vtbl = unsafe { inner.vtbl::<DropTargetVtbl>() };
   let mut effect = DROPEFFECT_COPY;
   // SAFETY: Discord's own target, the data object and an effect slot, in
   // the order OLE calls them.
   unsafe {
      (vtbl.drag_enter)(inner.raw(), object.raw(), MK_LBUTTON, at, &raw mut effect);
      effect = DROPEFFECT_COPY;
      (vtbl.drag_over)(inner.raw(), MK_LBUTTON, at, &raw mut effect);
      effect = DROPEFFECT_COPY;
      (vtbl.drop)(inner.raw(), object.raw(), 0, at, &raw mut effect) == S_OK
   }
}

/// Takes the files on the clipboard that plugins want when Ctrl+V pastes
/// into the message box. The rest go to Discord as a drop. True when any
/// were taken, and Discord should not paste. Runs on the UI thread.
pub fn pasted() -> bool {
   if !phoenix_runtime::wasm_hooks_files() {
      return false;
   }
   let paths = clipboard_paths();
   let (taken, rest) = split(&paths, true);
   if taken.is_empty() {
      return false;
   }
   if !rest.is_empty() {
      queue(rest);
      arm();
   }
   phoenix_runtime::wasm_files_taken(taken, crate::composer::input::drawn_channel());
   true
}

fn clipboard_paths() -> Vec<PathBuf> {
   // SAFETY: plain queries and a clipboard opened and closed here.
   unsafe {
      if IsClipboardFormatAvailable(CF_HDROP) == 0 || OpenClipboard(0) == 0 {
         return Vec::new();
      }
      let paths = drop_paths(GetClipboardData(CF_HDROP));
      CloseClipboard();
      paths
   }
}

#[repr(C)]
struct OpenFileName {
   size:          u32,
   owner:         isize,
   instance:      isize,
   filter:        *const u16,
   custom_filter: *mut u16,
   custom_max:    u32,
   filter_index:  u32,
   file:          *mut u16,
   file_max:      u32,
   file_title:    *mut u16,
   title_max:     u32,
   initial_dir:   *const u16,
   title:         *const u16,
   flags:         u32,
   file_offset:   u16,
   extension:     u16,
   default_ext:   *const u16,
   cust_data:     isize,
   hook:          *const c_void,
   template:      *const u16,
   reserved:      *mut c_void,
   reserved_size: u32,
   flags_ex:      u32,
}

/// Asks for files with Windows' Open dialog, titled `title` and filtered to
/// `extensions` (no dots) when given. None picked when cancelled. Blocks.
pub fn pick(title: &str, extensions: &[String], multiple: bool) -> Vec<PathBuf> {
   const OFN_ALLOWMULTISELECT: u32 = 0x0000_0200;
   const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
   const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
   const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
   const OFN_EXPLORER: u32 = 0x0008_0000;
   let mut file = vec![0u16; 65_536];
   let filter: Vec<u16> = filter(extensions).encode_utf16().collect();
   let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
   let mut flags = OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST | OFN_EXPLORER;
   if multiple {
      flags |= OFN_ALLOWMULTISELECT;
   }
   let mut ofn = OpenFileName {
      size: u32::try_from(size_of::<OpenFileName>()).unwrap_or(0),
      owner: 0,
      instance: 0,
      filter: filter.as_ptr(),
      custom_filter: null_mut(),
      custom_max: 0,
      filter_index: 1,
      file: file.as_mut_ptr(),
      file_max: u32::try_from(file.len()).unwrap_or(0),
      file_title: null_mut(),
      title_max: 0,
      initial_dir: null(),
      title: if title.len() > 1 { title.as_ptr() } else { null() },
      flags,
      file_offset: 0,
      extension: 0,
      default_ext: null(),
      cust_data: 0,
      hook: null(),
      template: null(),
      reserved: null_mut(),
      reserved_size: 0,
      flags_ex: 0,
   };
   // SAFETY: every pointer in `ofn` outlives the modal call, and `file` ends
   // in NULs the names never reach.
   if unsafe { GetOpenFileNameW(&raw mut ofn) } == 0 {
      return Vec::new();
   }
   picked(&file)
}

/// The dialog's filter: the given extensions first when there are any, then
/// every file.
fn filter(extensions: &[String]) -> String {
   let patterns: Vec<String> = extensions
      .iter()
      .map(|extension| extension.trim().trim_start_matches('.'))
      .filter(|extension| {
         !extension.is_empty() && !extension.contains(['\0', ';', '*', '?', '/', '\\'])
      })
      .map(|extension| format!("*.{extension}"))
      .collect();
   let mut filter = String::new();
   if !patterns.is_empty() {
      let patterns = patterns.join(";");
      filter.push_str(&format!("{patterns}\0{patterns}\0"));
   }
   filter.push_str("All files (*.*)\0*.*\0\0");
   filter
}

/// The paths in the Open dialog's buffer: one full path, or with more than
/// one picked, the folder and then each name, each ending in a NUL.
fn picked(buffer: &[u16]) -> Vec<PathBuf> {
   let parts: Vec<&[u16]> = buffer
      .split(|&unit| unit == 0)
      .take_while(|part| !part.is_empty())
      .collect();
   match parts.as_slice() {
      [] => Vec::new(),
      [path] => vec![OsString::from_wide(path).into()],
      [folder, names @ ..] => {
         let folder = PathBuf::from(OsString::from_wide(folder));
         names.iter().map(|name| folder.join(OsString::from_wide(name))).collect()
      },
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   fn units(text: &str) -> Vec<u16> {
      text.encode_utf16().collect()
   }

   #[test]
   fn picked_reads_one_path_or_a_folder_and_names() {
      assert_eq!(picked(&units("C:\\a\\b.txt\0\0")), [PathBuf::from("C:\\a\\b.txt")]);
      assert_eq!(
         picked(&units("C:\\a\0b.txt\0c.png\0\0")),
         [PathBuf::from("C:\\a\\b.txt"), PathBuf::from("C:\\a\\c.png")]
      );
      assert!(picked(&units("\0\0")).is_empty());
   }

   #[test]
   fn filter_lists_extensions_before_every_file() {
      assert_eq!(
         filter(&["png".to_owned(), ".JPG".to_owned(), "bad;".to_owned()]),
         "*.png;*.JPG\0*.png;*.JPG\0All files (*.*)\0*.*\0\0"
      );
      assert_eq!(filter(&[]), "All files (*.*)\0*.*\0\0");
   }

   #[test]
   fn unique_numbers_names_already_taken() {
      let folder = std::env::temp_dir().join(format!("sunbird-unique-{}", std::process::id()));
      std::fs::create_dir_all(&folder).unwrap();
      std::fs::write(folder.join("a.txt"), b"x").unwrap();
      std::fs::write(folder.join("a (2).txt"), b"x").unwrap();
      assert_eq!(unique(&folder, "b.txt"), "b.txt");
      assert_eq!(unique(&folder, "a.txt"), "a (3).txt");
      std::fs::remove_dir_all(&folder).unwrap();
   }

   #[link(name = "ole32")]
   unsafe extern "system" {
      fn OleInitialize(reserved: *mut c_void) -> Hresult;
   }

   /// The data object handed to Discord lists the files the way a drop
   /// reads them back.
   #[test]
   fn data_object_round_trips_its_files() {
      // SAFETY: initialises OLE on this test thread.
      unsafe { OleInitialize(null_mut()) };
      let folder = std::env::temp_dir().join(format!("sunbird-drop-{}", std::process::id()));
      std::fs::create_dir_all(&folder).unwrap();
      let paths = vec![folder.join("one.txt"), folder.join("two words.png")];
      for path in &paths {
         std::fs::write(path, b"x").unwrap();
      }
      let object = data_object(&paths).expect("a data object");
      let mut medium = StgMedium {
         tymed:   0,
         handle:  null_mut(),
         release: null_mut(),
      };
      // SAFETY: a live data object, a request and a medium to fill.
      let got = unsafe {
         (object.vtbl::<DataObjectVtbl>().get_data)(object.raw(), &raw const HDROP_FORMAT, &raw mut medium)
      };
      assert_eq!(got, S_OK);
      // SAFETY: the file list the medium holds.
      let read = unsafe { drop_paths(medium.handle) };
      // SAFETY: the medium filled above.
      unsafe { ReleaseStgMedium(&raw mut medium) };
      assert_eq!(read, paths);
      drop(object);
      std::fs::remove_dir_all(&folder).unwrap();
      assert!(data_object(&[PathBuf::from("C:\\a\\x"), PathBuf::from("C:\\b\\y")]).is_none());
   }
}
