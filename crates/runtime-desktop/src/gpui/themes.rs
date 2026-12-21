//! The Themes tab: the themes folder's files with a switch each, and the
//! buttons that import, edit, delete and reveal them. One theme shows at a time, as
//! `themes.json` keeps one, so turning one on turns the others off. A theme
//! with `@param` tags gets a gear, whose dialog saves what is picked in
//! `themes.json`.

use std::{
   collections::BTreeMap,
   io::Read as _,
   sync::{
      Arc,
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU64,
         Ordering,
      },
   },
   time::Duration,
};

use phoenix_runtime::{
   Align,
   DialogSize,
   PageControl,
   PageEvent,
   PageKind,
   PageNode,
   Platform as _,
   SelectEntry,
   Space,
   TextStyle,
   fetch::{
      self,
      Request,
   },
};
use phoenix_themes::{
   Param,
   ParamKind,
   Picked,
   ThemeSpec,
   import::{
      self,
      MAX_THEME_BYTES,
   },
   params::{
      parse_hex,
      to_hex,
   },
   read_contained_theme,
};
use serde_json::Value;

use super::{
   Action,
   BtnSize,
   BtnVariant,
   Builder,
   RawDiv,
   plugins::{
      GEAR_SVG,
      card_text,
      frame,
      grid,
   },
};
use crate::{
   gpui_theme::{
      self,
      ThemeFile,
   },
   looks::{
      self,
      Owner,
   },
   mana_theme,
};

/// What the last action did, shown above the themes until the next one.
enum Notice {
   Done(String),
   Failed(String),
}

static NOTICE: Mutex<Option<Notice>> = Mutex::new(None);

/// Which themes the tab lists: every one, only the one showing, or the rest.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ThemeFilter {
   All,
   On,
   Off,
}

impl ThemeFilter {
   const ALL: [Self; 3] = [Self::All, Self::On, Self::Off];

   const fn label(self) -> &'static str {
      match self {
         Self::All => "All",
         Self::On => "On",
         Self::Off => "Off",
      }
   }

   const fn keeps(self, on: bool) -> bool {
      match self {
         Self::All => true,
         Self::On => on,
         Self::Off => !on,
      }
   }

   const fn empty_text(self) -> &'static str {
      match self {
         Self::All => "Import a .theme.css file or link, or put one in the themes folder.",
         Self::On => "No theme is on. Turn one on and it shows here.",
         Self::Off => "Every theme is on.",
      }
   }
}

static THEME_FILTER: Mutex<ThemeFilter> = Mutex::new(ThemeFilter::All);

fn theme_filter() -> ThemeFilter {
   *THEME_FILTER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Picks which themes the tab lists, then redraws it.
pub(super) fn set_filter(filter: ThemeFilter) {
   *THEME_FILTER.lock().unwrap_or_else(PoisonError::into_inner) = filter;
   crate::settings::refresh();
}

/// Shows `result` on the tab, and a failure as a toast too in case the page
/// is gone, then redraws the page.
pub(super) fn report(result: Result<String, String>) {
   let notice = match result {
      Ok(done) => {
         log::info!("sunbird themes: {done}");
         Notice::Done(done)
      },
      Err(err) => {
         log::warn!("sunbird themes: {err}");
         phoenix_ui_desktop::toast(&err);
         Notice::Failed(err)
      },
   };
   *NOTICE.lock().unwrap_or_else(PoisonError::into_inner) = Some(notice);
   crate::settings::refresh();
}

/// Turns `file` on, replacing the theme showing, or off, back to Discord's
/// own colors. Applying writes `themes.json`, so it runs off the UI thread.
pub(super) fn toggle(file: String, on: bool) {
   std::thread::spawn(move || {
      let result = if on {
         looks::apply_file(Owner::Settings, &file).map(|()| format!("Theme {file} on"))
      } else if looks::shown_file().as_deref() == Some(file.as_str()) {
         looks::clear_theme();
         Ok(format!("Theme {file} off"))
      } else {
         Ok(format!("Theme {file} is off"))
      };
      report(result);
   });
}

/// Switches quick CSS on or off, keeping its text, off the UI thread since
/// it writes `themes.json`.
pub(super) fn toggle_quick_css(on: bool) {
   std::thread::spawn(move || {
      let result = mana_theme::set_quick_css_on(on)
         .map(|()| if on { "QuickCSS on" } else { "QuickCSS off" }.to_owned());
      report(result);
   });
}

/// Asks before deleting `file`. Where this build has no dialogs to ask with,
/// the delete runs at once, as the tab's own button already asked for it.
pub(super) fn confirm_delete(file: String) {
   if !crate::modal::hooked() {
      delete(file);
      return;
   }
   use crate::modal::{
      ModalButton,
      ModalSection,
      PageModalSpec,
   };

   let page_id = Arc::new(OnceLock::<u64>::new());
   let cancel_id = Arc::clone(&page_id);
   let delete_id = Arc::clone(&page_id);
   let file_for_delete = file.clone();
   let id = crate::modal::open_page(PageModalSpec {
      title:    format!("Delete {file}?"),
      sections: vec![
         ModalSection::Text {
            title: Some("The theme file goes for good".to_owned()),
            text:  "It is removed from the themes folder, and its saved settings in themes.json \
                    are forgotten. The text cannot be brought back."
               .to_owned(),
         },
         ModalSection::Dialog {
            subtitle: Some("Turning a theme off only hides it. Deleting removes the file.".to_owned()),
            size:     DialogSize::Small,
         },
         ModalSection::Footer(vec![
            ModalButton {
               label:    "Cancel".to_owned(),
               icon:     None,
               size:     None,
               danger:   false,
               primary:  false,
               on_press: Arc::new(move || {
                  if let Some(&id) = cancel_id.get() {
                     crate::modal::close_page(id);
                  }
               }),
            },
            ModalButton {
               label:    "Delete".to_owned(),
               icon:     None,
               size:     None,
               danger:   true,
               primary:  false,
               on_press: Arc::new(move || {
                  if let Some(&id) = delete_id.get() {
                     crate::modal::close_page(id);
                  }
                  delete(file_for_delete.clone());
               }),
            },
         ]),
      ],
      frames:   Vec::new(),
   });
   let _ = page_id.set(id);
}

pub(super) fn delete(file: String) {
   std::thread::spawn(move || {
      if looks::shown_file().as_deref() == Some(file.as_str()) {
         looks::clear_theme();
      }
      // Held until the file is gone, so the theme's dialog closes here, or
      // one opening meanwhile finds the file missing and never shows.
      let opening = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
      let shown = {
         let mut slot = SETTINGS.lock().unwrap_or_else(PoisonError::into_inner);
         if slot.as_ref().is_some_and(|settings| settings.file == file) {
            slot.take()
         } else {
            None
         }
      };
      if let Some(shown) = shown {
         crate::modal::close_page(shown.shown);
         crate::modal::recycle_sliders(shown.tree);
      }
      // A code editor for this file closes with it, so its unsaved text
      // cannot write the file back into the folder.
      let editor = {
         let mut slot = EDITOR.lock().unwrap_or_else(PoisonError::into_inner);
         if slot.as_ref().is_some_and(|editor| {
            matches!(&editor.kind, EditorKind::ThemeCode(f) if f == &file)
         }) {
            slot.take()
         } else {
            None
         }
      };
      if let Some(editor) = editor {
         crate::modal::close_page(editor.shown);
         crate::modal::recycle_sliders(editor.tree);
      }
      let forgot = {
         // After any save in flight and before the next, so a theme imported
         // again under this name starts from its defaults.
         let _turn = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
         UNSAVED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&file);
         if mana_theme::theme_settings(&file).is_empty() {
            Ok(())
         } else {
            mana_theme::set_theme_settings(&file, Picked::new()).inspect_err(|_| {
               // Saved again later, like a pick whose save failed.
               UNSAVED
                  .lock()
                  .unwrap_or_else(PoisonError::into_inner)
                  .insert(file.clone(), Picked::new());
            })
         }
      };
      let deleted = import::delete(&looks::themes_dir(), &file);
      drop(opening);
      if forgot.is_err() {
         save_soon();
      }
      let result = deleted
         .map_err(|err| err.to_string())
         .and_then(|()| {
            forgot.map_err(|err| {
               format!("Deleted {file}, but its settings stay in themes.json for now: {err}")
            })
         })
         .map(|()| format!("Deleted {file}"));
      report(result);
   });
}

