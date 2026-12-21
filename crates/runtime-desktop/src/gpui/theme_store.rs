//! The Theme Marketplace under the installed themes: the Equicord Theme
//! Library's themes, searched, sorted and installed into the themes folder,
//! where they load like any imported theme. A port of the marketplace on
//! TestCord's Themes tab, from the same catalog.
//!
//! The catalog downloads once, on a worker thread, the first time the
//! marketplace shows; a failed download is not kept, so Retry fetches again.
//! An installed theme is the file its store name makes, so the folder alone
//! says which themes are installed.

use std::{
   collections::{
      BTreeMap,
      BTreeSet,
      HashSet,
   },
   sync::{
      Arc,
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use base64::{
   Engine,
   engine::general_purpose::STANDARD,
};
use phoenix_runtime::{
   DialogSize,
   fetch::{
      self,
      Request,
   },
};
use phoenix_themes::import::{
   self,
   ImportError,
};
use serde::Deserialize;
use serde_json::Value;

use super::{
   Action,
   BtnSize,
   BtnVariant,
   Builder,
   RawDiv,
   page::{
      self,
      Dropdown,
   },
   plugins::{
      frame,
      grid,
   },
   themes,
};
use crate::{
   looks,
   modal::{
      ModalButton,
      ModalSection,
      PageField,
      PageModalSpec,
   },
};

/// Every theme the library lists, as an array or an object of them.
const CATALOG_URL: &str = "https://themes.equicord.org/api/themes";
/// A theme's CSS is this plus its id.
const THEME_URL: &str = "https://themes.equicord.org/api/";
/// Cards drawn at first and added by each Show more.
const PAGE: usize = 12;
/// The most themes kept from a catalog, so a broken one cannot grow without
/// end.
const MAX_THEMES: usize = 2000;
/// Tags shown on a card; the details list them all.
const CARD_TAGS: usize = 5;
/// The most of a theme's name its file keeps, so the id is never cut off.
const NAME_CHARS: usize = 40;

/// One theme the library lists, without its CSS, which is fetched on install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StoreTheme {
   pub(super) id:          u64,
   pub(super) name:        String,
   pub(super) description: String,
   pub(super) author:      String,
   pub(super) tags:        Vec<String>,
   pub(super) likes:       u64,
   pub(super) downloads:   u64,
   /// ISO 8601, which sorts by time as text.
   pub(super) released:    String,
   pub(super) source:      Option<String>,
   pub(super) thumbnail:   Option<String>,
   /// Why HaloCord can't apply it, found from the catalog's copy of its CSS
   /// when the list loads; none when it can, or the catalog holds no CSS.
   pub(super) blocked:     Option<String>,
}

impl StoreTheme {
   /// The name it imports under: its name and id, so it never takes the
   /// file of a theme the user added themselves.
   fn store_name(&self) -> String {
      let name: String = self
         .name
         .chars()
         .take(NAME_CHARS)
         .map(|c| {
            if matches!(c, '/' | '\\' | '?' | '#') {
               ' '
            } else {
               c
            }
         })
         .collect();
      format!("{name} {}.theme.css", self.id)
   }

   /// The file it is saved as in the themes folder.
   pub(super) fn file(&self) -> String {
      import::theme_file_name(&self.store_name(), "")
   }

   /// The library's link to its CSS.
   pub(super) fn link(&self) -> String {
      format!("{THEME_URL}{}", self.id)
   }

   /// Whether `query`, lowercase, is in its name, author, description or a
   /// tag.
   fn matches(&self, query: &str) -> bool {
      query.is_empty()
         || [&self.name, &self.author, &self.description]
            .into_iter()
            .chain(&self.tags)
            .any(|text| text.to_lowercase().contains(query))
   }
}

/// The catalog's own shape. Fields it does not name, like the base64 CSS,
/// are skipped without being kept.
#[derive(Deserialize)]
struct RawTheme {
   #[serde(default)]
   id:            Value,
   #[serde(default)]
   name:          Option<String>,
   #[serde(default, rename = "type")]
   kind:          Option<String>,
   #[serde(default)]
   description:   Option<String>,
   #[serde(default)]
   author:        Value,
   #[serde(default)]
   tags:          Vec<Value>,
   #[serde(default)]
   likes:         Value,
   #[serde(default)]
   downloads:     Value,
   #[serde(default)]
   release_date:  Option<String>,
   #[serde(default)]
   source:        Option<String>,
   #[serde(default)]
   thumbnail_url: Option<String>,
   /// The CSS in base64, checked and then dropped.
   #[serde(default)]
   content:       Option<String>,
}

fn count(value: &Value) -> u64 {
   match value {
      Value::Number(n) => n.as_u64().unwrap_or(0),
      Value::String(s) => s.trim().parse().unwrap_or(0),
      _ => 0,
   }
}

/// Why the theme in `content`, base64 CSS, can't be applied, or none.
fn blocked(content: Option<&str>) -> Option<String> {
   let bytes = STANDARD.decode(content?.trim()).ok()?;
   import::prepare("store.theme.css", &bytes)
      .err()
      .map(|err| import_reason(&err))
}

/// An `https://` link, or none.
fn https(link: Option<String>) -> Option<String> {
   link
      .map(|link| link.trim().to_owned())
      .filter(|link| link.starts_with("https://"))
}

impl RawTheme {
   /// The theme it lists, or none for a snippet or an entry without an id
   /// or name.
   fn into_theme(self) -> Option<StoreTheme> {
      let kind = self.kind.unwrap_or_default();
      if !(kind.is_empty() || kind.eq_ignore_ascii_case("theme")) {
         return None;
      }
      let id = count(&self.id);
      let name = self.name.unwrap_or_default().trim().to_owned();
      if id == 0 || name.is_empty() {
         return None;
      }
      let author = match &self.author {
         Value::String(name) => name.clone(),
         Value::Object(author) => {
            ["discord_name", "github_name"]
               .into_iter()
               .find_map(|key| {
                  author
                     .get(key)
                     .and_then(Value::as_str)
                     .filter(|name| !name.trim().is_empty())
                     .map(str::to_owned)
               })
               .unwrap_or_default()
         },
         _ => String::new(),
      };
      Some(StoreTheme {
         id,
         name,
         description: self.description.unwrap_or_default().trim().to_owned(),
         author: if author.is_empty() {
            "Unknown".to_owned()
         } else {
            author
         },
         tags: self
            .tags
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect(),
         likes: count(&self.likes),
         downloads: count(&self.downloads),
         released: self.release_date.unwrap_or_default(),
         blocked: blocked(self.content.as_deref()),
         source: https(self.source),
         thumbnail: https(self.thumbnail_url),
      })
   }
}

/// The themes in a catalog download, snippets and duplicates left out.
pub(super) fn parse_catalog(bytes: &[u8]) -> Result<Vec<StoreTheme>, String> {
   let first = bytes.iter().find(|b| !b.is_ascii_whitespace());
   let raw: Vec<RawTheme> = match first {
      Some(b'[') => serde_json::from_slice(bytes).map_err(|err| err.to_string())?,
      Some(b'{') => {
         serde_json::from_slice::<BTreeMap<String, RawTheme>>(bytes)
            .map_err(|err| err.to_string())?
            .into_values()
            .collect()
      },
      _ => return Err("the theme list is not JSON".to_owned()),
   };
   let mut seen = HashSet::new();
   Ok(raw
      .into_iter()
      .filter_map(RawTheme::into_theme)
      .filter(|theme| seen.insert(theme.id))
      .take(MAX_THEMES)
      .collect())
}

/// How the marketplace orders its themes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sort {
   Downloads,
   Likes,
   Name,
   Newest,
}

