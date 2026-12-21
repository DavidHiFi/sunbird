//! The Windows side of [`super`]: hides Discord's titlebar strip, title row
//! and window buttons under Windows' own caption, hands the
//! frame back to Windows, lays the house glass behind the window, and puts
//! the chosen icon on the window, the taskbar, the tray and the shortcuts.
//!
//! Discord's windows are subclassed from a `sunbird-window` thread, which
//! finds them through a `WinEvent` hook and does every DWM call. The window
//! procedure only reads atomics and posts to that thread, so it never waits.

use std::{
   ffi::c_void,
   panic::{
      self,
      AssertUnwindSafe,
   },
   path::{
      Path,
      PathBuf,
   },
   ptr,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicIsize,
         AtomicU8,
         AtomicU32,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::{
   CodePatch,
   apply_all as patch_all,
   clear,
   titlebar,
};

use super::{
   Corners,
   Glass,
   Icon,
   Unfocused,
   WindowConfig,
};
use crate::gpui::{
   RawAnyElement,
   RawDiv,
};

mod links;

/// The strip's builder, which writes its `AnyElement` to the slot in `rcx`.
type StripFn =
   unsafe extern "C" fn(*mut RawAnyElement, usize, usize, usize) -> *mut RawAnyElement;
/// The title row's render: the `Div` slot, the view, a flag, the window and
/// the context.
type RowFn = unsafe extern "C" fn(*mut RawDiv, usize, usize, usize, usize) -> *mut RawDiv;
/// The frame's window buttons: the `AnyElement` slot, the window and the
/// context.
type ControlsFn = unsafe extern "C" fn(*mut RawAnyElement, usize, usize) -> *mut RawAnyElement;
type WndProc = unsafe extern "system" fn(isize, u32, usize, isize) -> isize;
type NotifyFn = unsafe extern "system" fn(u32, *mut c_void) -> i32;
type CompositionFn = unsafe extern "system" fn(isize, *mut CompositionData) -> i32;

const MOCHA_ICO: &[u8] = include_bytes!("halocord-mocha.ico");
const GREEN_ICO: &[u8] = include_bytes!("halocord.ico");

/// GPUI's window class.
const CLASS: &str = "Zed::Window";
/// The most Discord windows tracked at once: the main window and pop-outs.
const MAX_WINDOWS: usize = 16;

const WM_ACTIVATE: u32 = 0x0006;
const WM_QUIT: u32 = 0x0012;
const WM_SIZE: u32 = 0x0005;
const WM_SHOWWINDOW: u32 = 0x0018;
const WM_SETTINGCHANGE: u32 = 0x001A;
const WM_GETMINMAXINFO: u32 = 0x0024;
const WM_GETICON: u32 = 0x007F;
const WM_SETICON: u32 = 0x0080;
const WM_NCDESTROY: u32 = 0x0082;
const WM_NCCALCSIZE: u32 = 0x0083;
const WM_NCHITTEST: u32 = 0x0084;
const WM_NCPAINT: u32 = 0x0085;
const WM_NCACTIVATE: u32 = 0x0086;
const WM_NCMOUSEMOVE: u32 = 0x00A0;
const WM_NCXBUTTONDBLCLK: u32 = 0x00AD;
const WM_KEYDOWN: u32 = 0x0100;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_MOUSEHWHEEL: u32 = 0x020E;
const WM_POWERBROADCAST: u32 = 0x0218;
const WM_EXITSIZEMOVE: u32 = 0x0232;
const WM_NCMOUSEHOVER: u32 = 0x02A0;
const WM_NCMOUSELEAVE: u32 = 0x02A2;
const WM_DPICHANGED: u32 = 0x02E0;
const WM_THEMECHANGED: u32 = 0x031A;
const WM_DWMCOMPOSITIONCHANGED: u32 = 0x031E;
const WM_APP: u32 = 0x8000;

/// Re-reads the glass conditions and dresses every window again.
const POST_REFRESH: u32 = WM_APP + 1;
/// The settings changed: everything, including the frame and the icons.
const POST_APPLY: u32 = WM_APP + 2;
/// A window's DPI changed, so its icons load again at the new size.
const POST_ICONS: u32 = WM_APP + 3;

const HTCLIENT: isize = 1;
const HTCAPTION: isize = 2;
const HTSYSMENU: isize = 3;
const HTMINBUTTON: isize = 8;
const HTMAXBUTTON: isize = 9;
const HTLEFT: isize = 10;
const HTBOTTOMRIGHT: isize = 17;
const HTCLOSE: isize = 20;
const HTHELP: isize = 21;

const SIZE_MAXIMIZED: usize = 2;

/// Takes a message off the queue, looking at posted ones only, so the turns of
/// a real wheel, which arrive as input, stay where they are.
const PM_REMOVE_POSTED: u32 = 0x0001 | (0x0098 << 16);
/// The most one merged wheel message turns: three notches, which is a frame's
/// worth of the fastest auto-scroll at 60 frames a second.
const WHEEL_LIMIT: i32 = 360;

const ICON_SMALL: usize = 0;
const ICON_BIG: usize = 1;
const GCLP_HICON: i32 = -14;
const GCLP_HICONSM: i32 = -34;
const GWLP_WNDPROC: i32 = -4;
const VK_RETURN: usize = 0x0D;
const VK_CONTROL: i32 = 0x11;
const SM_CXICON: i32 = 11;
const SM_CXSMICON: i32 = 49;
const GWL_STYLE: i32 = -16;
const SM_CYCAPTION: i32 = 4;
const SM_CXSIZEFRAME: i32 = 32;
const SM_CYSIZEFRAME: i32 = 33;
const SM_CXPADDEDBORDER: i32 = 92;
const SM_CXMINTRACK: i32 = 34;
const SM_CYMINTRACK: i32 = 35;
const IMAGE_ICON: u32 = 1;
const LR_LOADFROMFILE: u32 = 0x10;

const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWA_CAPTION_COLOR: u32 = 35;
const DWMWA_TEXT_COLOR: u32 = 36;
const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
/// `DWMSBT_NONE`: no system backdrop, so the accent policy's blur shows.
const DWMSBT_NONE: u32 = 1;
const DWMSBT_AUTO: u32 = 0;
/// `DWMWA_COLOR_NONE`: DWM paints no caption colour, so the glass shows.
const COLOR_NONE: u32 = 0xFFFF_FFFE;
const COLOR_DEFAULT: u32 = 0xFFFF_FFFF;
/// Catppuccin Mocha's text, `#cdd6f4`, as a `COLORREF`.
const MOCHA_TEXT: u32 = 0x00F4_D6CD;

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_DISABLED: u32 = 0;
const ACCENT_TRANSPARENT: u32 = 2;
const ACCENT_ACRYLIC: u32 = 4;
/// Draws the accent across the whole window, borders included.
const ACCENT_ALL_BORDERS: u32 = 2;

const DWM_BB_ENABLE: u32 = 1;
const DWM_BB_BLURREGION: u32 = 2;

const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_FRAMECHANGED: u32 = 0x0020;
const SWP_ASYNCWINDOWPOS: u32 = 0x4000;

const EVENT_OBJECT_SHOW: u32 = 0x8002;
const WINEVENT_OUTOFCONTEXT: u32 = 0;
const OBJID_WINDOW: i32 = 0;
const GA_ROOT: u32 = 2;
const SMTO_ABORTIFHUNG: u32 = 2;

const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIF_ICON: u32 = 0x2;
/// `sizeof(NOTIFYICONDATAW)` on 64-bit Windows Vista and later.
const NOTIFY_SIZE: usize = 976;
/// Where `NOTIFYICONDATAW` keeps `hWnd`, `uID`, `uFlags` and `hIcon`.
const NOTIFY_HWND: usize = 8;
const NOTIFY_ID: usize = 16;
const NOTIFY_FLAGS: usize = 20;
const NOTIFY_ICON: usize = 32;

const RRF_RT_REG_DWORD: u32 = 0x10;
/// `HKEY_CURRENT_USER`, `0x8000_0001` sign-extended as Windows defines it.
const HKEY_CURRENT_USER: isize = -0x7FFF_FFFF;
/// `SYSTEM_POWER_STATUS::SystemStatusFlag` with battery saver on.
const BATTERY_SAVER_ON: u8 = 1;

#[repr(C)]
struct AccentPolicy {
   state:     u32,
   flags:     u32,
   gradient:  u32,
   animation: u32,
}

#[repr(C)]
struct CompositionData {
   attribute: u32,
   data:      *mut c_void,
   size:      usize,
}

#[repr(C)]
struct BlurBehind {
   flags:      u32,
   enable:     i32,
   region:     isize,
   maximized:  i32,
}

#[repr(C)]
struct Margins {
   left:   i32,
   right:  i32,
   top:    i32,
   bottom: i32,
}

#[repr(C)]
#[derive(Debug, Default)]
struct Rect {
   left:   i32,
   top:    i32,
   right:  i32,
   bottom: i32,
}

#[repr(C)]
struct Point {
   x: i32,
   y: i32,
}

#[repr(C)]
struct MinMaxInfo {
   reserved:      Point,
   max_size:      Point,
   max_position:  Point,
   min_track:     Point,
   max_track:     Point,
}

#[repr(C)]
struct Msg {
   hwnd:    isize,
   message: u32,
   wparam:  usize,
   lparam:  isize,
   time:    u32,
   point:   Point,
   private: u32,
}

#[repr(C)]
#[derive(Default)]
struct PowerStatus {
   ac_line:       u8,
   battery_flag:  u8,
   battery_life:  u8,
   status_flag:   u8,
   life_time:     u32,
   full_lifetime: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
   fn CallWindowProcW(proc: isize, hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
   fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
   fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
   fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
   fn SetClassLongPtrW(hwnd: isize, index: i32, value: isize) -> usize;
   fn GetClassLongPtrW(hwnd: isize, index: i32) -> usize;
   fn GetClassNameW(hwnd: isize, buf: *mut u16, max_count: i32) -> i32;
   fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
   fn GetAncestor(hwnd: isize, flags: u32) -> isize;
   fn GetForegroundWindow() -> isize;
   fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
   fn GetClientRect(hwnd: isize, rect: *mut Rect) -> i32;
   fn IsWindow(hwnd: isize) -> i32;
   fn EnumWindows(cb: unsafe extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
   fn SetWindowPos(
      hwnd: isize,
      after: isize,
      x: i32,
      y: i32,
      cx: i32,
      cy: i32,
      flags: u32,
   ) -> i32;
   fn SendMessageTimeoutW(
      hwnd: isize,
      msg: u32,
      wparam: usize,
      lparam: isize,
      flags: u32,
      timeout: u32,
      result: *mut usize,
   ) -> isize;
   fn PostThreadMessageW(thread: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
   fn PeekMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> i32;
   fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
   fn DispatchMessageW(msg: *const Msg) -> isize;
   fn PostQuitMessage(code: i32);
   fn SetWinEventHook(
      min: u32,
      max: u32,
      module: isize,
      callback: unsafe extern "system" fn(isize, u32, isize, i32, i32, u32, u32),
      pid: u32,
      thread: u32,
      flags: u32,
   ) -> isize;
   fn GetDpiForWindow(hwnd: isize) -> u32;
   fn GetKeyState(key: i32) -> i16;
   fn ScreenToClient(hwnd: isize, point: *mut Point) -> i32;
   fn GetDpiForSystem() -> u32;
   fn GetSystemMetricsForDpi(index: i32, dpi: u32) -> i32;
   fn GetSystemMetrics(index: i32) -> i32;
   fn LoadImageW(instance: isize, name: *const u16, kind: u32, cx: i32, cy: i32, flags: u32)
   -> isize;
   fn DestroyIcon(icon: isize) -> i32;
}

#[link(name = "dwmapi")]
unsafe extern "system" {
   fn DwmSetWindowAttribute(hwnd: isize, attribute: u32, value: *const c_void, size: u32) -> i32;
   fn DwmExtendFrameIntoClientArea(hwnd: isize, margins: *const Margins) -> i32;
   fn DwmEnableBlurBehindWindow(hwnd: isize, blur: *const BlurBehind) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
   fn CreateRectRgn(left: i32, top: i32, right: i32, bottom: i32) -> isize;
   fn DeleteObject(object: isize) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
   fn GetCurrentProcessId() -> u32;
   fn GetCurrentThreadId() -> u32;
   fn GetModuleHandleW(name: *const u16) -> *mut c_void;
   fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
   fn GetSystemPowerStatus(status: *mut PowerStatus) -> i32;
   fn VirtualProtect(at: *const c_void, size: usize, protect: u32, old: *mut u32) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
   fn RegGetValueW(
      key: isize,
      subkey: *const u16,
      value: *const u16,
      flags: u32,
      kind: *mut u32,
      data: *mut c_void,
      size: *mut u32,
   ) -> i32;
}

// What the window procedure, the strip and the tray read, set from the
// settings and the glass conditions.
static NATIVE: AtomicBool = AtomicBool::new(false);
static NO_MIN: AtomicBool = AtomicBool::new(false);
/// Discord's title row hides under Windows' caption.
static HIDE_ROW: AtomicBool = AtomicBool::new(false);
/// Plugin buttons draw in the strip that row leaves.
static TITLE_BUTTONS: AtomicBool = AtomicBool::new(false);
/// A window has Windows' frame now, so the strip hides.
static FRAMED: AtomicBool = AtomicBool::new(false);
/// The glass backdrop is confirmed on the windows, not only wanted. While
/// false the surfaces stay opaque, so GPUI's clear never shows through them.
static GLASS_LIVE: AtomicBool = AtomicBool::new(false);
/// The compare that picks opaque white for a window's clear.
static CLEAR: OnceLock<CodePatch> = OnceLock::new();
/// Set once when the accent policy first fails to land in a run.
static ACCENT_WARNED: AtomicBool = AtomicBool::new(false);
/// Set once when a wanted backdrop first fails to land in a run.
static BACKDROP_WARNED: AtomicBool = AtomicBool::new(false);
static SHADE: AtomicU8 = AtomicU8::new(0);
static TRAY_ON: AtomicBool = AtomicBool::new(false);
/// The tray icon to show, or 0 for Discord's own.
static TRAY_ICON: AtomicIsize = AtomicIsize::new(0);
static WORKER: AtomicU32 = AtomicU32::new(0);

static STRIP: OnceLock<StripFn> = OnceLock::new();
static ROW: OnceLock<RowFn> = OnceLock::new();
static CONTROLS: OnceLock<ControlsFn> = OnceLock::new();
static NOTIFY: OnceLock<NotifyFn> = OnceLock::new();

/// Each subclassed window and the procedure it had.
static SLOTS: [(AtomicIsize, AtomicIsize); MAX_WINDOWS] =
   [const { (AtomicIsize::new(0), AtomicIsize::new(0)) }; MAX_WINDOWS];

/// Discord's tray icon: its window, id and own icon, for putting it back.
#[derive(Clone, Copy)]
struct Tray {
   hwnd: isize,
   id:   u32,
   icon: isize,
}

static TRAY: Mutex<Option<Tray>> = Mutex::new(None);

/// The icons loaded for the windows and tray, with what the class had.
struct Icons {
   key:        Option<(Icon, String)>,
   /// The icon file for `key`, or `None` for Discord's own.
   file:       Option<PathBuf>,
   /// Each window's big and small icons, by DPI.
   loaded:     Vec<(u32, isize, isize)>,
   tray:       isize,
   class_big:  Option<usize>,
   class_small: Option<usize>,
}

static ICONS: Mutex<Icons> = Mutex::new(Icons {
   key:         None,
   file:        None,
   loaded:      Vec::new(),
   tray:        0,
   class_big:   None,
   class_small: None,
});

fn wide(text: &str) -> Vec<u16> {
   text.encode_utf16().chain([0]).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
   use std::os::windows::ffi::OsStrExt as _;
   path.as_os_str().encode_wide().chain([0]).collect()
}

/// Hooks the titlebar strip and the tray from [`crate::prepare`].
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   install_strip(image, ix);
   install_row(image, ix);
   install_controls(image, ix);
   install_clear(ix);
   install_tray();
}

/// Finds where GPUI picks the colour it clears a window to.
fn install_clear(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::get("clear::see_through", || clear::see_through(ix)) {
      Ok(patch) => {
         let _ = CLEAR.set(patch);
      },
      Err(err) => log::warn!("window: {err}, the glass stays off"),
   }
}

/// Makes GPUI clear its windows to nothing rather than to opaque white, so
/// translucent surfaces show the blur behind the window. It stays in once
/// written: solid surfaces cover it, and taking it out as the glass goes off
/// would flash white until Discord redraws. False when this build's choice was
/// not found or not writable.
fn clear_through() -> bool {
   static DONE: AtomicBool = AtomicBool::new(false);
   if DONE.load(Ordering::Acquire) {
      return true;
   }
   let (Some(patch), Some(state)) = (CLEAR.get(), phoenix_runtime::state()) else {
      return false;
   };
   // SAFETY: the locator patches one byte, the immediate of a compare, so a
   // thread running it reads the old or the new one whole.
   let written = unsafe { patch_all(&state.image, std::slice::from_ref(patch), true) }
      .inspect_err(|err| log::error!("window: see-through clear: {err}"))
      .is_ok();
   if written {
      DONE.store(true, Ordering::Release);
      log::info!("window: clears see-through @ {:#x}", patch.site);
   }
   written
}

fn install_strip(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let target = match crate::located::get("titlebar::strip", || titlebar::strip(ix)) {
      Ok(target) => target,
      Err(err) => {
         log::warn!("window: {err}, Discord's titlebar strip stays");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and `strip` has the
   // builder's ABI and forwards every argument.
   if let Some(original) =
      unsafe { crate::hook::<StripFn>(image, target, strip as *const () as usize, "titlebar strip") }
   {
      let _ = STRIP.set(original);
      log::info!("window: titlebar strip hooked @ {target:#x}");
   }
}

/// Whether the titlebar strip can be hidden on this build.
pub fn strip_ready() -> bool {
   STRIP.get().is_some()
}

fn install_row(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let target = match crate::located::get("titlebar::row", || titlebar::row(ix)) {
      Ok(target) => target,
      Err(err) => {
         log::warn!("window: {err}, Discord's title row stays");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and `row` has the
   // render's ABI and forwards every argument.
   if let Some(original) =
      unsafe { crate::hook::<RowFn>(image, target, row as *const () as usize, "title row") }
   {
      let _ = ROW.set(original);
      log::info!("window: title row hooked @ {target:#x}");
   }
}

fn install_controls(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let target = match crate::located::get("titlebar::controls", || titlebar::controls(ix)) {
      Ok(target) => target,
      Err(err) => {
         log::warn!("window: {err}, Discord's window buttons stay");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and `controls` has
   // the builder's ABI and forwards every argument.
   if let Some(original) = unsafe {
      crate::hook::<ControlsFn>(image, target, controls as *const () as usize, "window buttons")
   } {
      let _ = CONTROLS.set(original);
      log::info!("window: window buttons hooked @ {target:#x}");
   }
}

/// Whether Discord's own titlebar parts hide because Windows draws the
/// caption. Reads the setting, not [`FRAMED`]: a part rendered before the
/// first window is dressed is cached by its view, so waiting for the frame
/// would leave it stacked under the caption until something else redraws it.
fn hide_under_caption() -> bool {
   NATIVE.load(Ordering::Acquire)
}

/// Whether Windows' caption can take over without Discord's own titlebar
/// showing under it: its buttons always hide, and its row when `hide_row`.
fn caption_ready(hide_row: bool) -> bool {
   CONTROLS.get().is_some() && (ROW.get().is_some() || !hide_row)
}

unsafe extern "C" fn row(
   out: *mut RawDiv,
   view: usize,
   flag: usize,
   window: usize,
   cx: usize,
) -> *mut RawDiv {
   let original = *ROW.wait();
   // SAFETY: forwards Discord's own call.
   let ret = unsafe { original(out, view, flag, window, cx) };
   if hide_under_caption() && HIDE_ROW.load(Ordering::Acquire) && !out.is_null() {
      let _ = panic::catch_unwind(AssertUnwindSafe(|| {
         // SAFETY: the render wrote a whole `Div` to `out`.
         unsafe {
            crate::title_bar::retain_arrows(&mut *out);
            crate::gpui::style_div(&mut *out, |s| {
               const OVERFLOW_HIDDEN: u8 = 2;
               s.length(s.at.size[0], crate::gpui::gpui_px(crate::title_bar::NAV_PX));
               s.length(s.at.max_size[0], crate::gpui::gpui_px(crate::title_bar::NAV_PX));
               s.length(s.at.size[1], crate::gpui::gpui_px(crate::title_bar::STRIP_PX));
               s.length(s.at.max_size[1], crate::gpui::gpui_px(crate::title_bar::STRIP_PX));
               s.set(s.at.overflow_x, OVERFLOW_HIDDEN);
               s.set(s.at.overflow_y, OVERFLOW_HIDDEN);
               s.float(s.at.flex_shrink, 0.0);
            });
            ptr::write(out, crate::title_bar::place(ptr::read(out)));
         }
      }));
   }
   ret
}

/// Whether Discord's title row is hooked.
pub fn row_ready() -> bool {
   ROW.get().is_some()
}

/// Whether plugin buttons draw in the strip Discord's hidden title row leaves.
pub fn title_buttons() -> bool {
   row_ready()
      && hide_under_caption()
      && HIDE_ROW.load(Ordering::Acquire)
      && TITLE_BUTTONS.load(Ordering::Acquire)
}

unsafe extern "C" fn controls(
   out: *mut RawAnyElement,
   window: usize,
   cx: usize,
) -> *mut RawAnyElement {
   let original = *CONTROLS.wait();
   // SAFETY: forwards Discord's own call.
   let ret = unsafe { original(out, window, cx) };
   if hide_under_caption() && !out.is_null() {
      let _ = panic::catch_unwind(AssertUnwindSafe(|| {
         // SAFETY: the builder wrote a whole `AnyElement` to `out`, which
         // moves into the hidden holder and comes back as its element.
         unsafe { ptr::write(out, crate::views::hide(ptr::read(out))) };
      }));
   }
   ret
}

unsafe extern "C" fn strip(
   out: *mut RawAnyElement,
   a: usize,
   b: usize,
   c: usize,
) -> *mut RawAnyElement {
   let original = *STRIP.wait();
   // SAFETY: forwards Discord's own call.
   let ret = unsafe { original(out, a, b, c) };
   if hide_under_caption() {
      let _ = panic::catch_unwind(AssertUnwindSafe(|| {
         // SAFETY: the builder wrote a whole `AnyElement` to `out`, which
         // moves into the hidden holder and comes back as its element.
         unsafe { ptr::write(out, crate::views::hide(ptr::read(out))) };
      }));
   }
   ret
}

/// Applies `config` to the atomics and asks the window thread to dress every
/// window again.
pub fn apply(config: &WindowConfig) {
   store(config);
   post(POST_APPLY);
   crate::modal::force_redraw();
}

fn store(config: &WindowConfig) {
   NATIVE.store(
      config.native_titlebar && caption_ready(config.hide_title_row),
      Ordering::Release,
   );
   HIDE_ROW.store(config.hide_title_row, Ordering::Release);
   TITLE_BUTTONS.store(config.title_buttons, Ordering::Release);
   NO_MIN.store(config.no_min_size, Ordering::Release);
   SHADE.store(config.shade_alpha(), Ordering::Release);
   TRAY_ON.store(config.tray_icon, Ordering::Release);
}

fn post(message: u32) {
   let worker = WORKER.load(Ordering::Acquire);
   if worker != 0 {
      // SAFETY: a thread id this module started; a failed post is harmless.
      unsafe { PostThreadMessageW(worker, message, 0, 0) };
   }
}

/// Starts the `sunbird-window` thread with `config`.
pub fn start(config: &WindowConfig) {
   static STARTED: AtomicBool = AtomicBool::new(false);
   if STARTED.swap(true, Ordering::AcqRel) {
      return;
   }
   store(config);
   let spawned = std::thread::Builder::new()
      .name("sunbird-window".to_owned())
      .spawn(run);
   if let Err(err) = spawned {
      log::warn!("window: {err}");
   }
}

/// Whether Windows blurs behind the windows now.
fn glass_live() -> bool {
   GLASS_LIVE.load(Ordering::Acquire)
}

/// The alpha panels keep over the glass, while it is live.
pub fn glass_shade() -> Option<u8> {
   glass_live().then(|| SHADE.load(Ordering::Acquire))
}

fn run() {
   let mut msg = Msg {
      hwnd:    0,
      message: 0,
      wparam:  0,
      lparam:  0,
      time:    0,
      point:   Point { x: 0, y: 0 },
      private: 0,
   };
   // SAFETY: makes this thread's message queue before its id is shared.
   unsafe { PeekMessageW(&raw mut msg, 0, 0, 0, 0) };
   // SAFETY: plain call.
   WORKER.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
   // SAFETY: an out-of-context hook delivered to this thread's message loop,
   // for this process only.
   let hook = unsafe {
      SetWinEventHook(
         EVENT_OBJECT_SHOW,
         EVENT_OBJECT_SHOW,
         0,
         shown,
         GetCurrentProcessId(),
         0,
         WINEVENT_OUTOFCONTEXT,
      )
   };
   if hook == 0 {
      log::warn!("window: no WinEvent hook, only windows open now are dressed");
   }
   enumerate();
   apply_all(true);
   loop {
      // SAFETY: `msg` is this thread's own buffer.
      let got = unsafe { GetMessageW(&raw mut msg, 0, 0, 0) };
      if got <= 0 {
         return;
      }
      if msg.hwnd != 0 {
         // SAFETY: a message from this thread's own queue.
         unsafe { DispatchMessageW(&raw const msg) };
         continue;
      }
      let (mut refresh, mut everything, mut icons) = (false, false, false);
      let mut take = |message: u32| match message {
         POST_REFRESH => refresh = true,
         POST_APPLY => everything = true,
         POST_ICONS => icons = true,
         _ => {},
      };
      take(msg.message);
      // Many posts in a row, as while resizing, dress the windows once.
      // SAFETY: `msg` is this thread's own buffer; 1 is PM_REMOVE.
      while unsafe { PeekMessageW(&raw mut msg, -1, WM_APP, WM_APP + 0xFF, 1) } != 0 {
         take(msg.message);
      }
      let _ = panic::catch_unwind(AssertUnwindSafe(|| {
         if everything {
            apply_all(false);
         } else {
            if refresh {
               refresh_glass();
            }
            if icons {
               set_window_icons(&super::load());
            }
         }
      }));
   }
}

/// Dresses every window from the settings: frame, glass, icons, tray and
/// shortcuts.
fn apply_all(first: bool) {
   let config = super::load();
   for hwnd in windows() {
      frame(hwnd);
   }
   refresh_glass();
   load_icons(&config);
   set_window_icons(&config);
   set_tray_icon();
   links::follow();
   let _ = first;
}

fn windows() -> Vec<isize> {
   SLOTS
      .iter()
      .map(|(hwnd, _)| hwnd.load(Ordering::Acquire))
      .filter(|&hwnd| hwnd != 0)
      .collect()
}

unsafe extern "system" fn found(hwnd: isize, _: isize) -> i32 {
   attach(hwnd);
   1
}

/// Attaches every Discord window that exists now. The main window can be
/// created after the first enumeration, so refreshing re-enumerates rather
/// than trusting that the startup pass or the show hook saw it.
fn enumerate() {
   // SAFETY: the callback only reads the window it is given.
   unsafe { EnumWindows(found, 0) };
}

fn tracked(hwnd: isize) -> bool {
   SLOTS.iter().any(|(slot, _)| slot.load(Ordering::Acquire) == hwnd)
}

unsafe extern "system" fn shown(
   _hook: isize,
   _event: u32,
   hwnd: isize,
   object: i32,
   child: i32,
   _thread: u32,
   _time: u32,
) {
   if object != OBJID_WINDOW || child != 0 {
      return;
   }
   if attach(hwnd) {
      let config = super::load();
      frame(hwnd);
      // Recompute instead of trusting `GLASS_LIVE`: a window showing before
      // the first refresh would dress solid from the stale flag, and one
      // showing after it would dress glass nobody confirmed.
      refresh_glass();
      set_window_icons(&config);
   } else if tracked(hwnd) {
      // Attached by enumeration while still hidden, now showing for the
      // first time: dress it as it appears, not at the next activation.
      refresh_glass();
   }
}

fn is_discord_window(hwnd: isize) -> bool {
   let mut pid = 0;
   // SAFETY: plain reads of a window handle, which may be stale.
   unsafe {
      GetWindowThreadProcessId(hwnd, &raw mut pid);
      if pid != GetCurrentProcessId() || GetAncestor(hwnd, GA_ROOT) != hwnd {
         return false;
      }
   }
   let mut class = [0u16; 64];
   // SAFETY: the buffer's length is passed.
   let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), 64) };
   usize::try_from(len).is_ok_and(|len| String::from_utf16_lossy(&class[..len]) == CLASS)
}

/// Subclasses `hwnd` when it is a new Discord window. True when it was new.
fn attach(hwnd: isize) -> bool {
   if hwnd == 0 || !is_discord_window(hwnd) {
      return false;
   }
   if SLOTS
      .iter()
      .any(|(slot, _)| slot.load(Ordering::Acquire) == hwnd)
   {
      return false;
   }
   let Some((slot, old)) = SLOTS
      .iter()
      .find(|(slot, _)| slot.load(Ordering::Acquire) == 0)
   else {
      log::warn!("window: more than {MAX_WINDOWS} windows, the rest keep Discord's look");
      return false;
   };
   // SAFETY: a window of this process; its procedure is read before ours
   // replaces it.
   let previous = unsafe { GetWindowLongPtrW(hwnd, GWLP_WNDPROC) };
   if previous == 0 {
      return false;
   }
   old.store(previous, Ordering::Release);
   slot.store(hwnd, Ordering::Release);
   // SAFETY: `procedure` forwards every message it does not answer to the
   // procedure stored above, which is in place before the swap.
   let swapped = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, (procedure as WndProc as usize).cast_signed()) };
   if swapped == 0 {
      slot.store(0, Ordering::Release);
      old.store(0, Ordering::Release);
      return false;
   }
   log::info!("window: dressing {hwnd:#x}");
   true
}

fn previous_proc(hwnd: isize) -> Option<isize> {
   SLOTS
      .iter()
      .find(|(slot, _)| slot.load(Ordering::Acquire) == hwnd)
      .map(|(_, old)| old.load(Ordering::Acquire))
      .filter(|&old| old != 0)
}

fn release(hwnd: isize) {
   for (slot, old) in &SLOTS {
      if slot.load(Ordering::Acquire) == hwnd {
         slot.store(0, Ordering::Release);
         old.store(0, Ordering::Release);
      }
   }
   FRAMED.store(!windows().is_empty() && NATIVE.load(Ordering::Acquire), Ordering::Release);
}

/// Tells [`crate::channel_hold`] where a click or wheel turn landed. Wheel
/// messages, `screen`, carry screen coordinates, clicks the window's own.
fn note_touch(hwnd: isize, lparam: isize, screen: bool) {
   let mut point = Point {
      x: i32::from(lparam as u16 as i16),
      y: i32::from((lparam >> 16) as u16 as i16),
   };
   // SAFETY: `point` is this thread's own and `hwnd` its own window.
   if screen && unsafe { ScreenToClient(hwnd, &raw mut point) } == 0 {
      return;
   }
   // SAFETY: as above.
   let scale = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0;
   crate::channel_hold::touched(point.x as f32 / scale, point.y as f32 / scale, screen);
}

/// Whether `y` is below a caption of `caption` pixels under a frame of `frame`
/// pixels, in a window whose top edge is at `top`.
const fn past_caption(y: i32, top: i32, frame: i32, caption: i32) -> bool {
   y >= top + frame + caption
}

/// Whether the screen point in `lparam` is below Windows' caption, measured
/// from the window's edge rather than from the client area Windows worked out.
fn below_caption(hwnd: isize, lparam: isize) -> bool {
   let mut rect = Rect::default();
   // SAFETY: fills the struct passed; the metrics are plain calls.
   unsafe {
      if GetWindowRect(hwnd, &raw mut rect) == 0 {
         return false;
      }
      let dpi = GetDpiForWindow(hwnd).max(96);
      past_caption(
         i32::from((lparam >> 16) as u16 as i16),
         rect.top,
         GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi),
         GetSystemMetricsForDpi(SM_CYCAPTION, dpi),
      )
   }
}

/// Records once what the window looked like when Windows took its content for
/// the caption, and has Windows lay the frame out again.
fn caption_spread(hwnd: isize, lparam: isize) {
   static SEEN: AtomicBool = AtomicBool::new(false);
   if SEEN.swap(true, Ordering::AcqRel) {
      return;
   }
   let (mut rect, mut client) = (Rect::default(), Rect::default());
   // SAFETY: each call fills the struct passed or reads the live window.
   let (style, front) = unsafe {
      GetWindowRect(hwnd, &raw mut rect);
      GetClientRect(hwnd, &raw mut client);
      (GetWindowLongPtrW(hwnd, GWL_STYLE), GetForegroundWindow() == hwnd)
   };
   log::warn!(
      "window: Windows took the content for the title bar at {:#x}, kept it clickable; window \
       {rect:?}, content {client:?}, style {style:#x}, in front {front}",
      lparam as u32
   );
   frame(hwnd);
}

/// How far a wheel message turns, from its `wparam`'s high word.
fn wheel_delta(wparam: usize) -> i32 {
   i32::from((wparam >> 16) as u16 as i16)
}

/// Folds the posted wheel messages waiting behind this one into it. Windows
/// hands out posted messages before clicks and painting, so while Discord is
/// busy an auto-scroll tool's turns pile up, hold the window still, then play
/// out long after the scroll ended. What a stall piled up past the limit goes.
fn merge_wheel(hwnd: isize, msg: u32, wparam: usize) -> usize {
   let mut total = wheel_delta(wparam);
   let mut merged = false;
   // Bounded, so a tool that posts without end cannot hold the thread here.
   for _ in 0..1024 {
      // SAFETY: an all-zero `Msg` is a valid one.
      let mut next: Msg = unsafe { std::mem::zeroed() };
      // SAFETY: `next` is this thread's own buffer and `hwnd` its own window.
      if unsafe { PeekMessageW(&raw mut next, hwnd, msg, msg, PM_REMOVE_POSTED) } == 0 {
         break;
      }
      if next.message == WM_QUIT {
         // The quit message ignores the range asked for, so it goes back.
         // SAFETY: posts to this thread's own queue.
         unsafe { PostQuitMessage(next.wparam as i32) };
         break;
      }
      total += wheel_delta(next.wparam);
      merged = true;
   }
   if !merged {
      return wparam;
   }
   let delta = total.clamp(-WHEEL_LIMIT, WHEEL_LIMIT) as i16 as u16;
   (wparam & 0xFFFF) | (usize::from(delta) << 16)
}

unsafe extern "system" fn procedure(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
   let Some(old) = previous_proc(hwnd) else {
      // SAFETY: the default procedure takes any window message.
      return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
   };
   // SAFETY: GPUI's procedure, which this one replaced, with its own message.
   let forward = || unsafe { CallWindowProcW(old, hwnd, msg, wparam, lparam) };
   // SAFETY: the default procedure takes any window message.
   let default = || unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
   let native = NATIVE.load(Ordering::Acquire);
   match msg {
      WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
         note_touch(hwnd, lparam, true);
         let wparam = merge_wheel(hwnd, msg, wparam);
         // SAFETY: as `forward`, with the turns folded together.
         unsafe { CallWindowProcW(old, hwnd, msg, wparam, lparam) }
      },
      WM_LBUTTONDOWN | WM_LBUTTONUP => {
         note_touch(hwnd, lparam, false);
         forward()
      },
      WM_KEYDOWN | WM_SYSKEYDOWN => {
         // SAFETY: reads this thread's own keyboard state.
         let ctrl = unsafe { GetKeyState(VK_CONTROL) } < 0;
         if wparam == VK_RETURN || ctrl || msg == WM_SYSKEYDOWN {
            crate::channel_hold::keyed();
         }
         forward()
      },
      WM_NCDESTROY => {
         // SAFETY: puts GPUI's procedure back before the window goes.
         unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, old) };
         release(hwnd);
         forward()
      },
      // Windows lays out and draws the frame, caption and buttons, so snap
      // layouts, the system menu and the caption's drag work as in any app.
      WM_NCCALCSIZE
      | WM_NCPAINT
      | WM_NCMOUSEMOVE..=WM_NCXBUTTONDBLCLK
      | WM_NCMOUSEHOVER
      | WM_NCMOUSELEAVE
         if native =>
      {
         default()
      },
      WM_NCACTIVATE if native => {
         post(POST_REFRESH);
         default()
      },
      // Below the frame and the title strip everything is content, decided
      // by where the point is. GPUI's handler answers from the last control
      // the mouse was over, so one stale drag area, such as one left behind
      // when the call view mounts, turned the whole window into a title bar
      // that took every click as a drag until Discord restarted.
      WM_NCHITTEST if body_point(hwnd, lparam) => {
         if native && default() == HTCAPTION {
            caption_spread(hwnd, lparam);
         }
         HTCLIENT
      },
      WM_NCHITTEST if native => {
         let hit = default();
         if hit == HTCAPTION && below_caption(hwnd, lparam) {
            // Clicks on the content would drag the window instead.
            caption_spread(hwnd, lparam);
            return HTCLIENT;
         }
         if hit != HTCLIENT {
            return hit;
         }
         client_hit(hwnd, lparam, forward)
      },
      WM_GETMINMAXINFO => {
         let ret = forward();
         if NO_MIN.load(Ordering::Acquire) && lparam != 0 {
            // SAFETY: the system passes a live `MINMAXINFO` in `lparam`.
            unsafe {
               let info = &mut *(lparam as *mut MinMaxInfo);
               info.min_track = Point {
                  x: GetSystemMetrics(SM_CXMINTRACK),
                  y: GetSystemMetrics(SM_CYMINTRACK),
               };
            }
         }
         ret
      },
      WM_DPICHANGED => {
         post(POST_ICONS);
         forward()
      },
      WM_ACTIVATE
      | WM_SHOWWINDOW
      | WM_SETTINGCHANGE
      | WM_THEMECHANGED
      | WM_DWMCOMPOSITIONCHANGED
      | WM_POWERBROADCAST
      | WM_EXITSIZEMOVE => {
         post(POST_REFRESH);
         forward()
      },
      WM_SIZE if wparam == SIZE_MAXIMIZED || wparam == 0 => {
         post(POST_REFRESH);
         forward()
      },
      _ => forward(),
   }
}