/// Checks `bytes` imported as `name` and saves them into the themes folder.
fn save(name: &str, bytes: &[u8]) -> Result<String, String> {
   let theme = import::prepare(name, bytes).map_err(|err| format!("Not imported: {err}"))?;
   let replaced = import::save(&looks::themes_dir(), &theme).map_err(|err| err.to_string())?;
   let verb = if replaced { "Updated" } else { "Imported" };
   Ok(format!("{verb} {}", theme.file))
}

pub(super) fn import_file() {
   std::thread::spawn(|| {
      let Some(path) = phoenix_ui_desktop::pick_path(&phoenix_ui_desktop::Pick::THEME) else {
         return;
      };
      let name = path
         .file_name()
         .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
      // One byte past the cap is enough to refuse it without reading it all.
      let mut bytes = Vec::new();
      let read = std::fs::File::open(&path).and_then(|file| {
         file
            .take(MAX_THEME_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
      });
      let result = match read {
         Ok(_) => save(&name, &bytes),
         Err(err) => Err(format!("Reading {name}: {err}")),
      };
      report(result);
   });
}

/// Asks for a link and imports the theme it serves, over HTTPS only and
/// without Discord's session.
pub(super) fn import_url() {
   crate::modal::open_prompt(crate::modal::Prompt {
      title:     "Theme link (https://.../name.theme.css)".to_owned(),
      on_submit: Arc::new(|url| report(download(&url))),
   });
}

fn download(url: &str) -> Result<String, String> {
   if !url.starts_with("https://") {
      return Err("Theme links must start with https://".to_owned());
   }
   let request = Request {
      url:              url.to_owned(),
      method:           "GET".to_owned(),
      headers:          Vec::new(),
      body:             None,
      follow_redirects: false,
   };
   let response = fetch::send_within(request, |next| next.starts_with("https://"))
      .map_err(|err| format!("Downloading the theme: {err}"))?;
   if !(200..300).contains(&response.status) {
      return Err(format!("Downloading the theme: HTTP {}", response.status));
   }
   save(url, &response.body)
}

const PENCIL_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path \
                          d=\"M4 16.5 L15.5 5 L19 8.5 L7.5 20 H4Z M16.9 3.6 L18.3 2.2 A1.4 1.4 0 \
                          0 1 20.3 2.2 L21.8 3.7 A1.4 1.4 0 0 1 21.8 5.7 L20.4 7.1Z\"/></svg>";

const TRASH_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path \
                         d=\"M9 2 H15 V4 H20 V6 H4 V4 H9Z M5.5 7.5 H18.5 L17.4 20.2 A2 2 0 0 1 \
                         15.4 22 H8.6 A2 2 0 0 1 6.6 20.2Z\"/></svg>";

/// The theme watcher applies what the editor saves to the theme in effect.
pub(super) fn edit(file: String) {
   if !phoenix_themes::valid_theme_file(&file) {
      return;
   }
   let path = looks::themes_dir().join(file);
   std::thread::spawn(move || gpui_theme::edit_file(&path));
}

pub(super) fn open_folder() {
   let dir = looks::themes_dir();
   std::thread::spawn(move || gpui_theme::open_dir(&dir));
}

/// What an editor dialog edits: the shared quick CSS, or one theme file.
#[derive(Clone)]
enum EditorKind {
   QuickCss,
   ThemeCode(String),
}

/// The editor dialog on screen.
struct Editor {
   /// The modal page showing it.
   shown: u64,
   /// What its tree is drawn as, apart from every other page's.
   tree:  u64,
   kind:  EditorKind,
   title: String,
   /// The latest text typed. Quick CSS applies it debounced; a theme file
   /// writes it only on Save.
   text:  String,
}

static EDITOR: Mutex<Option<Editor>> = Mutex::new(None);
/// Node key of the editor's one text box.
const EDITOR_KEY: u32 = 1;
/// How long quick CSS waits after the last keystroke before it applies, so
/// typing does not save `themes.json` on every letter.
const QUICKCSS_AFTER: Duration = Duration::from_millis(300);
/// Counts the quick CSS saves asked for, so the worker sees one asked while
/// it saved.
static QUICKCSS_ASKED: AtomicU64 = AtomicU64::new(0);
/// Whether the quick CSS worker runs, which takes every save asked midway.
static QUICKCSS_SAVING: AtomicBool = AtomicBool::new(false);

/// Opens the quick CSS editor over what `themes.json` holds now.
pub(super) fn open_quick_css() {
   open_editor(EditorKind::QuickCss);
}

/// Opens `file`'s code editor over the text it holds now.
pub(super) fn open_theme_code(file: String) {
   open_editor(EditorKind::ThemeCode(file));
}

fn open_editor(kind: EditorKind) {
   std::thread::spawn(move || {
      if !crate::modal::hooked() {
         return report(Err(
            "Theme editing needs Discord's dialogs, which this build doesn't have".to_owned(),
         ));
      }
      let (title, initial) = match &kind {
         EditorKind::QuickCss => ("QuickCSS".to_owned(), mana_theme::quick_css()),
         EditorKind::ThemeCode(file) => {
            match read_contained_theme(&looks::themes_dir(), file) {
               Ok(text) => {
                  let name = gpui_theme::list(&looks::themes_dir())
                     .into_iter()
                     .find(|theme| &theme.file == file)
                     .map(|theme| theme.name)
                     .filter(|name| !name.is_empty())
                     .unwrap_or_else(|| file.clone());
                  (name, text)
               },
               Err(err) => return report(Err(format!("Reading {file}: {err}"))),
            }
         },
      };
      let tree = NEXT_TREE.fetch_add(1, Ordering::Relaxed);
      let opening = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
      if let EditorKind::ThemeCode(file) = &kind
         && !looks::themes_dir().join(file).is_file()
      {
         return report(Err(format!("{file} was deleted")));
      }
      let mut editor = Editor {
         shown: 0,
         tree,
         kind,
         title,
         text: initial,
      };
      crate::modal::refill_page_fields("");
      let closed: Arc<dyn Fn() + Send + Sync> = Arc::new(move || close_editor(tree));
      editor.shown = crate::modal::open_page_closing(editor_dialog(&editor), Some(closed));
      let older = EDITOR
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .replace(editor);
      drop(opening);
      if let Some(older) = older {
         crate::modal::recycle_sliders(older.tree);
      }
   });
}

/// Forgets the editor drawn as `tree` once it closed, saving quick CSS that
/// is still waiting for its debounce.
fn close_editor(tree: u64) {
   let taken = {
      let mut slot = EDITOR.lock().unwrap_or_else(PoisonError::into_inner);
      if slot.as_ref().is_some_and(|editor| editor.tree == tree) {
         slot.take()
      } else {
         None
      }
   };
   if let Some(editor) = taken {
      crate::modal::recycle_sliders(editor.tree);
      if matches!(editor.kind, EditorKind::QuickCss) {
         let text = editor.text;
         std::thread::spawn(move || {
            if let Err(err) = mana_theme::set_quick_css(&text) {
               report(Err(format!("Saving QuickCSS: {err}")));
            }
         });
      }
   }
}

/// Closes the editor drawn as `tree`, from its Done button.
fn editor_done(tree: u64) {
   let shown = EDITOR
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .filter(|editor| editor.tree == tree)
      .map(|editor| editor.shown);
   if let Some(shown) = shown {
      crate::modal::close_page(shown);
   }
   close_editor(tree);
}

/// What `event` on the editor drawn as `tree` typed. Quick CSS applies it
/// soon; a theme file keeps it until Save.
fn editor_change(tree: u64, event: PageEvent) {
   let PageEvent::Typed(key, text) = event else {
      return;
   };
   if key != EDITOR_KEY {
      return;
   }
   let quick = {
      let mut slot = EDITOR.lock().unwrap_or_else(PoisonError::into_inner);
      let Some(editor) = slot.as_mut().filter(|editor| editor.tree == tree) else {
         return;
      };
      editor.text = text;
      matches!(editor.kind, EditorKind::QuickCss)
   };
   if quick {
      quick_css_soon();
   }
}

/// Applies the editor's quick CSS once typing stops for [`QUICKCSS_AFTER`].
/// One worker saves at a time and takes the saves asked while it saved too.
fn quick_css_soon() {
   QUICKCSS_ASKED.fetch_add(1, Ordering::AcqRel);
   if QUICKCSS_SAVING.swap(true, Ordering::AcqRel) {
      return;
   }
   std::thread::spawn(|| {
      loop {
         std::thread::sleep(QUICKCSS_AFTER);
         let asked = QUICKCSS_ASKED.load(Ordering::Acquire);
         apply_pending_quick_css();
         if QUICKCSS_ASKED.load(Ordering::Acquire) != asked {
            continue;
         }
         QUICKCSS_SAVING.store(false, Ordering::Release);
         if QUICKCSS_ASKED.load(Ordering::Acquire) == asked
            || QUICKCSS_SAVING.swap(true, Ordering::AcqRel)
         {
            break;
         }
      }
   });
}

/// Saves the quick CSS the editor holds now, where it is still open.
fn apply_pending_quick_css() {
   let text = {
      let slot = EDITOR.lock().unwrap_or_else(PoisonError::into_inner);
      match slot.as_ref() {
         Some(editor) if matches!(editor.kind, EditorKind::QuickCss) => Some(editor.text.clone()),
         _ => None,
      }
   };

   if let Some(text) = text
      && let Err(err) = mana_theme::set_quick_css(&text)
   {
      report(Err(format!("Saving QuickCSS: {err}")));
   }
}

/// Empties the quick CSS editor and applies the empty text at once.
fn editor_clear(tree: u64) {
   let (shown, page) = {
      let mut slot = EDITOR.lock().unwrap_or_else(PoisonError::into_inner);
      let Some(editor) = slot.as_mut().filter(|editor| editor.tree == tree) else {
         return;
      };
      editor.text.clear();
      (editor.shown, editor_dialog(editor))
   };
   crate::modal::refill_page_fields("");
   crate::modal::replace_page(shown, page);
   std::thread::spawn(|| {
      if let Err(err) = mana_theme::set_quick_css("") {
         report(Err(format!("Saving QuickCSS: {err}")));
      }
   });
}

/// Puts the theme file's saved text back in its editor.
fn editor_reset(tree: u64) {
   let (shown, page) = {
      let mut slot = EDITOR.lock().unwrap_or_else(PoisonError::into_inner);
      let Some(editor) = slot.as_mut().filter(|editor| editor.tree == tree) else {
         return;
      };
      let EditorKind::ThemeCode(file) = editor.kind.clone() else {
         return;
      };
      match read_contained_theme(&looks::themes_dir(), &file) {
         Ok(text) => {
            editor.text = text;
            (editor.shown, editor_dialog(editor))
         },
         Err(err) => return report(Err(format!("Reading {file}: {err}"))),
      }
   };
   crate::modal::refill_page_fields("");
   crate::modal::replace_page(shown, page);
}

/// Checks the editor's text like an import and writes it to `file`, then
/// shows it again when it is the theme on screen.
fn save_theme_text(file: &str, text: &str) -> Result<String, String> {
   let prepared =
      import::prepare(file, text.as_bytes()).map_err(|err| format!("Not saved: {err}"))?;
   let theme = import::Imported {
      file: file.to_owned(),
      text: text.to_owned(),
      spec: prepared.spec,
   };
   import::save(&looks::themes_dir(), &theme).map_err(|err| err.to_string())?;
   if looks::active_file().as_deref() == Some(file) && mana_theme::is_supported() {
      looks::apply_file(Owner::Settings, file)
         .map_err(|err| format!("Saved {file}, but showing it failed: {err}"))?;
   }
   Ok(format!("Saved {file}"))
}

/// Writes the theme file the editor drawn as `tree` holds, off this thread.
fn editor_save(tree: u64) {
   let snapshot = {
      let slot = EDITOR.lock().unwrap_or_else(PoisonError::into_inner);
      if let Some(editor) = slot.as_ref().filter(|editor| editor.tree == tree) {
         Some((editor.kind.clone(), editor.text.clone()))
      } else {
         None
      }
   };
   let Some((EditorKind::ThemeCode(file), text)) = snapshot else {
      return;
   };
   std::thread::spawn(move || report(save_theme_text(&file, &text)));
}

/// The dialog of `editor`: one multi-line box over its text.
fn editor_dialog(editor: &Editor) -> crate::modal::PageModalSpec {
   let (label, placeholder, subtitle) = match &editor.kind {
      EditorKind::QuickCss => (
         "QuickCSS",
         ":root { --accent-color: #cba6f7; }",
         "Changes show right away and save in themes.json, layered over the theme showing.",
      ),
      EditorKind::ThemeCode(_) => (
         "Theme code",
         "/* Theme code */",
         "Save checks the theme like an import, then writes this file.",
      ),
   };
   let mut root = node(0, PageKind::Column {
      gap:   Space::Lg,
      align: Align::Stretch,
   });
   root.children.push(node(2, PageKind::Text {
      text:  label.to_owned(),
      style: TextStyle::Label,
      color: None,
   }));
   root.children.push(node(EDITOR_KEY, PageKind::Input {
      text: editor.text.clone(),
      placeholder: placeholder.to_owned(),
      search: false,
      multiline: true,
   }));
   let tree = editor.tree;
   let on_event: Arc<dyn Fn(PageEvent) + Send + Sync> =
      Arc::new(move |event| editor_change(tree, event));
   let done_tree = tree;
   let mut buttons = Vec::new();
   match &editor.kind {
      EditorKind::QuickCss => buttons.push(crate::modal::ModalButton {
         label:    "Clear".to_owned(),
         icon:     None,
         size:     None,
         danger:   false,
         primary:  false,
         on_press: Arc::new(move || editor_clear(tree)),
      }),
      EditorKind::ThemeCode(_) => {
         buttons.push(crate::modal::ModalButton {
            label:    "Reset".to_owned(),
            icon:     None,
            size:     None,
            danger:   false,
            primary:  false,
            on_press: Arc::new(move || editor_reset(tree)),
         });
         buttons.push(crate::modal::ModalButton {
            label:    "Save".to_owned(),
            icon:     None,
            size:     None,
            danger:   false,
            primary:  true,
            on_press: Arc::new(move || editor_save(tree)),
         });
      },
   }
   buttons.push(crate::modal::ModalButton {
      label:    "Done".to_owned(),
      icon:     None,
      size:     None,
      danger:   false,
      primary:  matches!(editor.kind, EditorKind::QuickCss),
      on_press: Arc::new(move || editor_done(done_tree)),
   });
   crate::modal::PageModalSpec {
      title:    editor.title.clone(),
      sections: vec![
         crate::modal::ModalSection::Tree {
            page: tree,
            root,
            on_event,
         },
         crate::modal::ModalSection::Dialog {
            subtitle: Some(subtitle.to_owned()),
            size:     DialogSize::Large,
         },
         crate::modal::ModalSection::Footer(buttons),
      ],
      frames:   Vec::new(),
   }
}

/// The settings dialog on screen.
struct Settings {
   /// The modal page showing it.
   shown:  u64,
   /// What its tree is drawn as, apart from every other page's.
   tree:   u64,
   file:   String,
   /// The theme's name.
   title:  String,
   params: Vec<Param>,
   picked: Picked,
}

static SETTINGS: Mutex<Option<Settings>> = Mutex::new(None);
/// Tree ids for settings dialogs, far above the ones wasm pages count up
/// from 1, so their sliders and fields never meet.
static NEXT_TREE: AtomicU64 = AtomicU64::new(1 << 62);
/// Taken while a settings dialog opens and takes [`SETTINGS`], so two quick
/// clicks can't leave one dialog on screen with the other's settings, and
/// while a theme is deleted, so its dialog can't open past that.
static OPENING: Mutex<()> = Mutex::new(());
/// What was picked and not saved yet, by theme file. A pick leaves once
/// `themes.json` holds it, so a failed save stays here to be tried again.
static UNSAVED: Mutex<BTreeMap<String, Picked>> = Mutex::new(BTreeMap::new());
/// Whether the save worker runs, which takes every pick made meanwhile.
static SAVING: AtomicBool = AtomicBool::new(false);
/// Counts the saves asked for, so the worker sees one asked while it wrote.
static ASKED: AtomicU64 = AtomicU64::new(0);
/// Taken while picks are saved or a deleted theme's are forgotten, so a save
/// in flight can't bring back the settings of a theme just deleted.
static WRITING: Mutex<()> = Mutex::new(());
/// How long a save waits for more picks, so dragging a slider writes
/// `themes.json` a few times a second rather than on every frame.
const SAVE_AFTER: Duration = Duration::from_millis(150);
/// Node keys per parameter, so a key tells which one it belongs to.
pub(super) const KEYS: u32 = 8;

pub(super) fn next_tree() -> u64 {
   NEXT_TREE.fetch_add(1, Ordering::Relaxed)
}

/// Opens the dialog of `file`'s `@param` settings, read from the file now.
pub(super) fn open_settings(file: String) {
   std::thread::spawn(move || {
      if !crate::modal::hooked() {
         return report(Err(
            "Theme settings need Discord's dialogs, which this build doesn't have".to_owned(),
         ));
      }
      let read = read_contained_theme(&looks::themes_dir(), &file)
         .and_then(|raw| ThemeSpec::parse_file(&file, &raw));
      let spec = match read {
         Ok(spec) if !spec.meta.params.is_empty() => spec,
         Ok(_) => return report(Err(format!("{file} has no settings"))),
         Err(err) => return report(Err(format!("Reading {file}: {err}"))),
      };
      let tree = next_tree();
      let opening = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
      // Delete holds the lock until the file is gone: a file still here
      // means delete comes later and closes this dialog.
      if !looks::themes_dir().join(&file).is_file() {
         return report(Err(format!("{file} was deleted")));
      }
      // A pick not saved yet, or being saved, is newer than `themes.json`.
      let unsaved = UNSAVED
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .get(&file)
         .cloned();
      let mut settings = Settings {
         shown: 0,
         tree,
         picked: unsaved.unwrap_or_else(|| mana_theme::theme_settings(&file)),
         title: if spec.meta.name.is_empty() {
            file.clone()
         } else {
            spec.meta.name
         },
         file,
         params: spec.meta.params,
      };
      crate::modal::refill_page_fields(&format!("sunbird-tree-{tree}-"));
      let closed: Arc<dyn Fn() + Send + Sync> = Arc::new(move || close(tree));
      settings.shown = crate::modal::open_page_closing(dialog(&settings), Some(closed));
      let older = SETTINGS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .replace(settings);
      drop(opening);
      if let Some(older) = older {
         crate::modal::recycle_sliders(older.tree);
      }
   });
}

/// Forgets the dialog drawn as `tree` once it closed.
fn close(tree: u64) {
   let mut slot = SETTINGS.lock().unwrap_or_else(PoisonError::into_inner);
   if slot.as_ref().is_some_and(|settings| settings.tree == tree) {
      *slot = None;
   }
   drop(slot);
   crate::modal::recycle_sliders(tree);
   // Closing tries again a save that failed, with no new pick needed.
   if !UNSAVED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .is_empty()
   {
      save_soon();
   }
}

/// Closes the dialog drawn as `tree`, from its Done button.
fn done(tree: u64) {
   let shown = SETTINGS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .filter(|settings| settings.tree == tree)
      .map(|settings| settings.shown);
   if let Some(shown) = shown {
      crate::modal::close_page(shown);
   }
   close(tree);
}

/// Picks what `event` on the dialog drawn as `tree` says, then draws it
/// again and saves it soon. `reset` puts every setting back to its default.
fn change(tree: u64, event: Option<PageEvent>) {
   let reset = event.is_none();
   let mut slot = SETTINGS.lock().unwrap_or_else(PoisonError::into_inner);
   let Some(settings) = slot.as_mut().filter(|settings| settings.tree == tree) else {
      return;
   };
   let changed = if let Some(event) = event {
      pick(settings, event)
   } else {
      let had = !settings.picked.is_empty();
      settings.picked.clear();
      had
   };
   if !changed {
      return;
   }
   UNSAVED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .insert(settings.file.clone(), settings.picked.clone());
   let (shown, page) = (settings.shown, dialog(settings));
   drop(slot);
   if reset {
      // The text boxes show what they were created with until refilled.
      crate::modal::refill_page_fields(&format!("sunbird-tree-{tree}-"));
   }
   crate::modal::replace_page(shown, page);
   save_soon();
}

/// What `event` picks for one of `settings`' parameters. False when it
/// picks nothing new, as text that isn't a value yet.
fn pick(settings: &mut Settings, event: PageEvent) -> bool {
   let (key, value) = match event {
      PageEvent::Typed(key, text) => (key, Value::String(text)),
      PageEvent::Toggled(key, on) => (key, Value::Bool(on)),
      // A theme's numbers are sliders, so no pair reports here.
      PageEvent::Pressed(_) | PageEvent::Dragged { .. } | PageEvent::Dismissed => return false,
   };
   let Some(param) = (key / KEYS)
      .checked_sub(1)
      .and_then(|index| settings.params.get(index as usize))
   else {
      return false;
   };
   let value = match (&param.kind, value) {
      (ParamKind::Number { min, max, .. }, Value::String(text)) => {
         let Ok(number) = text.trim().parse::<f64>() else {
            return false;
         };
         // Only a slider snaps: a field keeps what was typed.
         let number = match (min, max) {
            (Some(min), Some(max)) if slides(*min, *max) => snap(number, *min, *max),
            _ => number,
         };
         serde_json::Number::from_f64(number).map(Value::Number)
      },
      (ParamKind::Color { .. }, Value::String(text)) => {
         // Six digits only: "#123" on the way to "#123456" would apply #112233.
         let digits = text.trim();
         let digits = digits.strip_prefix('#').unwrap_or(digits);
         if digits.len() != 6 {
            return false;
         }
         Some(Value::String(format!("#{digits}")))
      },
      (_, value) => Some(value),
   };
   let Some(value) = value.and_then(|value| param.accept(&value)) else {
      return false;
   };
   if param.value(&settings.picked) == value {
      return false;
   }
   settings.picked.insert(param.name.clone(), value);
   true
}

/// Saves what was picked once picks stop for [`SAVE_AFTER`]. One worker
/// saves at a time and takes the picks made while it writes too.
fn save_soon() {
   ASKED.fetch_add(1, Ordering::AcqRel);
   if SAVING.swap(true, Ordering::AcqRel) {
      return;
   }
   std::thread::spawn(|| {
      loop {
         std::thread::sleep(SAVE_AFTER);
         let asked = ASKED.load(Ordering::Acquire);
         save_unsaved();
         if ASKED.load(Ordering::Acquire) != asked {
            continue;
         }
         SAVING.store(false, Ordering::Release);
         // A save asked for between the check and the store saw this worker
         // still running, so it goes on, unless a new worker took over.
         if ASKED.load(Ordering::Acquire) == asked || SAVING.swap(true, Ordering::AcqRel) {
            break;
         }
      }
   });
}

/// Writes every pick [`UNSAVED`] holds. A pick leaves it once saved,
/// unless a newer one for the same theme came meanwhile.
fn save_unsaved() {
   let _turn = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
   let unsaved = UNSAVED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clone();
   for (file, picked) in unsaved {
      if let Err(err) = mana_theme::set_theme_settings(&file, picked.clone()) {
         report(Err(format!("Saving {file}'s settings: {err}")));
         continue;
      }
      let mut unsaved = UNSAVED.lock().unwrap_or_else(PoisonError::into_inner);
      if unsaved.get(&file) == Some(&picked) {
         unsaved.remove(&file);
      }
   }
}

/// A slider's step over `min..max`: a hundredth of it.
fn slider_step(min: f64, max: f64) -> f64 {
   (max - min) / 100.0
}

/// `number` on the slider over `min..max`, which sends an f32: snapped to
/// its step, with the decimals the step has and two more, or as many as
/// `min` and `max` are written with, so 0.125..100.125 keeps 1.125.
fn snap(number: f64, min: f64, max: f64) -> f64 {
   let step = slider_step(min, max);
   snap_to(number, min, max, step, decimals(step) + 2)
}

/// A plugin specifies its own step, including how many decimals it needs.
pub(super) fn snap_step(number: f64, min: f64, max: f64, step: f64) -> f64 {
   snap_to(number, min, max, step, written_decimals(step))
}

fn snap_to(number: f64, min: f64, max: f64, step: f64, places: usize) -> f64 {
   let snapped = ((number - min) / step).round().mul_add(step, min);
   let places = places.max(written_decimals(min)).max(written_decimals(max));
   format!("{snapped:.places$}").parse().unwrap_or(snapped)
}

/// The decimals `number` is written with: 3 for 0.125, 0 for 100.
fn written_decimals(number: f64) -> usize {
   number
      .to_string()
      .split_once('.')
      .map_or(0, |(_, decimals)| decimals.len())
}

/// The decimals it takes to show `step`'s first digit: 1 for 0.25, 3 for
/// 0.001, 0 for 5.
#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_sign_loss,
   reason = "clamped to 0..=400 before the cast"
)]
fn decimals(step: f64) -> usize {
   if step.is_finite() && step > 0.0 {
      (-step.log10()).ceil().clamp(0.0, 400.0) as usize
   } else {
      0
   }
}