impl Sort {
   const ALL: [Self; 4] = [Self::Downloads, Self::Likes, Self::Name, Self::Newest];

   const fn label(self) -> &'static str {
      match self {
         Self::Downloads => "Most Downloaded",
         Self::Likes => "Most Liked",
         Self::Name => "Name",
         Self::Newest => "Newest",
      }
   }
}

/// What narrows the list besides the search box: a tag or an author picked
/// on a card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Pin {
   Tag(String),
   Author(String),
}

impl Pin {
   fn keeps(&self, theme: &StoreTheme) -> bool {
      match self {
         Self::Tag(tag) => theme.tags.iter().any(|each| each.eq_ignore_ascii_case(tag)),
         Self::Author(author) => theme.author.eq_ignore_ascii_case(author),
      }
   }

   fn label(&self) -> String {
      match self {
         Self::Tag(tag) => format!("Tag: {tag}"),
         Self::Author(author) => format!("Author: {author}"),
      }
   }
}

/// The themes `query` and `pin` keep, and unless `all` only those HaloCord
/// can apply, installed first, then by `sort`.
pub(super) fn select<'a>(
   themes: &'a [StoreTheme],
   query: &str,
   pin: Option<&Pin>,
   all: bool,
   sort: Sort,
   installed: &dyn Fn(&StoreTheme) -> bool,
) -> Vec<&'a StoreTheme> {
   let query = query.trim().to_lowercase();
   let mut kept: Vec<&StoreTheme> = themes
      .iter()
      .filter(|theme| {
         (all || theme.blocked.is_none())
            && theme.matches(&query)
            && pin.is_none_or(|pin| pin.keeps(theme))
      })
      .collect();
   kept.sort_by(|a, b| {
      installed(b).cmp(&installed(a)).then_with(|| {
         match sort {
            Sort::Downloads => b.downloads.cmp(&a.downloads),
            Sort::Likes => b.likes.cmp(&a.likes),
            Sort::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            Sort::Newest => b.released.cmp(&a.released),
         }
         .then_with(|| a.id.cmp(&b.id))
      })
   });
   kept
}