/// The x and y of a hit test's screen point: two signed 16-bit halves,
/// negative left of and above the primary monitor.
fn screen_point(lparam: isize) -> Point {
   let [x_low, x_high, y_low, y_high, ..] = lparam.to_le_bytes();
   Point {
      x: i32::from(i16::from_le_bytes([x_low, x_high])),
      y: i32::from(i16::from_le_bytes([y_low, y_high])),
   }
}

/// Whether `point` lies inside `rect` past its resize edges and below a
/// `header` of caption and title strip.
const fn in_body(rect: &Rect, point: Point, edge_x: i32, edge_y: i32, header: i32) -> bool {
   point.x >= rect.left + edge_x
      && point.x < rect.right - edge_x
      && point.y >= rect.top + edge_y + header
      && point.y < rect.bottom - edge_y
}

/// Whether the screen point in `lparam` is over the window's content: past
/// the resize edges and below the caption and the title strip, measured from
/// the window's own rectangle with either frame.
fn body_point(hwnd: isize, lparam: isize) -> bool {
   let mut rect = Rect::default();
   // SAFETY: fills the struct passed; the metrics are plain calls.
   unsafe {
      if GetWindowRect(hwnd, &raw mut rect) == 0 {
         return false;
      }
      let dpi = GetDpiForWindow(hwnd).max(96);
      let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
      let edge_x = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + pad;
      let edge_y = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + pad;
      let caption = GetSystemMetricsForDpi(SM_CYCAPTION, dpi);
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_possible_wrap,
         reason = "the strip is a few dozen pixels and a DPI far below 2^31"
      )]
      let strip = (crate::title_bar::STRIP_PX as i32 * dpi as i32 + 95) / 96;
      in_body(&rect, screen_point(lparam), edge_x, edge_y, caption + strip)
   }
}