/// Whether a slider, which takes f32, can still tell the steps of
/// `min..max` apart: 1..1.00000001 collapses to one value, so it gets a
/// field instead.
fn slider_fits(min: f64, max: f64, step: f64) -> bool {
   let (low, high) = (single(min), single(max));
   let step = single(step);
   (high - low).is_finite()
      && low < high
      && step.is_finite()
      && low + step > low
      && high - step < high
}

/// Whether a number over `min..max` gets a slider here rather than a field.
fn slides(min: f64, max: f64) -> bool {
   can_slide(min, max, slider_step(min, max))
}

pub(super) fn can_slide(min: f64, max: f64, step: f64) -> bool {
   slider_fits(min, max, step) && drawn(PageControl::Slider)
}

/// `number` for a field: 1e40 rather than its 41 digits.
fn written(number: f64) -> String {
   let size = number.abs();
   if size >= 1.0e16 || (size > 0.0 && size < 1.0e-6) {
      format!("{number:e}")
   } else {
      number.to_string()
   }
}

/// `number` as a slider takes it.
#[expect(clippy::cast_possible_truncation, reason = "the slider takes f32")]
const fn single(number: f64) -> f32 {
   number as f32
}

/// The dialog of `settings`, a control per parameter showing what is picked.
fn dialog(settings: &Settings) -> crate::modal::PageModalSpec {
   let mut root = node(0, PageKind::Column {
      gap:   Space::Lg,
      align: Align::Stretch,
   });
   for (index, param) in (1..).zip(&settings.params) {
      root
         .children
         .push(setting(index * KEYS, param, &param.value(&settings.picked)));
   }
   let tree = settings.tree;
   let on_event: Arc<dyn Fn(PageEvent) + Send + Sync> =
      Arc::new(move |event| change(tree, Some(event)));
   crate::modal::PageModalSpec {
      title:    settings.title.clone(),
      sections: vec![
         crate::modal::ModalSection::Tree {
            page: tree,
            root,
            on_event,
         },
         crate::modal::ModalSection::Dialog {
            subtitle: Some("Changes show right away and stay with this theme.".to_owned()),
            size:     DialogSize::Small,
         },
         crate::modal::ModalSection::Footer(vec![
            crate::modal::ModalButton {
               label:    "Reset".to_owned(),
               icon:     None,
               size:     None,
               danger:   false,
               primary:  false,
               on_press: Arc::new(move || change(tree, None)),
            },
            crate::modal::ModalButton {
               label:    "Done".to_owned(),
               icon:     None,
               size:     None,
               danger:   false,
               primary:  true,
               on_press: Arc::new(move || done(tree)),
            },
         ]),
      ],
      frames:   Vec::new(),
   }
}