/// Where the catalog download stands.
enum Load {
   Idle,
   Loading,
   Ready(Arc<Vec<StoreTheme>>),
   Failed(String),
}

struct Store {
   load:      Load,
   sort:      Sort,
   sort_open: bool,
   pin:       Option<Pin>,
   /// Whether themes HaloCord can't apply are listed too.
   all:       bool,
   show_open: bool,
   shown:     usize,
   hidden:    bool,
   /// Themes installing right now, so their button says so.
   busy:      BTreeSet<u64>,
}

static STORE: Mutex<Store> = Mutex::new(Store {
   load:      Load::Idle,
   sort:      Sort::Downloads,
   sort_open: false,
   pin:       None,
   all:       false,
   show_open: false,
   shown:     PAGE,
   hidden:    false,
   busy:      BTreeSet::new(),
});

fn store() -> std::sync::MutexGuard<'static, Store> {
   STORE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a marketplace button does.
#[derive(Clone, Debug)]
pub(super) enum Step {
   SetSort(Sort),
   ToggleSortMenu,
   SetAll(bool),
   ToggleShowMenu,
   ShowMore,
   ToggleHidden,
   Retry,
   SetPin(Option<Pin>),
   Install(u64),
   Uninstall(u64),
   Details(u64),
   Code(u64),
   OpenSource(u64),
   OpenPreview(u64),
}

/// The catalog's theme with `id`, if it has loaded.
fn find(id: u64) -> Option<StoreTheme> {
   match &store().load {
      Load::Ready(themes) => themes.iter().find(|theme| theme.id == id).cloned(),
      _ => None,
   }
}

fn is_installed(theme: &StoreTheme) -> bool {
   looks::themes_dir().join(theme.file()).is_file()
}

pub(super) fn run(step: Step) {
   match step {
      Step::SetSort(sort) => {
         let mut store = store();
         store.sort = sort;
         store.sort_open = false;
         store.shown = PAGE;
      },
      Step::ToggleSortMenu => {
         let mut store = store();
         store.sort_open = !store.sort_open;
         store.show_open = false;
      },
      Step::SetAll(all) => {
         let mut store = store();
         store.all = all;
         store.show_open = false;
         store.shown = PAGE;
      },
      Step::ToggleShowMenu => {
         let mut store = store();
         store.show_open = !store.show_open;
         store.sort_open = false;
      },
      Step::ShowMore => {
         let mut store = store();
         store.shown = store.shown.saturating_add(PAGE);
      },
      Step::ToggleHidden => {
         let mut store = store();
         store.hidden = !store.hidden;
      },
      Step::Retry => {
         let mut store = store();
         if matches!(store.load, Load::Failed(_)) {
            store.load = Load::Idle;
         }
      },
      Step::SetPin(pin) => {
         let mut store = store();
         store.pin = pin;
         store.shown = PAGE;
      },
      Step::Install(id) => {
         if let Some(theme) = find(id) {
            install(theme);
         }
      },
      Step::Uninstall(id) => {
         if let Some(theme) = find(id) {
            uninstall(&theme);
         }
      },
      Step::Details(id) => {
         if let Some(theme) = find(id) {
            open_details(theme);
         }
      },
      Step::Code(id) => {
         if let Some(theme) = find(id) {
            view_code(theme);
         }
      },
      Step::OpenSource(id) => {
         if let Some(link) = find(id).and_then(|theme| theme.source) {
            open_link(&link);
         }
      },
      Step::OpenPreview(id) => {
         if let Some(link) = find(id).and_then(|theme| theme.thumbnail) {
            open_link(&link);
         }
      },
   }
   crate::settings::refresh();
}

/// Opens `link` in the browser.
fn open_link(link: &str) {
   if let Err(err) = phoenix_ui_desktop::open_url(link) {
      log::warn!("halocord theme store: open {link}: {err}");
   }
}

/// Downloads `url` over HTTPS only.
fn get(url: &str) -> Result<Vec<u8>, String> {
   let request = Request {
      url:              url.to_owned(),
      method:           "GET".to_owned(),
      headers:          Vec::new(),
      body:             None,
      follow_redirects: false,
   };
   let response = fetch::send_within(request, |next| next.starts_with("https://"))
      .map_err(|err| err.to_string())?;
   if !(200..300).contains(&response.status) {
      return Err(format!("HTTP {}", response.status));
   }
   Ok(response.body)
}