/// What a point in the client area that is not plain content is: one in the
/// title strip asks Discord, but a drag only counts over the strip's empty
/// part, never over the plugin buttons or the back and forward arrows.
fn client_hit(hwnd: isize, lparam: isize, forward: impl FnOnce() -> isize) -> isize {
   let mut point = screen_point(lparam);
   let mut client = Rect::default();
   // SAFETY: `hwnd` is the live window this message came for, and both
   // pointers are to locals these calls fill.
   let (known, dpi) = unsafe {
      (
         ScreenToClient(hwnd, &raw mut point) != 0 && GetClientRect(hwnd, &raw mut client) != 0,
         GetDpiForWindow(hwnd).max(96),
      )
   };
   if !known || point.x < 0 || point.x >= client.right || point.y >= client.bottom {
      return HTCLIENT;
   }
   #[expect(clippy::cast_precision_loss, reason = "a DPI is far below 2^23")]
   let scale = dpi as f32 / 96.0;
   let hidden = HIDE_ROW.load(Ordering::Acquire);
   strip_hit(
      point.y,
      scale,
      hidden,
      || (!hidden || title_buttons()) && crate::title_bar::drags(point.x, point.y, client.right, scale),
      forward,
   )
}

/// The hit test for a client point `y` pixels down. Below the title strip it
/// is content. In the strip with Discord's row hidden, only the empty part
/// drags, and only while plugin buttons fill the rest; with the row shown,
/// Discord's own answer stands, except that its edges and buttons sit where
/// Windows' frame is now and a drag needs the empty part too.
fn strip_hit(
   y: i32,
   scale: f32,
   hidden: bool,
   empty: impl FnOnce() -> bool,
   forward: impl FnOnce() -> isize,
) -> isize {
   #[expect(clippy::cast_precision_loss, reason = "a client y is far below 2^23")]
   let below = y as f32 >= crate::title_bar::STRIP_PX * scale;
   if y < 0 || below {
      return HTCLIENT;
   }
   if hidden {
      return if empty() { HTCAPTION } else { HTCLIENT };
   }
   match forward() {
      HTLEFT..=HTBOTTOMRIGHT | HTSYSMENU | HTMINBUTTON | HTMAXBUTTON | HTCLOSE | HTHELP => HTCLIENT,
      HTCAPTION => {
         if empty() {
            HTCAPTION
         } else {
            HTCLIENT
         }
      },
      hit => hit,
   }
}

