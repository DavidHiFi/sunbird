//! The setup window. It does not call `SetForegroundWindow`. The first show
//! uses `SW_SHOWNOACTIVATE`, so opening it does not take the keyboard focus.

use std::{
   ffi::c_void,
   path::PathBuf,
   sync::Mutex,
};

use crate::{
   decide::Channel,
   disk::{
      self,
      Memory,
   },
};

const SW_SHOWNOACTIVATE: i32 = 4;
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_COMMAND: u32 = 0x0111;
const WM_CREATE: u32 = 0x0001;
const WM_SETFONT: u32 = 0x0030;
const WM_CTLCOLORSTATIC: u32 = 0x0138;
const WM_CTLCOLOREDIT: u32 = 0x0133;
const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_GROUP: u32 = 0x0002_0000;
const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const BS_AUTORADIOBUTTON: u32 = 0x0000_0009;
const BS_PUSHBUTTON: u32 = 0x0000_0000;
const ES_AUTOHSCROLL: u32 = 0x0080;
const ES_READONLY: u32 = 0x0800;
const BM_SETCHECK: u32 = 0x00F1;
const EM_SETREADONLY: u32 = 0x00CF;
const BST_CHECKED: usize = 1;
const DEFAULT_GUI_FONT: i32 = 17;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const DPI_AWARE_V2: isize = -4;
/// Catppuccin Mocha base `#1e1e2e` as a `COLORREF` (`0x00BBGGRR`).
const BASE: u32 = 0x002E_1E1E;
/// Catppuccin Mocha text `#cdd6f4`.
const TEXT: u32 = 0x00F4_D6CD;

const ID_STABLE: usize = 101;
const ID_PTB: usize = 102;
const ID_CANARY: usize = 103;
const ID_FOLDER: usize = 104;
const ID_DISCORD: usize = 111;
const ID_DISCORD_BROWSE: usize = 112;
const ID_INSTALL: usize = 121;
const ID_INSTALL_BROWSE: usize = 122;
const ID_DO_INSTALL: usize = 131;
const ID_REPAIR: usize = 132;
const ID_UNINSTALL: usize = 133;
const ID_STATUS: usize = 141;

struct Ui {
   local:          PathBuf,
   channel:        Channel,
   custom_discord: Option<PathBuf>,
   hwnd:           isize,
   discord:        isize,
   install:        isize,
   status:         isize,
   radios:         [isize; 4],
}

static UI: Mutex<Option<Ui>> = Mutex::new(None);
static BRUSH: Mutex<isize> = Mutex::new(0);

#[repr(C)]
struct WndClass {
   size:      u32,
   style:     u32,
   proc:      isize,
   cls_extra: i32,
   wnd_extra: i32,
   instance:  isize,
   icon:      isize,
   cursor:    isize,
   brush:     isize,
   menu:      *const u16,
   name:      *const u16,
   icon_sm:   isize,
}

#[repr(C)]
struct Msg {
   hwnd:    isize,
   message: u32,
   _pad:    u32,
   wparam:  usize,
   lparam:  isize,
   time:    u32,
   x:       i32,
   y:       i32,
   private: u32,
}

#[repr(C)]
struct BrowseInfo {
   owner:    isize,
   root:     isize,
   display:  *mut u16,
   title:    *const u16,
   flags:    u32,
   callback: isize,
   param:    isize,
   image:    i32,
}

#[link(name = "user32")]
unsafe extern "system" {
   fn RegisterClassExW(class: *const WndClass) -> u16;
   fn CreateWindowExW(
      ex: u32,
      class: *const u16,
      title: *const u16,
      style: u32,
      x: i32,
      y: i32,
      w: i32,
      h: i32,
      parent: isize,
      menu: isize,
      instance: isize,
      param: *mut c_void,
   ) -> isize;
   fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
   fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
   fn TranslateMessage(msg: *const Msg) -> i32;
   fn DispatchMessageW(msg: *const Msg) -> isize;
   fn PostQuitMessage(code: i32);
   fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
   fn DestroyWindow(hwnd: isize) -> i32;
   fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
   fn SetWindowTextW(hwnd: isize, text: *const u16) -> i32;
   fn GetWindowTextW(hwnd: isize, text: *mut u16, max: i32) -> i32;
   fn LoadCursorW(instance: isize, name: *const u16) -> isize;
   fn GetDpiForWindow(hwnd: isize) -> u32;
   fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
   fn SetProcessDpiAwarenessContext(context: isize) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
   fn GetStockObject(which: i32) -> isize;
   fn CreateSolidBrush(color: u32) -> isize;
   fn SetTextColor(dc: isize, color: u32) -> u32;
   fn SetBkColor(dc: isize, color: u32) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
   fn GetModuleHandleW(name: *const u16) -> isize;
}