/// Starts the catalog download unless it is loaded or loading.
fn load_once() {
   {
      let mut store = store();
      if !matches!(store.load, Load::Idle) {
         return;
      }
      store.load = Load::Loading;
   }
   std::thread::spawn(|| {
      let loaded = get(CATALOG_URL).and_then(|body| parse_catalog(&body));
      let load = match loaded {
         Ok(themes) => {
            log::info!("halocord theme store: {} themes listed", themes.len());
            Load::Ready(Arc::new(themes))
         },
         Err(err) => {
            log::warn!("halocord theme store: {err}");
            Load::Failed(err)
         },
      };
      store().load = load;
      crate::settings::refresh();
   });
}

/// Why `err` kept a downloaded theme out, in HaloCord's words.
fn import_reason(err: &ImportError) -> String {
   match err {
      ImportError::NoTokens => "it sets no colors HaloCord can apply".to_owned(),
      other => other.to_string(),
   }
}

/// Downloads `theme`'s CSS and saves it into the themes folder through the
/// same checks as an import, switched off.
fn install(theme: StoreTheme) {
   if is_installed(&theme) {
      phoenix_ui_desktop::toast(&format!("\"{}\" is already installed.", theme.name));
      return;
   }
   if let Some(why) = &theme.blocked {
      phoenix_ui_desktop::toast(&format!("Couldn't install \"{}\": {why}", theme.name));
      return;
   }
   if !store().busy.insert(theme.id) {
      return;
   }
   std::thread::spawn(move || {
      let saved = get(&theme.link()).and_then(|body| {
         let prepared =
            import::prepare(&theme.store_name(), &body).map_err(|err| import_reason(&err))?;
         import::save(&looks::themes_dir(), &prepared).map_err(|err| err.to_string())
      });
      store().busy.remove(&theme.id);
      let result = match saved {
         Ok(_) => {
            phoenix_ui_desktop::toast(&format!("Installed \"{}\"!", theme.name));
            Ok(format!("Installed \"{}\"", theme.name))
         },
         Err(err) => Err(format!("Couldn't install \"{}\": {err}", theme.name)),
      };
      themes::report(result);
   });
}

/// Deletes `theme`'s file, switching it off first if it shows.
fn uninstall(theme: &StoreTheme) {
   if is_installed(theme) {
      themes::delete(theme.file());
   }
}

/// The theme's CSS: its file's editor once installed, else the library's
/// copy, read only.
fn view_code(theme: StoreTheme) {
   if is_installed(&theme) {
      themes::open_theme_code(theme.file());
      return;
   }
   std::thread::spawn(move || {
      match get(&theme.link()).and_then(|body| {
         String::from_utf8(body).map_err(|_| "the theme is not UTF-8 text".to_owned())
      }) {
         Ok(text) => {
            let page_id = Arc::new(OnceLock::<u64>::new());
            let close_id = Arc::clone(&page_id);
            let id = crate::modal::open_page(PageModalSpec {
               title:    theme.name.clone(),
               sections: vec![
                  ModalSection::Dialog {
                     subtitle: Some(theme.link()),
                     size:     DialogSize::Large,
                  },
                  ModalSection::Code {
                     title: None,
                     text,
                     monospace: true,
                     highlight: true,
                  },
                  ModalSection::Footer(vec![ModalButton {
                     label:    "Close".to_owned(),
                     icon:     None,
                     size:     None,
                     danger:   false,
                     primary:  true,
                     on_press: Arc::new(move || {
                        if let Some(&id) = close_id.get() {
                           crate::modal::close_page(id);
                        }
                     }),
                  }]),
               ],
               frames:   Vec::new(),
            });
            let _ = page_id.set(id);
         },
         Err(err) => {
            phoenix_ui_desktop::toast(&format!("Couldn't load \"{}\": {err}", theme.name));
         },
      }
   });
}

/// A button on the details page that copies `value`.
fn copy_button(label: &str, value: String) -> ModalButton {
   ModalButton {
      label:    format!("{label}: {value}"),
      icon:     None,
      size:     None,
      danger:   false,
      primary:  false,
      on_press: Arc::new(move || {
         match phoenix_ui_desktop::copy(&value) {
            Ok(()) => phoenix_ui_desktop::toast("Copied to clipboard!"),
            Err(err) => log::warn!("halocord theme store: copy: {err}"),
         }
      }),
   }
}