/// Gives `hwnd` Windows' frame or GPUI's, per the setting.
fn frame(hwnd: isize) {
   let native = NATIVE.load(Ordering::Acquire);
   FRAMED.store(native && !windows().is_empty(), Ordering::Release);
   // SAFETY: asks the window's own thread to lay its frame out again, without
   // waiting on it.
   unsafe {
      SetWindowPos(
         hwnd,
         0,
         0,
         0,
         0,
         0,
         SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
      )
   };
}

/// Whether the glass can show: it is on, Windows' transparency effects are
/// on, battery saver is off or allowed, and an unfocused window keeps it.
fn glass_wanted(config: &WindowConfig) -> bool {
   if config.glass == Glass::Off || !transparency_on() {
      return false;
   }
   if !config.battery_glass && battery_saver_on() {
      return false;
   }
   config.unfocused == Unfocused::Keep || focused()
}

fn transparency_on() -> bool {
   let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
   let value = wide("EnableTransparency");
   let (mut data, mut size) = (1u32, 4u32);
   // SAFETY: a DWORD read into a 4-byte buffer whose size is passed.
   let status = unsafe {
      RegGetValueW(
         HKEY_CURRENT_USER,
         key.as_ptr(),
         value.as_ptr(),
         RRF_RT_REG_DWORD,
         ptr::null_mut(),
         (&raw mut data).cast(),
         &raw mut size,
      )
   };
   status != 0 || data != 0
}