/// `param`'s label and control, its nodes keyed from `key`.
fn setting(key: u32, param: &Param, value: &Value) -> PageNode {
   let control = match &param.kind {
      ParamKind::Switch { .. } => {
         // A switch row carries its own label.
         return node(key + 1, PageKind::Toggle {
            label: param.label.clone(),
            on:    value.as_bool().unwrap_or_default(),
         });
      },
      ParamKind::Number {
         min: Some(min),
         max: Some(max),
         ..
      } if slides(*min, *max) => {
         slider(
            key,
            value.as_f64().unwrap_or(*min),
            *min,
            *max,
            slider_step(*min, *max),
         )
      },
      ParamKind::Number { default, .. } => {
         field(
            key + 1,
            value.as_f64().map_or_else(String::new, written),
            written(*default),
         )
      },
      ParamKind::Color { default } => {
         color(key, value.as_str().unwrap_or_default().to_owned(), *default)
      },
      ParamKind::Select { options } => {
         let entries = options
            .iter()
            .map(|option| {
               SelectEntry {
                  value: option.clone(),
                  label: option.clone(),
               }
            })
            .collect();
         let selected = value.as_str().map(str::to_owned);
         // A few options read best side by side, as Discord lays them out,
         // where this build has its segmented control.
         let kind = if options.len() <= 3 && drawn(PageControl::Segmented) {
            PageKind::Segmented { entries, selected }
         } else {
            PageKind::Select { entries, selected }
         };
         node(key + 1, kind)
      },
   };
   labelled(key, param.label.clone(), None, control)
}