/// The card's details: its description, every tag, the facts each copied on
/// a press, and the install, code and source buttons.
fn open_details(theme: StoreTheme) {
   if !crate::modal::hooked() {
      return;
   }
   let installed = is_installed(&theme);
   let page_id = Arc::new(OnceLock::<u64>::new());
   let mut sections = vec![ModalSection::Dialog {
      subtitle: Some(format!("by {}", theme.author)),
      size:     DialogSize::Medium,
   }];
   if !theme.description.is_empty() {
      sections.push(ModalSection::Text {
         title: Some("Description".to_owned()),
         text:  theme.description.clone(),
      });
   }
   if let Some(why) = &theme.blocked {
      sections.push(ModalSection::Text {
         title: Some("Can't Apply".to_owned()),
         text:  format!(
            "HaloCord can't apply this theme: {why}. HaloCord themes set Discord's colors, and \
             this one styles parts of Discord's web app instead."
         ),
      });
   }
   if !theme.tags.is_empty() {
      sections.push(ModalSection::Text {
         title: Some("Tags".to_owned()),
         text:  theme.tags.join(", "),
      });
   }
   let mut facts = vec![
      copy_button("Author", theme.author.clone()),
      copy_button("Downloads", theme.downloads.to_string()),
      copy_button("Likes", theme.likes.to_string()),
   ];
   if let Some(day) = theme.released.get(..10) {
      facts.push(copy_button("Release Date", day.to_owned()));
   }
   facts.push(copy_button("Theme ID", theme.id.to_string()));
   let status = if installed {
      "Installed"
   } else if theme.blocked.is_some() {
      "Can't apply"
   } else {
      "Not installed"
   };
   facts.push(copy_button("Status", status.to_owned()));
   facts.push(copy_button("Direct Theme Link", theme.link()));
   sections.push(ModalSection::Buttons {
      title:   Some("Details (press to copy)".to_owned()),
      buttons: facts,
   });

   let closing = |page_id: &Arc<OnceLock<u64>>, then: Step| -> Arc<dyn Fn() + Send + Sync> {
      let page_id = Arc::clone(page_id);
      Arc::new(move || {
         if let Some(&id) = page_id.get() {
            crate::modal::close_page(id);
         }
         run(then.clone());
      })
   };
   let mut footer = Vec::new();
   if installed {
      footer.push(ModalButton {
         label:    "Uninstall Theme".to_owned(),
         icon:     None,
         size:     None,
         danger:   true,
         primary:  false,
         on_press: closing(&page_id, Step::Uninstall(theme.id)),
      });
   } else if theme.blocked.is_none() {
      footer.push(ModalButton {
         label:    "Install Theme".to_owned(),
         icon:     None,
         size:     None,
         danger:   false,
         primary:  true,
         on_press: closing(&page_id, Step::Install(theme.id)),
      });
   }
   footer.push(ModalButton {
      label:    "View Code".to_owned(),
      icon:     None,
      size:     None,
      danger:   false,
      primary:  false,
      on_press: closing(&page_id, Step::Code(theme.id)),
   });
   if theme.source.is_some() {
      footer.push(ModalButton {
         label:    "Open GitHub / Source".to_owned(),
         icon:     None,
         size:     None,
         danger:   false,
         primary:  false,
         on_press: Arc::new(move || run(Step::OpenSource(theme.id))),
      });
   }
   if theme.thumbnail.is_some() {
      footer.push(ModalButton {
         label:    "Open Preview".to_owned(),
         icon:     None,
         size:     None,
         danger:   false,
         primary:  false,
         on_press: Arc::new(move || run(Step::OpenPreview(theme.id))),
      });
   }
   let close_id = Arc::clone(&page_id);
   footer.push(ModalButton {
      label:    "Close".to_owned(),
      icon:     None,
      size:     None,
      danger:   false,
      primary:  false,
      on_press: Arc::new(move || {
         if let Some(&id) = close_id.get() {
            crate::modal::close_page(id);
         }
      }),
   });
   sections.push(ModalSection::Footer(footer));
   let id = crate::modal::open_page(PageModalSpec {
      title: theme.name,
      sections,
      frames:   Vec::new(),
   });
   let _ = page_id.set(id);
}