fn battery_saver_on() -> bool {
   let mut status = PowerStatus::default();
   // SAFETY: fills the struct passed.
   unsafe { GetSystemPowerStatus(&raw mut status) != 0 && status.status_flag == BATTERY_SAVER_ON }
}

fn focused() -> bool {
   // SAFETY: plain call.
   let front = unsafe { GetForegroundWindow() };
   windows().contains(&front)
}

/// Works out whether the glass shows and dresses every window for it,
/// re-theming Discord when that changed. The flag means confirmed: it only
/// goes on when every window took the backdrop, so glazed surfaces never
/// sit over GPUI's clear with nothing behind them (the opaque-until-drawn
/// rule `backdrop.rs` uses for theme shaders).
fn refresh_glass() {
   enumerate();
   let config = super::load();
   // Before any surface turns translucent, so none is drawn over white.
   let wanted = config.glass != Glass::Off && clear_through() && glass_wanted(&config);
   let hwnds = windows();
   // No window yet confirms nothing, so a later window is confirmed by
   // `shown` instead of inheriting a live flag earned by an empty list.
   let mut confirmed = wanted && !hwnds.is_empty();
   for &hwnd in &hwnds {
      if wanted {
         let landed = dress(hwnd, &config, true);
         confirmed = confirmed && landed;
      } else {
         dress(hwnd, &config, false);
      }
   }
   let unconfirmed = wanted && !confirmed && !hwnds.is_empty();
   if unconfirmed && !BACKDROP_WARNED.swap(true, Ordering::AcqRel) {
      log::warn!("window: glass backdrop did not land, surfaces stay opaque");
      for &hwnd in &hwnds {
         dress(hwnd, &config, false);
      }
   }
   let live = confirmed;
   if GLASS_LIVE.swap(live, Ordering::AcqRel) != live {
      log::info!("window: glass {}", if live { "on" } else { "off" });
      crate::mana_theme::glass_changed();
   }
}