#[link(name = "shell32")]
unsafe extern "system" {
   fn SHBrowseForFolderW(info: *mut BrowseInfo) -> isize;
   fn SHGetPathFromIDListW(item: isize, path: *mut u16) -> i32;
}

#[link(name = "ole32")]
unsafe extern "system" {
   fn CoTaskMemFree(ptr: *mut c_void);
}

#[link(name = "dwmapi")]
unsafe extern "system" {
   fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const c_void, size: u32) -> i32;
}

fn wide(text: &str) -> Vec<u16> {
   text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn text_of(hwnd: isize) -> String {
   if hwnd == 0 {
      return String::new();
   }
   let mut buf = vec![0_u16; 4096];
   // SAFETY: `buf` is writable and its length includes the NUL `GetWindowTextW` writes.
   let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
   if len <= 0 {
      return String::new();
   }
   String::from_utf16_lossy(&buf[..len as usize]).trim().to_owned()
}

fn set_text(hwnd: isize, text: &str) {
   if hwnd == 0 {
      return;
   }
   let words = wide(text);
   // SAFETY: `words` is NUL-terminated and outlives the call.
   unsafe { SetWindowTextW(hwnd, words.as_ptr()) };
}

fn px(value: i32, dpi: u32) -> i32 {
   let dpi = if dpi == 0 { 96 } else { dpi };
   i32::try_from(i64::from(value) * i64::from(dpi) / 96).unwrap_or(value)
}

fn child(
   class: &str,
   text: &str,
   style: u32,
   x: i32,
   y: i32,
   w: i32,
   h: i32,
   parent: isize,
   id: usize,
   instance: isize,
   font: isize,
) -> isize {
   let class = wide(class);
   let text = wide(text);
   // SAFETY: both strings are NUL-terminated and outlive the call. The parent
   // window is the one `WM_CREATE` is running for.
   let hwnd = unsafe {
      CreateWindowExW(
         0,
         class.as_ptr(),
         text.as_ptr(),
         style,
         x,
         y,
         w,
         h,
         parent,
         id as isize,
         instance,
         std::ptr::null_mut(),
      )
   };
   if hwnd != 0 && font != 0 {
      // SAFETY: `font` is the stock GUI font, which the process does not free.
      unsafe { SendMessageW(hwnd, WM_SETFONT, font as usize, 1) };
   }
   hwnd
}

fn browse(owner: isize, title: &str) -> Option<PathBuf> {
   let mut display = vec![0_u16; 260];
   let title = wide(title);
   let mut info = BrowseInfo {
      owner,
      root: 0,
      display: display.as_mut_ptr(),
      title: title.as_ptr(),
      flags: 0x0001,
      callback: 0,
      param: 0,
      image: 0,
   };
   // SAFETY: `info` and `title` outlive the call. The dialog is only opened
   // after a click on Change folder.
   let item = unsafe { SHBrowseForFolderW(&mut info) };
   if item == 0 {
      return None;
   }
   let mut path = vec![0_u16; 4096];
   // SAFETY: `path` is writable. `item` is a PIDL the shell allocated.
   let ok = unsafe { SHGetPathFromIDListW(item, path.as_mut_ptr()) };
   // SAFETY: `item` came from `SHBrowseForFolderW` and is freed once.
   unsafe { CoTaskMemFree(item as *mut c_void) };
   if ok == 0 {
      return None;
   }
   let len = path.iter().position(|unit| *unit == 0).unwrap_or(path.len());
   let text = String::from_utf16_lossy(&path[..len]);
   (!text.is_empty()).then(|| PathBuf::from(text))
}

fn channel_of(id: usize) -> Option<Channel> {
   match id {
      ID_STABLE => Some(Channel::Stable),
      ID_PTB => Some(Channel::Ptb),
      ID_CANARY => Some(Channel::Canary),
      ID_FOLDER => Some(Channel::Folder),
      _ => None,
   }
}

fn show_channel(ui: &Ui) {
   for (index, hwnd) in ui.radios.iter().enumerate() {
      let on = channel_of(ID_STABLE + index) == Some(ui.channel);
      // SAFETY: `hwnd` is a radio button this window created, or 0.
      unsafe { SendMessageW(*hwnd, BM_SETCHECK, usize::from(on), 0) };
   }
   let path = match ui.channel {
      Channel::Folder => ui.custom_discord.clone().unwrap_or_default(),
      channel => crate::decide::discord_folder(channel, &ui.local, None).unwrap_or_default(),
   };
   set_text(ui.discord, &path.display().to_string());
   // SAFETY: the Discord edit belongs to this window.
   unsafe { SendMessageW(ui.discord, EM_SETREADONLY, usize::from(ui.channel != Channel::Folder), 0) };
}

fn status(ui: &Ui, text: &str) {
   set_text(ui.status, text);
}

fn run_verb(ui: &Ui, name: &str) {
   let Some(verb) = crate::decide::Verb::parse(name) else {
      return;
   };
   let install = text_of(ui.install);
   let discord = text_of(ui.discord);
   let custom = if ui.channel == Channel::Folder && !discord.is_empty() {
      Some(PathBuf::from(&discord))
   } else {
      None
   };
   let chosen = if install.is_empty() { None } else { Some(PathBuf::from(&install)) };
   match disk::perform(verb, ui.channel, custom.as_deref(), chosen.as_deref(), &ui.local) {
      Ok(message) => status(ui, &message),
      Err(message) => status(ui, &message),
   }
}

fn on_command(id: usize) {
   if let Some(channel) = channel_of(id) {
      let mut guard = UI.lock().unwrap_or_else(|err| err.into_inner());
      if let Some(ui) = guard.as_mut() {
         if ui.channel == Channel::Folder
            && let text = text_of(ui.discord)
            && !text.is_empty()
         {
            ui.custom_discord = Some(PathBuf::from(text));
         }
         ui.channel = channel;
         show_channel(ui);
      }
      return;
   }
   match id {
      ID_DISCORD_BROWSE | ID_INSTALL_BROWSE => {
         let owner = UI.lock().ok().and_then(|guard| guard.as_ref().map(|ui| ui.hwnd)).unwrap_or(0);
         let title = if id == ID_DISCORD_BROWSE {
            "Discord folder"
         } else {
            "Install folder"
         };
         let Some(picked) = browse(owner, title) else {
            return;
         };
         let mut guard = UI.lock().unwrap_or_else(|err| err.into_inner());
         let Some(ui) = guard.as_mut() else {
            return;
         };
         if id == ID_DISCORD_BROWSE {
            ui.custom_discord = Some(picked.clone());
            ui.channel = Channel::Folder;
            show_channel(ui);
         } else {
            set_text(ui.install, &picked.display().to_string());
            let mut memory = disk::read_memory(&ui.local);
            memory.install = Some(picked);
            if let Err(err) = disk::write_memory(&ui.local, &memory) {
               status(ui, &err);
               return;
            }
         }
         status(ui, "Folder updated.");
      },
      ID_DO_INSTALL => with_ui(|ui| run_verb(ui, "install")),
      ID_REPAIR => with_ui(|ui| run_verb(ui, "repair")),
      ID_UNINSTALL => with_ui(|ui| run_verb(ui, "uninstall")),
      _ => {},
   }
}

fn with_ui(f: impl FnOnce(&Ui)) {
   let guard = UI.lock().unwrap_or_else(|err| err.into_inner());
   if let Some(ui) = guard.as_ref() {
      f(ui);
   }
}

fn paint_dark(wparam: usize) -> isize {
   let dc = wparam as isize;
   // SAFETY: `wparam` is the device context Windows passed for a colour message.
   unsafe {
      SetTextColor(dc, TEXT);
      SetBkColor(dc, BASE);
   }
   BRUSH.lock().ok().copied().unwrap_or(0)
}

unsafe extern "system" fn wnd_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
   match msg {
      WM_CREATE => {
         // SAFETY: stock objects and module handles are process-owned. The
         // child windows are destroyed with this window.
         unsafe { build_children(hwnd) }
         0
      },
      WM_COMMAND => {
         let id = wparam & 0xFFFF;
         if wparam >> 16 == 0 {
            on_command(id);
         }
         0
      },
      WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => paint_dark(wparam),
      WM_CLOSE => {
         // SAFETY: `hwnd` is this window.
         unsafe { DestroyWindow(hwnd) };
         0
      },
      WM_DESTROY => {
         // SAFETY: posting quit ends `GetMessageW` with no focus change.
         unsafe { PostQuitMessage(0) };
         0
      },
      _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
   }
}