pub(super) const fn slider(key: u32, value: f64, min: f64, max: f64, step: f64) -> PageNode {
   node(key + 1, PageKind::Slider {
      min:   single(min),
      max:   single(max),
      step:  single(step),
      value: single(value),
      marks: Vec::new(),
   })
}

pub(super) fn color(key: u32, hex: String, default: [u8; 3]) -> PageNode {
   let [r, g, b] = parse_hex(&hex).unwrap_or(default);
   let mut row = node(key + 2, PageKind::Row {
      gap:   Space::Sm,
      align: Align::Center,
      wrap:  false,
   });
   // The swatch shows the color where this build has Discord's badge.
   if drawn(PageControl::Badge) {
      row.children.push(node(key + 3, PageKind::Badge {
         text:  hex.clone(),
         color: Some(u32::from_be_bytes([0, r, g, b])),
      }));
   }
   row.children.push(field(key + 1, hex, to_hex(default)));
   row
}

pub(super) fn labelled(
   key: u32,
   label: String,
   description: Option<&str>,
   control: PageNode,
) -> PageNode {
   let mut column = node(key, PageKind::Column {
      gap:   Space::Xs,
      align: Align::Stretch,
   });
   column.children.push(node(key + 4, PageKind::Text {
      text:  label,
      style: if description.is_some() {
         TextStyle::Body
      } else {
         TextStyle::Label
      },
      color: None,
   }));
   if let Some(description) = description {
      column.children.push(node(key + 5, PageKind::Text {
         text:  description.to_owned(),
         style: TextStyle::Muted,
         color: None,
      }));
   }
   column.children.push(control);
   column
}