fn set_attribute(hwnd: isize, attribute: u32, value: u32) {
   // SAFETY: a 4-byte value whose size is passed; a stale window fails.
   unsafe { DwmSetWindowAttribute(hwnd, attribute, (&raw const value).cast(), 4) };
}

fn composition() -> Option<CompositionFn> {
   static FOUND: OnceLock<Option<CompositionFn>> = OnceLock::new();
   *FOUND.get_or_init(|| {
      let user32 = wide("user32.dll");
      // SAFETY: user32 is loaded in every GUI process; the export has this
      // signature on every Windows 10 and 11 build.
      unsafe {
         let module = GetModuleHandleW(user32.as_ptr());
         let found = GetProcAddress(module, c"SetWindowCompositionAttribute".as_ptr().cast());
         (!found.is_null()).then(|| std::mem::transmute::<*mut c_void, CompositionFn>(found))
      }
   })
}

/// Applies the accent policy, true when Windows took it. A failed call is
/// logged once a run, since refreshing would otherwise repeat it forever.
fn accent(hwnd: isize, state: u32, tint: u32) -> bool {
   let Some(set) = composition() else {
      if state != ACCENT_DISABLED && !ACCENT_WARNED.swap(true, Ordering::AcqRel) {
         log::warn!("window: SetWindowCompositionAttribute is unavailable, glass cannot show");
      }
      return false;
   };
   let mut policy = AccentPolicy {
      state,
      flags: if state == ACCENT_DISABLED { 0 } else { ACCENT_ALL_BORDERS },
      gradient: tint,
      animation: 0,
   };
   let mut data = CompositionData {
      attribute: WCA_ACCENT_POLICY,
      data:      (&raw mut policy).cast(),
      size:      size_of::<AccentPolicy>(),
   };
   // SAFETY: the policy outlives the call, and its size is passed.
   let landed = unsafe { set(hwnd, &raw mut data) } != 0;
   if !landed && state != ACCENT_DISABLED && !ACCENT_WARNED.swap(true, Ordering::AcqRel) {
      log::warn!("window: SetWindowCompositionAttribute accent {state} failed on {hwnd:#x}");
   }
   landed
}

fn blur_behind(hwnd: isize, on: bool) -> bool {
   // SAFETY: a region covering the whole window, deleted once DWM took it.
   unsafe {
      let region = if on { CreateRectRgn(0, 0, -1, -1) } else { 0 };
      let blur = BlurBehind {
         flags:     DWM_BB_ENABLE | if on { DWM_BB_BLURREGION } else { 0 },
         enable:    i32::from(on),
         region,
         maximized: 0,
      };
      let landed = DwmEnableBlurBehindWindow(hwnd, &raw const blur) == 0;
      if region != 0 {
         DeleteObject(region);
      }
      landed
   }
}

fn extend(hwnd: isize, whole: bool) -> bool {
   let side = if whole { -1 } else { 0 };
   let margins = Margins {
      left:   side,
      right:  side,
      top:    side,
      bottom: side,
   };
   // SAFETY: margins whose lifetime spans the call.
   let landed = unsafe { DwmExtendFrameIntoClientArea(hwnd, &raw const margins) };
   landed == 0
}

/// The house glass sheet on `hwnd`, or the solid fallback when `live` is
/// false: dark mode, corners, then the backdrop, the accent and the caption.
/// True when no backdrop is needed, or when every part of a live backdrop
/// landed on this window.
fn dress(hwnd: isize, config: &WindowConfig, live: bool) -> bool {
   set_attribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
   set_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, match config.corners {
      Corners::Round => 2,
      Corners::Small => 3,
      Corners::Square => 1,
   });
   // Never a system backdrop: the accent policy carries the blur and tint.
   set_attribute(
      hwnd,
      DWMWA_SYSTEMBACKDROP_TYPE,
      if live { DWMSBT_NONE } else { DWMSBT_AUTO },
   );
   accent(hwnd, ACCENT_DISABLED, 0);
   let native = NATIVE.load(Ordering::Acquire);
   let mut landed = true;
   if live {
      let blurred = blur_behind(hwnd, true);
      let state = if config.glass == Glass::Clear {
         ACCENT_TRANSPARENT
      } else {
         ACCENT_ACRYLIC
      };
      let accented = accent(hwnd, state, config.accent_tint());
      let extended = extend(hwnd, true);
      landed = blurred && accented && extended;
      set_attribute(hwnd, DWMWA_CAPTION_COLOR, COLOR_NONE);
   } else {
      blur_behind(hwnd, false);
      extend(hwnd, false);
      let solid = config.tint;
      set_attribute(
         hwnd,
         DWMWA_CAPTION_COLOR,
         if native {
            u32::from(solid.r) | u32::from(solid.g) << 8 | u32::from(solid.b) << 16
         } else {
            COLOR_DEFAULT
         },
      );
   }
   set_attribute(
      hwnd,
      DWMWA_TEXT_COLOR,
      if native { MOCHA_TEXT } else { COLOR_DEFAULT },
   );
   !live || landed
}

/// The icon file for `config`, written to Sunbird's home for the built-in
/// ones, or `None` for Discord's own.
fn icon_file(config: &WindowConfig) -> Option<PathBuf> {
   let (name, bytes) = match config.icon {
      Icon::Discord => return None,
      Icon::Custom => return custom_icon(&config.icon_path),
      Icon::Mocha => ("halocord-mocha.ico", MOCHA_ICO),
      Icon::Green => ("halocord.ico", GREEN_ICO),
   };
   let dir = phoenix_runtime::state()?.home.join("icons");
   let path = dir.join(name);
   let current = std::fs::read(&path).is_ok_and(|on_disk| on_disk == bytes);
   if !current {
      let written = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, bytes));
      if let Err(err) = written {
         log::warn!("window: {}: {err}", path.display());
         return None;
      }
   }
   Some(path)
}

/// A custom `.ico` as it is, or a `.png` wrapped in a one-image `.ico` in
/// Sunbird's home, since Windows loads icons only from `.ico` files.
fn custom_icon(raw: &str) -> Option<PathBuf> {
   let path = PathBuf::from(raw.trim().trim_matches('"'));
   let bytes = match std::fs::read(&path) {
      Ok(bytes) => bytes,
      Err(err) => {
         log::warn!("window: icon {}: {err}", path.display());
         return None;
      },
   };
   if bytes.starts_with(&[0, 0, 1, 0]) {
      return Some(path);
   }
   let Some(ico) = png_to_ico(&bytes) else {
      log::warn!("window: icon {} is not a .ico or a .png", path.display());
      return None;
   };
   let out = phoenix_runtime::state()?.home.join("icons").join("custom.ico");
   let written = out
      .parent()
      .map_or(Ok(()), std::fs::create_dir_all)
      .and_then(|()| std::fs::write(&out, ico));
   match written {
      Ok(()) => Some(out),
      Err(err) => {
         log::warn!("window: {}: {err}", out.display());
         None
      },
   }
}

/// `png` as the one image of an `.ico`, which Windows reads PNG-compressed.
fn png_to_ico(png: &[u8]) -> Option<Vec<u8>> {
   const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
   if !png.starts_with(SIGNATURE) || png.get(12..16)? != b"IHDR" {
      return None;
   }
   let dimension = |at: usize| -> Option<u8> {
      let value = u32::from_be_bytes(png.get(at..at + 4)?.try_into().ok()?);
      // 0 stands for 256 and larger.
      Some(u8::try_from(value).ok().filter(|&value| value != 0).unwrap_or(0))
   };
   let (width, height) = (dimension(16)?, dimension(20)?);
   let size = u32::try_from(png.len()).ok()?;
   let mut ico = Vec::with_capacity(22 + png.len());
   ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
   ico.extend_from_slice(&[width, height, 0, 0, 1, 0, 32, 0]);
   ico.extend_from_slice(&size.to_le_bytes());
   ico.extend_from_slice(&22u32.to_le_bytes());
   ico.extend_from_slice(png);
   Some(ico)
}

fn load_icon(path: &Path, size: i32) -> isize {
   let path = wide_path(path);
   // SAFETY: a NUL-terminated path; a bad file returns 0.
   unsafe { LoadImageW(0, path.as_ptr(), IMAGE_ICON, size, size, LR_LOADFROMFILE) }
}