/// The marketplace: its heading, then while shown the search, sort and pins,
/// and a card per theme they keep.
pub(super) fn render(
   b: &Builder,
   mut root: RawDiv,
   files: &HashSet<String>,
   search: Option<PageField>,
) -> RawDiv {
   let (hidden, sort, sort_open, all, show_open, pin, shown) = {
      let store = store();
      (
         store.hidden,
         store.sort,
         store.sort_open,
         store.all,
         store.show_open,
         store.pin.clone(),
         store.shown,
      )
   };

   let mut head = b.h_row(10.0, true);
   let mut title = b.v_stack(4.0);
   if let Some(line) = b.text_line_weighted("Theme Marketplace", b.theme.text, 18.0, Some(600.0)) {
      title = b.push_div(title, line);
   }
   if !hidden
      && let Some(line) = b.text_line(
         "Browse and install themes from the Equicord Theme Library. Install saves a theme into \
          your themes folder, switched off, where it loads like any theme you import. HaloCord \
          themes set Discord's colors, so themes that only restyle the web app are hidden unless \
          you show all themes.",
         b.theme.muted,
         13.0,
      )
   {
      title = b.push_div(title, line);
   }
   head = b.push_div(head, title);
   head = b.push_button(
      head,
      "halocord-store-hide",
      if hidden { "Show" } else { "Hide" },
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::Store(Step::ToggleHidden),
   );
   root = b.push_div(root, b.divider());
   root = b.push_div(root, head);
   if hidden {
      return root;
   }
   load_once();

   let show_label = |every: bool| {
      if every {
         "All Themes"
      } else {
         "Themes HaloCord Can Apply"
      }
   };
   let dropdowns = [
      Dropdown {
         id:      "halocord-store-show",
         label:   show_label(all).to_owned(),
         open:    show_open,
         toggle:  Action::Store(Step::ToggleShowMenu),
         options: [false, true]
            .into_iter()
            .map(|every| {
               (
                  show_label(every).to_owned(),
                  every == all,
                  Action::Store(Step::SetAll(every)),
               )
            })
            .collect(),
      },
      Dropdown {
         id:      "halocord-store-sort",
         label:   sort.label().to_owned(),
         open:    sort_open,
         toggle:  Action::Store(Step::ToggleSortMenu),
         options: Sort::ALL
            .into_iter()
            .map(|each| {
               (
                  each.label().to_owned(),
                  each == sort,
                  Action::Store(Step::SetSort(each)),
               )
            })
            .collect(),
      },
   ];
   let mut actions = b.h_row(6.0, false);
   if let Some(pin) = &pin {
      if let Some(chip) = b.chip(&pin.label(), b.theme.accent, 0.18) {
         actions = b.push_div(actions, chip);
      }
      actions = b.push_button(
         actions,
         "halocord-store-unpin",
         "Clear",
         BtnVariant::Secondary,
         BtnSize::Small,
         Action::Store(Step::SetPin(None)),
      );
   }
   let (mut root, query) = page::toolbar(b, root, search, &dropdowns, actions);

   let themes = match &store().load {
      Load::Ready(themes) => Ok(Arc::clone(themes)),
      Load::Failed(err) => Err(Some(err.clone())),
      Load::Idle | Load::Loading => Err(None),
   };
   let themes = match themes {
      Ok(themes) => themes,
      Err(None) => {
         let mut card = b.card(8.0, 16.0, 8.0, 0.18);
         if let Some(line) = b.text_line("Loading themes...", b.theme.muted, 13.0) {
            card = b.push_div(card, line);
         }
         return b.push_div(root, card);
      },
      Err(Some(err)) => {
         let mut card = b.card(8.0, 16.0, 8.0, 0.18);
         if let Some(line) = b.text_line(
            &format!("Failed to load themes: {err}"),
            b.theme.danger,
            13.0,
         ) {
            card = b.push_div(card, line);
         }
         card = b.push_button(
            card,
            "halocord-store-retry",
            "Retry",
            BtnVariant::Secondary,
            BtnSize::Small,
            Action::Store(Step::Retry),
         );
         return b.push_div(root, card);
      },
   };

   let installed = |theme: &StoreTheme| files.contains(&theme.file());
   let kept = select(&themes, &query, pin.as_ref(), all, sort, &installed);
   let total = kept.len();
   let shown = shown.min(total);
   let busy = store().busy.clone();
   let cards = kept
      .into_iter()
      .take(shown)
      .map(|theme| card(b, theme, installed(theme), busy.contains(&theme.id)))
      .collect();
   root = b.push_div(
      root,
      grid(b, "Marketplace Themes", cards, "No themes found.", total, None),
   );
   if shown < total {
      let mut row = b.h_row(6.0, false);
      row = b.push_button(
         row,
         "halocord-store-show-more",
         &format!("Show more ({shown} of {total})"),
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::Store(Step::ShowMore),
      );
      root = b.push_div(root, row);
   }
   root
}