/// A text box holding `text`, or `text` alone where this build can't draw
/// one, so the setting still shows its value instead of a bare label.
fn field(key: u32, text: String, placeholder: String) -> PageNode {
   if crate::modal::has_entities() {
      node(key, PageKind::Input {
         text,
         placeholder,
         search: false,
         multiline: false,
      })
   } else {
      let value = if text.is_empty() { placeholder } else { text };
      node(key, PageKind::Text {
         text:  format!("{value} (this Discord build can't edit it here)"),
         style: TextStyle::Muted,
         color: None,
      })
   }
}

/// Whether this Discord build draws `control`, which a setting otherwise
/// swaps for a field or a select, as a plugin's page would.
fn drawn(control: PageControl) -> bool {
   crate::Desktop.page_control(control).is_ok()
}

const fn node(key: u32, kind: PageKind) -> PageNode {
   PageNode {
      key,
      kind,
      children: Vec::new(),
   }
}

/// The import buttons and the last action's result, then a card per theme
/// the filter keeps, then the Theme Marketplace. QuickCSS lives on the
/// HaloCord tab.
pub(super) fn render_tab(
   b: &Builder,
   root: RawDiv,
   store_search: Option<crate::modal::PageField>,
) -> RawDiv {
   let supported = mana_theme::is_supported();
   let installed = gpui_theme::list(&looks::themes_dir());
   let active = looks::shown_file();
   let on = installed
      .iter()
      .filter(|theme| active.as_deref() == Some(theme.file.as_str()))
      .count();
   let root = b.push_div(root, toolbar(b, supported, installed.len(), on));
   let files: std::collections::HashSet<String> =
      installed.iter().map(|theme| theme.file.clone()).collect();
   let filter = theme_filter();
   let cards: Vec<super::RawDiv> = installed
      .into_iter()
      .filter(|theme| filter.keeps(active.as_deref() == Some(theme.file.as_str())))
      .map(|theme| card(b, theme, active.as_deref(), supported))
      .collect();
   let total = cards.len();
   let root = b.push_div(root, grid(b, "Themes", cards, filter.empty_text(), total, None));
   super::theme_store::render(b, root, &files, store_search)
}