/// Loads the tray icon again when the icon setting changed, dropping the
/// window icons so they load again at each window's DPI.
fn load_icons(config: &WindowConfig) {
   let key = Some((config.icon, config.icon_path.clone()));
   let mut icons = ICONS.lock().unwrap_or_else(PoisonError::into_inner);
   if icons.key == key {
      return;
   }
   icons.key = key;
   let file = icon_file(config);
   if config.icon == Icon::Custom && file.is_none() {
      phoenix_ui_desktop::toast("HaloCord could not use that icon file, so Discord's icon shows.");
   }
   icons.file.clone_from(&file);
   let old_tray = std::mem::take(&mut icons.tray);
   if let Some(file) = &file {
      // SAFETY: plain calls.
      let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) };
      icons.tray = load_icon(file, size);
   }
   TRAY_ICON.store(icons.tray, Ordering::Release);
   let stale = std::mem::take(&mut icons.loaded);
   drop(icons);
   set_tray_icon();
   // The windows and tray take the new icons first, so none shows a freed one.
   for hwnd in windows() {
      set_icons_on(hwnd, 0, 0);
   }
   // SAFETY: icons this module loaded, now shown nowhere.
   unsafe {
      if old_tray != 0 {
         DestroyIcon(old_tray);
      }
      for (_, big, small) in stale {
         DestroyIcon(big);
         DestroyIcon(small);
      }
   }
}

/// Puts the chosen icon on every window and its class, or Discord's back.
fn set_window_icons(config: &WindowConfig) {
   load_icons(config);
   let file = ICONS.lock().unwrap_or_else(PoisonError::into_inner).file.clone();
   for hwnd in windows() {
      let Some(file) = &file else {
         set_icons_on(hwnd, 0, 0);
         continue;
      };
      // SAFETY: plain call on a window of this process.
      let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
      let mut icons = ICONS.lock().unwrap_or_else(PoisonError::into_inner);
      let (big, small) = if let Some(&(_, big, small)) =
         icons.loaded.iter().find(|(at, ..)| *at == dpi)
      {
         (big, small)
      } else {
         // SAFETY: plain calls.
         let (big_size, small_size) = unsafe {
            (GetSystemMetricsForDpi(SM_CXICON, dpi), GetSystemMetricsForDpi(SM_CXSMICON, dpi))
         };
         let pair = (load_icon(file, big_size), load_icon(file, small_size));
         if pair.0 == 0 || pair.1 == 0 {
            log::warn!("window: {} did not load as an icon", file.display());
            continue;
         }
         icons.loaded.push((dpi, pair.0, pair.1));
         pair
      };
      drop(icons);
      set_icons_on(hwnd, big, small);
   }
}

/// Sets `hwnd`'s icons, or with zeros puts back the class's own.
fn set_icons_on(hwnd: isize, big: isize, small: isize) {
   let mut icons = ICONS.lock().unwrap_or_else(PoisonError::into_inner);
   // SAFETY: reads and writes of a window of this process; the class icons
   // are read once, before the first change.
   unsafe {
      let class_big = *icons
         .class_big
         .get_or_insert_with(|| GetClassLongPtrW(hwnd, GCLP_HICON));
      let class_small = *icons
         .class_small
         .get_or_insert_with(|| GetClassLongPtrW(hwnd, GCLP_HICONSM));
      drop(icons);
      let (class_big, class_small) = if big == 0 {
         (class_big.cast_signed(), class_small.cast_signed())
      } else {
         (big, small)
      };
      SetClassLongPtrW(hwnd, GCLP_HICON, class_big);
      SetClassLongPtrW(hwnd, GCLP_HICONSM, class_small);
      let mut result = 0;
      for (kind, icon) in [(ICON_BIG, big), (ICON_SMALL, small)] {
         SendMessageTimeoutW(
            hwnd,
            WM_SETICON,
            kind,
            icon,
            SMTO_ABORTIFHUNG,
            1000,
            &raw mut result,
         );
      }
   }
}

/// The window's big icon, for the proof that it changed.
pub fn window_icon(hwnd: isize) -> usize {
   let mut result = 0;
   // SAFETY: a read of a window of this process.
   unsafe {
      SendMessageTimeoutW(hwnd, WM_GETICON, ICON_BIG, 0, SMTO_ABORTIFHUNG, 1000, &raw mut result)
   };
   result
}

/// Points Discord's `Shell_NotifyIconW` import at [`notify`].
fn install_tray() {
   // SAFETY: walks and patches the executable's own import table before
   // Discord's threads call through it.
   match unsafe { patch_import(b"shell32.dll", b"Shell_NotifyIconW", notify as NotifyFn as usize) } {
      Some(original) => {
         // SAFETY: the import's own address, with `NotifyFn`'s signature.
         let _ = NOTIFY.set(unsafe { std::mem::transmute::<usize, NotifyFn>(original) });
         log::info!("window: tray icon hooked");
      },
      None => log::warn!("window: Shell_NotifyIconW is not imported, the tray keeps Discord's icon"),
   }
}

/// Swaps the address of `dll!name` in the executable's import table for
/// `detour`, returning the address it held.
///
/// # Safety
///
/// No thread calls the import while it is swapped, and `detour` has its ABI.
unsafe fn patch_import(dll: &[u8], name: &[u8], detour: usize) -> Option<usize> {
   // SAFETY: the executable's own headers, read inside its mapped image.
   unsafe {
      let base = GetModuleHandleW(ptr::null()).expose_provenance();
      let read32 = |at: usize| ptr::with_exposed_provenance::<u32>(at).read_unaligned() as usize;
      let nt = base + read32(base + 0x3C);
      // PE32+ only: the import directory is data directory 1.
      if ptr::with_exposed_provenance::<u16>(nt + 24).read_unaligned() != 0x20B {
         return None;
      }
      let imports = read32(nt + 24 + 112 + 8);
      if imports == 0 {
         return None;
      }
      let c_str = |at: usize| std::ffi::CStr::from_ptr(ptr::with_exposed_provenance(at)).to_bytes();
      let mut descriptor = base + imports;
      loop {
         let name_rva = read32(descriptor + 12);
         if name_rva == 0 {
            return None;
         }
         let (names, thunks) = (read32(descriptor), read32(descriptor + 16));
         if names != 0 && c_str(base + name_rva).eq_ignore_ascii_case(dll) {
            for index in 0.. {
               let entry =
                  ptr::with_exposed_provenance::<u64>(base + names + index * 8).read_unaligned();
               if entry == 0 {
                  break;
               }
               // Imports by ordinal have no name.
               let Ok(rva) = usize::try_from(entry) else {
                  continue;
               };
               if entry >> 63 != 0 || c_str(base + rva + 2) != name {
                  continue;
               }
               let slot = ptr::with_exposed_provenance_mut::<usize>(base + thunks + index * 8);
               let mut protect = 0;
               // 4 is PAGE_READWRITE.
               if VirtualProtect(slot.cast(), 8, 4, &raw mut protect) == 0 {
                  return None;
               }
               let original = slot.read();
               slot.write(detour);
               VirtualProtect(slot.cast(), 8, protect, &raw mut protect);
               return Some(original);
            }
         }
         descriptor += 20;
      }
   }
}

unsafe extern "system" fn notify(message: u32, data: *mut c_void) -> i32 {
   let Some(&original) = NOTIFY.get() else {
      return 0;
   };
   if data.is_null() {
      // SAFETY: forwards Discord's own call.
      return unsafe { original(message, data) };
   }
   // SAFETY: Discord passes a `NOTIFYICONDATAW`, whose first field is its
   // size and which holds at least the fields up to `hIcon`.
   unsafe {
      let base = data.cast::<u8>();
      let size = base.cast::<u32>().read_unaligned() as usize;
      if size < NOTIFY_ICON + 8 {
         return original(message, data);
      }
      let hwnd = base.add(NOTIFY_HWND).cast::<isize>().read_unaligned();
      let id = base.add(NOTIFY_ID).cast::<u32>().read_unaligned();
      let flags = base.add(NOTIFY_FLAGS).cast::<u32>().read_unaligned();
      if message == NIM_DELETE {
         *TRAY.lock().unwrap_or_else(PoisonError::into_inner) = None;
         return original(message, data);
      }
      if (message != NIM_ADD && message != NIM_MODIFY) || flags & NIF_ICON == 0 {
         return original(message, data);
      }
      let icon = base.add(NOTIFY_ICON).cast::<isize>().read_unaligned();
      *TRAY.lock().unwrap_or_else(PoisonError::into_inner) = Some(Tray { hwnd, id, icon });
      let ours = TRAY_ICON.load(Ordering::Acquire);
      if !TRAY_ON.load(Ordering::Acquire) || ours == 0 {
         return original(message, data);
      }
      let mut copy = std::slice::from_raw_parts(base, size.min(4096)).to_vec();
      copy[NOTIFY_ICON..NOTIFY_ICON + 8].copy_from_slice(&ours.to_le_bytes());
      original(message, copy.as_mut_ptr().cast())
   }
}