/// A theme's name, likes, author and description, which open its details,
/// its first tags, which filter by tag, and Install or Uninstall and Code.
fn card(b: &Builder, theme: &StoreTheme, installed: bool, busy: bool) -> RawDiv {
   let mut body = b.v_stack(6.0);
   let mut about = b.v_stack(4.0);
   if let Some(name) = b.text_line_weighted(&theme.name, b.theme.text, 15.0, Some(600.0)) {
      about = b.push_div(about, name);
   }
   if let Some(line) = b.text_line(
      &format!(
         "\u{2665} {} · {} downloads · by {}",
         theme.likes, theme.downloads, theme.author
      ),
      b.theme.muted,
      12.0,
   ) {
      about = b.push_div(about, line);
   }
   if !theme.description.is_empty()
      && let Some(line) = b.text_line(&theme.description, b.theme.muted, 13.0)
   {
      about = b.push_div(about, line);
   }
   body = b.push_div(
      body,
      b.clickable(about, Action::Store(Step::Details(theme.id))),
   );

   let mut chips = b.h_row(6.0, false);
   const FLEX_WRAP: u8 = 1;
   b.style_div(&mut chips, |s| s.set(s.at.flex_wrap, FLEX_WRAP));
   let mut any = false;
   if installed && let Some(chip) = b.chip("Installed", b.theme.positive, 0.16) {
      chips = b.push_div(chips, chip);
      any = true;
   }
   if !installed
      && theme.blocked.is_some()
      && let Some(chip) = b.chip("Can't apply", b.theme.danger, 0.16)
   {
      chips = b.push_div(chips, chip);
      any = true;
   }
   if let Some(chip) = b.chip(&format!("by {}", theme.author), b.theme.accent, 0.12) {
      chips = b.push_div(
         chips,
         b.clickable(
            chip,
            Action::Store(Step::SetPin(Some(Pin::Author(theme.author.clone())))),
         ),
      );
      any = true;
   }
   for tag in theme.tags.iter().take(CARD_TAGS) {
      if let Some(chip) = b.chip(tag, b.theme.muted, 0.14) {
         chips = b.push_div(
            chips,
            b.clickable(
               chip,
               Action::Store(Step::SetPin(Some(Pin::Tag(tag.clone())))),
            ),
         );
         any = true;
      }
   }
   if any {
      body = b.push_div(body, chips);
   }

   let mut controls = b.h_row(8.0, false);
   let (label, variant, step) = if busy {
      (
         "Installing...",
         BtnVariant::Secondary,
         Step::Details(theme.id),
      )
   } else if installed {
      ("Uninstall", BtnVariant::Critical, Step::Uninstall(theme.id))
   } else if theme.blocked.is_some() {
      ("Details", BtnVariant::Secondary, Step::Details(theme.id))
   } else {
      ("Install", BtnVariant::Primary, Step::Install(theme.id))
   };
   controls = b.push_button(
      controls,
      &format!("halocord-store-install-{}", theme.id),
      label,
      variant,
      BtnSize::Small,
      Action::Store(step),
   );
   controls = b.push_button(
      controls,
      &format!("halocord-store-code-{}", theme.id),
      "Code",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::Store(Step::Code(theme.id)),
   );
   frame(b, body, controls)
}

#[cfg(test)]
mod tests {
   use super::{
      Pin,
      Sort,
      StoreTheme,
      parse_catalog,
      select,
   };