/// Quick CSS's status over the theme showing, its editor button, and its
/// on/off switch while it holds text.
pub(super) fn quick_css_card(b: &Builder, supported: bool) -> RawDiv {
   let text = mana_theme::quick_css();
   let on = mana_theme::quick_css_on();
   let status = if text.trim().is_empty() {
      "No QuickCSS yet. Edit it to layer your own rules over the theme showing.".to_owned()
   } else if on {
      format!(
         "On. {} characters layered over the theme showing.",
         text.chars().count()
      )
   } else {
      format!(
         "Off. {} characters saved but not applied.",
         text.chars().count()
      )
   };
   let label = card_text(b, "QuickCSS", &status, None);
   let mut controls = b.h_row(8.0, false);
   controls = b.push_button(
      controls,
      "sunbird-quickcss-edit",
      "Edit QuickCSS",
      BtnVariant::Primary,
      BtnSize::Small,
      Action::EditQuickCss,
   );
   if !text.trim().is_empty() && supported {
      controls = b.push_div(
         controls,
         b.switch_row(
            "sunbird-quickcss-toggle",
            "",
            None,
            on,
            Action::ToggleQuickCss,
         ),
      );
   }
   frame(b, label, controls)
}

/// What the switches do, the import and folder buttons, and the last
/// action's result.
fn toolbar(b: &Builder, supported: bool, count: usize, on: usize) -> RawDiv {
   let mut bar = b.card(10.0, 12.0, 10.0, 0.22);
   let mut row = b.h_row(10.0, true);
   // The buttons fold under the text instead of running off the card.
   const FLEX_WRAP: u8 = 1;
   b.style_div(&mut row, |s| s.set(s.at.flex_wrap, FLEX_WRAP));
   if let Some(about) = b.text_line(
      "One theme shows at a time. Turning it off brings back Discord's colors.",
      b.theme.muted,
      13.0,
   ) {
      row = b.push_div(row, about);
   }
   // Icons with tooltips, like the plugins page's.
   let mut actions = b.h_row(2.0, false);
   for (id, icon, label, action) in [
      (
         "sunbird-theme-import-url",
         "LinkPlus",
         "Install from URL",
         Action::ImportThemeUrl,
      ),
      (
         "sunbird-theme-import-file",
         "FileUp",
         "Install from File",
         Action::ImportThemeFile,
      ),
      (
         "sunbird-theme-folder",
         "Folder",
         "Open Themes Folder",
         Action::OpenThemesFolder,
      ),
      (
         "sunbird-theme-reload",
         "Refresh",
         "Reload Themes",
         Action::ReloadThemes,
      ),
   ] {
      if let Some(mut tool) = b.tool_button(id, icon, label, b.theme.muted, action) {
         b.push_any(&mut actions, &mut tool);
      }
   }
   row = b.push_div(row, actions);
   bar = b.push_div(bar, row);

   let noun = if count == 1 { "theme" } else { "themes" };
   if let Some(line) = b.text_line(
      &format!("{count} {noun} installed · {on} on"),
      b.theme.muted,
      13.0,
   ) {
      bar = b.push_div(bar, line);
   }
   let filter = theme_filter();
   let mut filters = b.h_row(6.0, false);
   for each in ThemeFilter::ALL {
      let variant = if each == filter {
         BtnVariant::Primary
      } else {
         BtnVariant::Secondary
      };
      filters = b.push_button(
         filters,
         &format!("sunbird-theme-filter-{}", each.label()),
         each.label(),
         variant,
         BtnSize::Small,
         Action::SetThemeFilter(each),
      );
   }
   bar = b.push_div(bar, filters);

   let notice = NOTICE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .map(|notice| {
         match notice {
            Notice::Done(text) => (text.clone(), b.theme.positive),
            Notice::Failed(text) => (text.clone(), b.theme.danger),
         }
      });
   let unsupported = (!supported).then(|| {
      (
         "This Discord build can't be themed, so themes can be managed but not shown.".to_owned(),
         b.theme.danger,
      )
   });
   for (text, color) in unsupported.into_iter().chain(notice) {
      if let Some(line) = b.text_line(&text, color, 13.0) {
         bar = b.push_div(bar, line);
      }
   }
   bar
}