unsafe fn build_children(hwnd: isize) {
   // SAFETY: `hwnd` is a real window, so its DPI is the one we lay out for.
   let dpi = unsafe { GetDpiForWindow(hwnd) };
   let s = |value| px(value, dpi);
   // SAFETY: the module handle and the stock font outlive the window.
   let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
   let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
   let label = WS_CHILD | WS_VISIBLE;
   let button = label | WS_TABSTOP | BS_PUSHBUTTON;
   let edit = label | WS_TABSTOP | ES_AUTOHSCROLL;
   let _ = child("STATIC", "Discord version", label, s(24), s(20), s(200), s(20), hwnd, 0, instance, font);
   let radios = [
      child(
         "BUTTON",
         "Stable",
         label | WS_TABSTOP | WS_GROUP | BS_AUTORADIOBUTTON,
         s(24),
         s(46),
         s(110),
         s(24),
         hwnd,
         ID_STABLE,
         instance,
         font,
      ),
      child(
         "BUTTON",
         "PTB",
         label | BS_AUTORADIOBUTTON,
         s(140),
         s(46),
         s(90),
         s(24),
         hwnd,
         ID_PTB,
         instance,
         font,
      ),
      child(
         "BUTTON",
         "Canary",
         label | BS_AUTORADIOBUTTON,
         s(236),
         s(46),
         s(110),
         s(24),
         hwnd,
         ID_CANARY,
         instance,
         font,
      ),
      child(
         "BUTTON",
         "Folder",
         label | BS_AUTORADIOBUTTON,
         s(352),
         s(46),
         s(110),
         s(24),
         hwnd,
         ID_FOLDER,
         instance,
         font,
      ),
   ];
   let _ = child("STATIC", "Discord folder", label, s(24), s(86), s(200), s(18), hwnd, 0, instance, font);
   let discord = child("EDIT", "", edit | ES_READONLY, s(24), s(108), s(430), s(26), hwnd, ID_DISCORD, instance, font);
   let _ = child(
      "BUTTON",
      "Change folder",
      button | WS_GROUP,
      s(464),
      s(106),
      s(140),
      s(30),
      hwnd,
      ID_DISCORD_BROWSE,
      instance,
      font,
   );
   let _ = child("STATIC", "Install folder", label, s(24), s(150), s(200), s(18), hwnd, 0, instance, font);
   let install = child("EDIT", "", edit, s(24), s(172), s(430), s(26), hwnd, ID_INSTALL, instance, font);
   let _ = child(
      "BUTTON",
      "Change folder",
      button,
      s(464),
      s(170),
      s(140),
      s(30),
      hwnd,
      ID_INSTALL_BROWSE,
      instance,
      font,
   );
   let _ = child("BUTTON", "Install", button, s(24), s(220), s(140), s(34), hwnd, ID_DO_INSTALL, instance, font);
   let _ = child("BUTTON", "Repair", button, s(176), s(220), s(140), s(34), hwnd, ID_REPAIR, instance, font);
   let _ = child(
      "BUTTON",
      "Uninstall",
      button,
      s(328),
      s(220),
      s(140),
      s(34),
      hwnd,
      ID_UNINSTALL,
      instance,
      font,
   );
   let status = child("STATIC", "", label, s(24), s(268), s(580), s(70), hwnd, ID_STATUS, instance, font);
   // SAFETY: sizing only, with no activate and no z-order change.
   unsafe {
      SetWindowPos(hwnd, 0, 0, 0, s(660), s(400), SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
   }
   let mut guard = UI.lock().unwrap_or_else(|err| err.into_inner());
   if let Some(ui) = guard.as_mut() {
      ui.hwnd = hwnd;
      ui.discord = discord;
      ui.install = install;
      ui.status = status;
      ui.radios = radios;
      let memory = disk::read_memory(&ui.local);
      if let Some(channel) = memory.channel {
         ui.channel = channel;
      }
      ui.custom_discord = memory.discord.clone();
      let folder = memory
         .install
         .clone()
         .unwrap_or_else(|| crate::decide::default_install(&ui.local));
      set_text(ui.install, &folder.display().to_string());
      show_channel(ui);
      let opening = memory
         .install
         .as_ref()
         .map(|path| format!("Last install folder: {}", path.display()))
         .unwrap_or_else(|| "Choose a Discord version and the install folder.".to_owned());
      set_text(ui.status, &opening);
   }
}

/// Open the window and run it until it closes. The window is shown without
/// being activated.
pub fn open(local: PathBuf) -> Result<(), String> {
   // SAFETY: a process-wide DPI ask. Failure leaves the system default.
   unsafe { SetProcessDpiAwarenessContext(DPI_AWARE_V2) };
   let brush = unsafe { CreateSolidBrush(BASE) };
   if let Ok(mut slot) = BRUSH.lock() {
      *slot = brush;
   }
   {
      let mut guard = UI.lock().map_err(|_| "The setup window is already in use.".to_owned())?;
      if guard.is_some() {
         return Err("The setup window is already open.".into());
      }
      *guard = Some(Ui {
         local,
         channel: Channel::Stable,
         custom_discord: None,
         hwnd: 0,
         discord: 0,
         install: 0,
         status: 0,
         radios: [0; 4],
      });
   }
   // SAFETY: null asks for this process's module.
   let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
   let cursor = unsafe { LoadCursorW(0, 32512 as *const u16) };
   let name = wide("HaloCordSetup");
   let class = WndClass {
      size: std::mem::size_of::<WndClass>() as u32,
      style: 3,
      proc: wnd_proc as isize,
      cls_extra: 0,
      wnd_extra: 0,
      instance,
      icon: 0,
      cursor,
      brush,
      menu: std::ptr::null(),
      name: name.as_ptr(),
      icon_sm: 0,
   };
   // SAFETY: `class.name` points at `name`, which outlives registration.
   unsafe { RegisterClassExW(&class) };
   let title = wide("HaloCord");
   // SAFETY: the class name was just registered. The window is created hidden
   // and shown below without activation.
   let hwnd = unsafe {
      CreateWindowExW(
         0,
         name.as_ptr(),
         title.as_ptr(),
         WS_OVERLAPPEDWINDOW,
         80,
         80,
         660,
         400,
         0,
         0,
         instance,
         std::ptr::null_mut(),
      )
   };
   if hwnd == 0 {
      let _ = UI.lock().map(|mut guard| guard.take());
      return Err("Windows couldn't open the setup window.".into());
   }
   let dark: u32 = 1;
   // SAFETY: attribute 20 is immersive dark mode. The value outlives the call.
   unsafe { DwmSetWindowAttribute(hwnd, 20, (&raw const dark).cast(), 4) };
   // SAFETY: `SW_SHOWNOACTIVATE` shows the window and does not take focus.
   // `SetForegroundWindow` is not called.
   unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
   let mut msg = Msg {
      hwnd: 0,
      message: 0,
      _pad: 0,
      wparam: 0,
      lparam: 0,
      time: 0,
      x: 0,
      y: 0,
      private: 0,
   };
   // SAFETY: `msg` is writable. A zero window reads this thread's messages.
   while unsafe { GetMessageW(&raw mut msg, 0, 0, 0) } > 0 {
      unsafe {
         TranslateMessage(&raw const msg);
         DispatchMessageW(&raw const msg);
      }
   }
   let _ = UI.lock().map(|mut guard| guard.take());
   Ok(())
}

#[cfg(test)]
mod tests {
   use super::{
      BrowseInfo,
      Msg,
      WndClass,
   };

   #[test]
   fn win32_structs_match_the_x64_layout() {
      assert_eq!(std::mem::size_of::<WndClass>(), 80);
      assert_eq!(std::mem::size_of::<Msg>(), 48);
      assert_eq!(std::mem::size_of::<BrowseInfo>(), 64);
      assert_eq!(std::mem::align_of::<WndClass>(), 8);
   }
}