/// Shows the chosen tray icon, or Discord's own, on the tray icon Discord
/// added.
fn set_tray_icon() {
   let (Some(&original), Some(tray)) = (
      NOTIFY.get(),
      *TRAY.lock().unwrap_or_else(PoisonError::into_inner),
   ) else {
      return;
   };
   let ours = TRAY_ICON.load(Ordering::Acquire);
   let icon = if TRAY_ON.load(Ordering::Acquire) && ours != 0 {
      ours
   } else {
      tray.icon
   };
   // SAFETY: plain call on a window handle, which may be stale.
   if unsafe { IsWindow(tray.hwnd) } == 0 {
      return;
   }
   let mut data = vec![0u8; NOTIFY_SIZE];
   data[..4].copy_from_slice(&u32::try_from(NOTIFY_SIZE).unwrap_or(0).to_le_bytes());
   data[NOTIFY_HWND..NOTIFY_HWND + 8].copy_from_slice(&tray.hwnd.to_le_bytes());
   data[NOTIFY_ID..NOTIFY_ID + 4].copy_from_slice(&tray.id.to_le_bytes());
   data[NOTIFY_FLAGS..NOTIFY_FLAGS + 4].copy_from_slice(&NIF_ICON.to_le_bytes());
   data[NOTIFY_ICON..NOTIFY_ICON + 8].copy_from_slice(&icon.to_le_bytes());
   // SAFETY: a whole `NOTIFYICONDATAW` that outlives the call.
   unsafe { original(NIM_MODIFY, data.as_mut_ptr().cast()) };
}

/// Counts of what is hooked and dressed, for the settings page and `/eval`.
pub fn status() -> String {
   let windows = windows();
   format!(
      "strip {}, title row {}, buttons {}, clear {}, tray {}, windows {}, framed {}, glass {}, icon \
       {:#x}",
      if strip_ready() { "hooked" } else { "not found" },
      if ROW.get().is_some() { "hooked" } else { "not found" },
      if CONTROLS.get().is_some() { "hooked" } else { "not found" },
      if CLEAR.get().is_some() { "found" } else { "not found" },
      if NOTIFY.get().is_some() { "hooked" } else { "not found" },
      windows.len(),
      FRAMED.load(Ordering::Acquire),
      glass_live(),
      windows.first().map_or(0, |&hwnd| window_icon(hwnd)),
   )
}

#[cfg(test)]
mod tests {
   use super::{
      HTBOTTOMRIGHT,
      HTCAPTION,
      HTCLIENT,
      HTCLOSE,
      Msg,
      PeekMessageW,
      Point,
      Rect,
      WM_MOUSEWHEEL,
      WM_QUIT,
      in_body,
      merge_wheel,
      past_caption,
      png_to_ico,
      strip_hit,
      wheel_delta,
      wide,
   };

   #[link(name = "user32")]
   unsafe extern "system" {
      fn CreateWindowExW(
         ex_style: u32,
         class: *const u16,
         name: *const u16,
         style: u32,
         x: i32,
         y: i32,
         cx: i32,
         cy: i32,
         parent: isize,
         menu: isize,
         instance: isize,
         param: isize,
      ) -> isize;
      fn DestroyWindow(hwnd: isize) -> i32;
      fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
   }

   const HWND_MESSAGE: isize = -3;

   #[test]
   fn only_the_top_band_is_the_caption() {
      // A window on a monitor above the main one, at 100%: 8 + 23 pixels.
      assert!(!past_caption(-1060, -1060, 8, 23));
      assert!(!past_caption(-1030, -1060, 8, 23));
      assert!(past_caption(-1029, -1060, 8, 23));
      assert!(past_caption(-60, -1060, 8, 23));
   }

   #[test]
   fn content_on_an_upper_monitor_never_goes_to_a_frame_handler() {
      // The live window on the monitor above the main one, at 100%: 8 pixel
      // edges, then 23 of caption and 32 of strip.
      let rect = Rect { left: 334, top: -1060, right: 2228, bottom: -13 };
      let body = |x, y| in_body(&rect, Point { x, y }, 8, 8, 23 + 32);
      assert!(body(1000, -1060 + 8 + 55));
      assert!(body(1000, -500));
      assert!(body(342, -500));
      assert!(body(2219, -22));
      assert!(!body(1000, -1060 + 8 + 54), "the title strip still asks Discord");
      assert!(!body(1000, -1060), "the top edge still resizes");
      assert!(!body(334, -500), "the left edge still resizes");
      assert!(!body(2220, -500), "the right edge still resizes");
      assert!(!body(1000, -21), "the bottom edge still resizes");
   }

   #[test]
   fn body_never_asks_the_hovered_control_to_classify_a_click() {
      // Below the strip a stale drag hover must not matter: Discord is never
      // asked, so its answer cannot make content a title bar.
      for hidden in [false, true] {
         let hit = strip_hit(40, 1.0, hidden, || true, || panic!("asked Discord for content"));
         assert_eq!(hit, HTCLIENT);
         let hit = strip_hit(64, 2.0, hidden, || true, || panic!("asked Discord for content"));
         assert_eq!(hit, HTCLIENT);
      }
   }

   #[test]
   fn title_controls_stay_clickable_when_the_last_hover_was_a_drag() {
      // Discord says drag, but the point is over a button or the arrows.
      assert_eq!(strip_hit(10, 1.0, false, || false, || HTCAPTION), HTCLIENT);
      assert_eq!(strip_hit(10, 1.0, true, || false, || HTCAPTION), HTCLIENT);
      // Over the empty part a drag still moves the window.
      assert_eq!(strip_hit(10, 1.0, false, || true, || HTCAPTION), HTCAPTION);
      assert_eq!(strip_hit(10, 1.0, true, || true, || panic!("row hidden")), HTCAPTION);
      // GPUI's old frame parts under Windows' frame are content now.
      assert_eq!(strip_hit(10, 1.0, false, || true, || HTCLOSE), HTCLIENT);
      assert_eq!(strip_hit(10, 1.0, false, || true, || HTBOTTOMRIGHT), HTCLIENT);
   }

   fn turn(delta: i16) -> usize {
      usize::from(delta as u16) << 16
   }

   fn with_window(test: impl FnOnce(isize)) {
      let class = wide("STATIC");
      // SAFETY: a message-only window of a system class, gone again below.
      let hwnd = unsafe {
         CreateWindowExW(0, class.as_ptr(), std::ptr::null(), 0, 0, 0, 0, 0, HWND_MESSAGE, 0, 0, 0)
      };
      assert_ne!(hwnd, 0);
      test(hwnd);
      // SAFETY: the window made above, on the thread that made it.
      unsafe { DestroyWindow(hwnd) };
   }

   fn post_turns(hwnd: isize, delta: i16, count: usize) {
      for _ in 0..count {
         // SAFETY: posts to this test's own window.
         assert_ne!(unsafe { PostMessageW(hwnd, WM_MOUSEWHEEL, turn(delta), 0) }, 0);
      }
   }

   fn next_message(hwnd: isize) -> Option<u32> {
      // SAFETY: an all-zero `Msg` is valid, and the peek fills this one.
      unsafe {
         let mut msg: Msg = std::mem::zeroed();
         (PeekMessageW(&raw mut msg, hwnd, 0, 0, 1) != 0).then_some(msg.message)
      }
   }

   #[test]
   fn a_lone_turn_passes_unchanged() {
      with_window(|hwnd| {
         let wparam = turn(1200) | 0x0008;
         assert_eq!(merge_wheel(hwnd, WM_MOUSEWHEEL, wparam), wparam);
      });
   }

   #[test]
   fn waiting_turns_add_up_and_keep_the_keys() {
      with_window(|hwnd| {
         post_turns(hwnd, -40, 3);
         let merged = merge_wheel(hwnd, WM_MOUSEWHEEL, turn(-40) | 0x0008);
         assert_eq!(wheel_delta(merged), -160);
         assert_eq!(merged & 0xFFFF, 0x0008);
      });
   }

   #[test]
   fn a_backlog_is_cut_to_the_limit() {
      with_window(|hwnd| {
         post_turns(hwnd, 120, 300);
         assert_eq!(wheel_delta(merge_wheel(hwnd, WM_MOUSEWHEEL, turn(120))), 360);
         assert_eq!(next_message(hwnd), None);
      });
   }

   #[test]
   fn merging_keeps_a_waiting_quit() {
      with_window(|hwnd| {
         // SAFETY: posts to this test thread's own queue.
         unsafe { super::PostQuitMessage(0) };
         let merged = merge_wheel(hwnd, WM_MOUSEWHEEL, turn(120));
         assert_eq!(wheel_delta(merged), 120);
         assert_eq!(next_message(0), Some(WM_QUIT));
      });
   }

   #[test]
   fn wraps_a_png_as_an_ico() {
      let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
      png.extend_from_slice(&64u32.to_be_bytes());
      png.extend_from_slice(&512u32.to_be_bytes());
      let ico = png_to_ico(&png).expect("a png");
      assert_eq!(&ico[..6], &[0, 0, 1, 0, 1, 0]);
      assert_eq!((ico[6], ico[7]), (64, 0));
      assert_eq!(u32::from_le_bytes(ico[14..18].try_into().unwrap()), 24);
      assert_eq!(u32::from_le_bytes(ico[18..22].try_into().unwrap()), 22);
      assert_eq!(&ico[22..], &png[..]);
   }

   #[test]
   fn refuses_what_is_not_a_png() {
      assert!(png_to_ico(b"GIF89a").is_none());
      assert!(png_to_ico(b"").is_none());
   }
}