   const CATALOG: &str = r#"[
      {"id": 91, "name": "Synthesis", "type": "theme", "description": "A vibrant neon synthwave theme.",
       "author": {"discord_snowflake": "1", "discord_name": "saltssaumure", "github_name": "Saltssaumure"},
       "tags": ["transparent", "purple", "theme"], "thumbnail_url": "https://themes.equicord.org/thumbnails/Synthesis_91.png",
       "release_date": "2022-08-31T14:19:08.309Z", "content": "LyoqIEBuYW1lIFN5bnRoZXNpcyAqLw==",
       "source": "https://github.com/Saltssaumure/synthesis-discord-theme", "likes": 9, "downloads": 1233},
      {"id": 7, "name": "Mocha Glass", "type": "theme", "description": "Catppuccin glass.",
       "author": {"discord_name": "", "github_name": "catppuccin"}, "tags": ["catppuccin", "dark"],
       "release_date": "2024-01-02T00:00:00Z", "likes": 50, "downloads": 400, "source": "http://insecure.example/x"},
      {"id": 12, "name": "Tiny Snippet", "type": "snippet", "likes": 1000, "downloads": 9000},
      {"id": "13", "name": "Zed", "author": "zed", "likes": "3", "downloads": 10, "tags": [null, " ", "Purple"]},
      {"id": 0, "name": "No id"},
      {"id": 91, "name": "Synthesis again", "type": "theme"}
   ]"#;

   fn catalog() -> Vec<StoreTheme> {
      parse_catalog(CATALOG.as_bytes()).expect("catalog parses")
   }

   #[test]
   fn the_catalog_keeps_themes_and_drops_snippets_duplicates_and_bad_links() {
      let themes = catalog();
      let ids: Vec<u64> = themes.iter().map(|theme| theme.id).collect();
      assert_eq!(ids, [91, 7, 13]);
      let synthesis = &themes[0];
      assert_eq!(synthesis.author, "saltssaumure");
      assert_eq!(synthesis.likes, 9);
      assert_eq!(synthesis.downloads, 1233);
      assert_eq!(synthesis.tags.len(), 3);
      assert!(synthesis.thumbnail.is_some());
      // An empty Discord name falls back to the GitHub one, and a source
      // that is not https is not offered.
      assert_eq!(themes[1].author, "catppuccin");
      assert_eq!(themes[1].source, None);
      // A string id and counts parse, and blank tags go.
      assert_eq!(themes[2].likes, 3);
      assert_eq!(themes[2].tags, ["Purple"]);
   }

   #[test]
   fn an_object_catalog_parses_like_a_list() {
      let object =
         r#"{"a": {"id": 5, "name": "Five"}, "b": {"id": 6, "name": "Six", "type": "Theme"}}"#;
      let themes = parse_catalog(object.as_bytes()).expect("object parses");
      assert_eq!(themes.len(), 2);
      assert!(parse_catalog(b"<html>").is_err());
      assert!(parse_catalog(b"[{").is_err());
   }

   #[test]
   fn search_covers_name_author_description_and_tags() {
      let themes = catalog();
      let none = |_: &StoreTheme| false;
      let ids = |query: &str| -> Vec<u64> {
         select(&themes, query, None, true, Sort::Name, &none)
            .into_iter()
            .map(|theme| theme.id)
            .collect()
      };
      assert_eq!(ids("SYNTH"), [91]);
      assert_eq!(ids("catppuccin"), [7]);
      assert_eq!(ids("glass"), [7]);
      assert_eq!(ids("purple"), [91, 13]);
      assert_eq!(ids("  "), [7, 91, 13]);
      assert!(ids("nothing like this").is_empty());
   }

   #[test]
   fn installed_themes_come_first_then_the_sort() {
      let themes = catalog();
      let order = |sort: Sort, installed: &dyn Fn(&StoreTheme) -> bool| -> Vec<u64> {
         select(&themes, "", None, true, sort, installed)
            .into_iter()
            .map(|theme| theme.id)
            .collect()
      };
      let none = |_: &StoreTheme| false;
      assert_eq!(order(Sort::Downloads, &none), [91, 7, 13]);
      assert_eq!(order(Sort::Likes, &none), [7, 91, 13]);
      assert_eq!(order(Sort::Name, &none), [7, 91, 13]);
      assert_eq!(order(Sort::Newest, &none), [7, 91, 13]);
      let zed = |theme: &StoreTheme| theme.id == 13;
      assert_eq!(order(Sort::Downloads, &zed), [13, 91, 7]);
   }

   #[test]
   fn pins_keep_one_tag_or_author() {
      let themes = catalog();
      let none = |_: &StoreTheme| false;
      let tag = Pin::Tag("purple".to_owned());
      let kept: Vec<u64> = select(&themes, "", Some(&tag), true, Sort::Name, &none)
         .into_iter()
         .map(|theme| theme.id)
         .collect();
      assert_eq!(kept, [91, 13]);
      let author = Pin::Author("Catppuccin".to_owned());
      assert_eq!(
         select(&themes, "", Some(&author), true, Sort::Name, &none).len(),
         1
      );
   }

   #[test]
   fn store_files_are_named_by_theme_and_id() {
      let themes = catalog();
      assert_eq!(themes[0].file(), "Synthesis-91.theme.css");
      assert_eq!(themes[0].link(), "https://themes.equicord.org/api/91");
      let mut odd = themes[0].clone();
      odd.name = "a/b?c#d".to_owned();
      assert_eq!(odd.file(), "a-b-c-d-91.theme.css");
      odd.name = "!!!".to_owned();
      assert_eq!(odd.file(), "91.theme.css");
   }

   #[test]
   fn themes_halocord_cannot_apply_are_marked_and_hidden_by_default() {
      use base64::{
         Engine,
         engine::general_purpose::STANDARD,
      };
      let colors = STANDARD.encode("/**\n * @name Colors\n */\n:root { --bg-primary: #1e1e2e; }\n");
      let web_only = STANDARD.encode("/**\n * @name Web\n */\n.chat_abc { border-radius: 9px; }\n");
      let catalog = format!(
         r#"[{{"id": 1, "name": "Colors", "content": "{colors}"}},
             {{"id": 2, "name": "Web", "content": "{web_only}"}},
             {{"id": 3, "name": "No CSS"}}]"#
      );
      let themes = parse_catalog(catalog.as_bytes()).expect("parses");
      assert_eq!(themes[0].blocked, None);
      assert!(
         themes[1]
            .blocked
            .as_deref()
            .is_some_and(|why| why.contains("HaloCord"))
      );
      assert_eq!(themes[2].blocked, None);
      let none = |_: &StoreTheme| false;
      let ids = |all: bool| -> Vec<u64> {
         select(&themes, "", None, all, Sort::Name, &none)
            .into_iter()
            .map(|theme| theme.id)
            .collect()
      };
      assert_eq!(ids(false), [1, 3]);
      assert_eq!(ids(true), [1, 3, 2]);
   }
}