/// A theme's name, description, author and file, with its delete button and
/// switch.
fn card(b: &Builder, theme: ThemeFile, active: Option<&str>, supported: bool) -> RawDiv {
   let mut desc = theme.description.unwrap_or_default();
   for part in theme
      .author
      .map(|author| format!("by {author}"))
      .into_iter()
      .chain([theme.file.clone()])
   {
      if !desc.is_empty() {
         desc.push_str(" · ");
      }
      desc.push_str(&part);
   }
   let text = card_text(b, &theme.name, &desc, None);
   let mut controls = b.h_row(8.0, false);
   if theme.settings
      && let Some(mut gear) = b.icon_button(
         &format!("sunbird-theme-settings-{}", theme.file),
         GEAR_SVG,
         "\u{2699}",
         "Settings",
         Action::ThemeSettings(theme.file.clone()),
      )
   {
      b.push_any(&mut controls, &mut gear);
   }
   for (what, svg, label, color, action) in [
      (
         "edit",
         PENCIL_SVG,
         "Edit",
         b.theme.muted,
         Action::EditTheme(theme.file.clone()),
      ),
      (
         "delete",
         TRASH_SVG,
         "Delete",
         b.theme.danger,
         Action::DeleteTheme(theme.file.clone()),
      ),
   ] {
      let id = format!("sunbird-theme-{what}-{}", theme.file);
      if let Some(mut icon) = b.tinted_icon_button(&id, svg, label, label, color, action) {
         b.push_any(&mut controls, &mut icon);
      }
   }
   controls = b.push_button(
      controls,
      &format!("sunbird-theme-code-{}", theme.file),
      "Code",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::ThemeCode(theme.file.clone()),
   );
   controls = b.push_button(
      controls,
      &format!("sunbird-theme-delete-{}", theme.file),
      "Delete",
      BtnVariant::Critical,
      BtnSize::Small,
      Action::DeleteTheme(theme.file.clone()),
   );
   if supported {
      controls = b.push_div(
         controls,
         b.switch_row(
            &format!("sunbird-theme-{}", theme.file),
            "",
            None,
            active == Some(theme.file.as_str()),
            Action::ToggleTheme(theme.file),
         ),
      );
   }
   frame(b, text, controls)
}

#[cfg(test)]
mod tests {
   use super::{
      decimals,
      slider_fits,
      snap,
      written,
      written_decimals,
   };

   #[test]
   fn fields_write_huge_and_tiny_numbers_short() {
      assert_eq!(written(1.0e40), "1e40");
      assert_eq!(written(-5.0e-7), "-5e-7");
      assert_eq!(written(1.5), "1.5");
      assert_eq!(written(0.0), "0");
   }

   #[test]
   fn slider_values_keep_their_step_decimals() {
      assert_eq!(decimals(0.25), 1);
      assert_eq!(decimals(0.001), 3);
      assert_eq!(decimals(5.0), 0);
      assert_eq!(decimals(0.0), 0);
      // What a slider over 0..1 sends for 0.3.
      assert!((snap(f64::from(0.3_f32), 0.0, 1.0) - 0.3).abs() < f64::EPSILON);
      assert!((snap(12.0, 0.0, 100.0) - 12.0).abs() < f64::EPSILON);
      // A tiny range keeps its values rather than rounding them to zero.
      let tiny = snap(0.000_000_05, 0.0, 0.000_000_1);
      assert!((tiny - 0.000_000_05).abs() < 1.0e-18);
      // A range that starts off the step keeps the decimals it starts with.
      assert!((snap(1.125, 0.125, 100.125) - 1.125).abs() < f64::EPSILON);
      assert_eq!(written_decimals(0.125), 3);
      assert_eq!(written_decimals(100.0), 0);
   }

   #[test]
   fn plugin_sliders_snap_relative_to_the_minimum() {
      for (number, min, max, step, expected) in [
         (3.109, 1.0, 50.0, 0.25, 3.0),
         (3.13, 1.0, 50.0, 0.25, 3.25),
         (0.300_000_01, 0.1, 5.0, 0.1, 0.3),
         (1.123_45, 1.0, 2.0, 0.123_45, 1.123_45),
      ] {
         assert!((super::snap_step(number, min, max, step) - expected).abs() < f64::EPSILON);
      }
      assert!(!slider_fits(1.0, 2.0, 1.0e-10));
   }

   #[test]
   fn sliders_need_ranges_f32_can_tell_apart() {
      let fits = |min, max| slider_fits(min, max, super::slider_step(min, max));
      assert!(fits(0.0, 1.0));
      assert!(fits(0.0, 0.000_000_01));
      // Both ends round to the same f32.
      assert!(!fits(1.0, 1.000_000_01));
      assert!(!fits(0.0, f64::MAX));
   }
}
