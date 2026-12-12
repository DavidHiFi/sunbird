//! A plugin's modal page: what it is and reaches, its actions, and its
//! settings, on or off.

use std::{
   collections::BTreeSet,
   ffi::c_void,
   ptr,
   sync::{
      Arc,
      Mutex,
      PoisonError,
   },
};

use phoenix_runtime::{
   Chosen,
   Control,
};

use super::{
   Action,
   DesktopCompat,
   run,
   supports_accessories,
};
use crate::modal::{
   ModalButton,
   ModalSection,
   OnPress,
   PageModalSpec,
   SettingField,
};

/// The page the last gear or info icon opened and its plugin, rebuilt after
/// each change on it.
static PLUGIN_PAGE: Mutex<Option<(u64, String)>> = Mutex::new(None);
/// The plugin and setting key whose dropdown is open on a plugin's page.
static OPEN_SELECT: Mutex<OpenSelect> = Mutex::new(OpenSelect {
   opened: 0,
   select: None,
});

struct OpenSelect {
   /// Counts plugin pages opened, so a toggle queued on a closed page does
   /// not open a dropdown on the next one.
   opened: u64,
   select: Option<(String, String)>,
}

/// Plugins whose settings page is being read while they are off.
static READING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Starts reading the settings page of `name` while it is off, and shows the
/// page again once it is in.
fn read_settings(name: &str) {
   let owned = name.to_owned();
   {
      let mut reading = READING.lock().unwrap_or_else(PoisonError::into_inner);
      // A second open while the first read runs waits on that one.
      if !reading.insert(name.to_owned()) {
         return;
      }
   }
   let started = phoenix_runtime::describe(name, move || {
      READING
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .remove(&owned);
      refresh(&owned);
   });
   if !started {
      READING
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .remove(name);
   }
}

/// Opens `name`'s settings page, or its details when it has no settings.
pub(super) fn open(name: &str, window: *mut c_void, app: *mut c_void) {
   // Without text elements every label and option on the page would be blank.
   if !supports_accessories() {
      log::warn!("desktop plugin page: GPUI text elements unavailable, not opening {name}");
      return;
   }
   crate::modal::refill_page_fields();
   {
      let mut open = OPEN_SELECT.lock().unwrap_or_else(PoisonError::into_inner);
      open.opened += 1;
      open.select = None;
   }
   read_settings(name);
   if let Some(spec) = page(name) {
      crate::modal::prime_page(&spec, app, window);
      *PLUGIN_PAGE.lock().unwrap_or_else(PoisonError::into_inner) =
         Some((crate::modal::open_page(spec), name.to_owned()));
   }
}

/// The open list of every plugin, rebuilt after each switch on it.
static LIST_PAGE: Mutex<Option<u64>> = Mutex::new(None);

/// Opens a page listing every plugin with a switch to turn it on or off, and
/// a button to each switched-on plugin's settings.
pub(super) fn open_list() {
   if !supports_accessories() {
      log::warn!("desktop plugin list: GPUI text elements unavailable, not opening it");
      return;
   }
   let id = crate::modal::open_page(list());
   *LIST_PAGE.lock().unwrap_or_else(PoisonError::into_inner) = Some(id);
}

fn list() -> PageModalSpec {
   let plugins = phoenix_runtime::plugins();
   let on = plugins.iter().filter(|plugin| plugin.state.is_on()).count();
   let mut pages = Vec::new();
   let mut switches = Vec::new();
   for plugin in &plugins {
      if !plugin.settings.is_empty() || plugin.header.has_settings {
         let owned = plugin.name.clone();
         pages.push(page_button(&plugin.display_name(), false, move || {
            open(&owned, ptr::null_mut(), ptr::null_mut());
         }));
      }
      let owned = plugin.name.clone();
      switches.push(ModalSection::Switch {
         id:          format!("sunbird-plugin-list:{}", plugin.name),
         label:       plugin.display_name(),
         description: plugin.header.description.clone(),
         checked:     plugin.state.is_on(),
         on_toggle:   Arc::new(move |on| {
            phoenix_runtime::set_enabled(&owned, on);
            refresh_list();
         }),
      });
   }
   let mut sections = vec![ModalSection::Text {
      title: None,
      text:  format!("{on} of {} plugins are on.", plugins.len()),
   }];
   if !pages.is_empty() {
      sections.push(ModalSection::Buttons {
         title:   Some("Settings".to_owned()),
         buttons: pages,
      });
   }
   sections.extend(switches);
   PageModalSpec {
      title: "Sunbird plugins".to_owned(),
      sections,
   }
}

/// Shows the plugin list again after a switch on it, unless it was closed.
fn refresh_list() {
   let mut open = LIST_PAGE.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(id) = *open
      && !crate::modal::replace_page(id, list())
   {
      *open = None;
   }
   drop(open);
   #[cfg(any(x86_desktop, target_os = "macos"))]
   crate::redraw::invalidate_or_fallback(&[
      crate::redraw::Target::Settings,
      crate::redraw::Target::Overlays,
   ]);
   #[cfg(not(any(x86_desktop, target_os = "macos")))]
   crate::modal::force_redraw();
}

/// The open plugin page's id, if it is `name`'s. A press handled after
/// another plugin's page opened must leave that page alone.
fn page_id(name: &str) -> Option<u64> {
   PLUGIN_PAGE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .filter(|(_, owner)| owner == name)
      .map(|(id, _)| *id)
}

/// Shows `name`'s page again with what changed, and the cards under it.
pub(super) fn refresh(name: &str) {
   if let (Some(id), Some(spec)) = (page_id(name), page(name)) {
      crate::modal::replace_page(id, spec);
   }
   #[cfg(any(x86_desktop, target_os = "macos"))]
   crate::redraw::invalidate_or_fallback(&[
      crate::redraw::Target::Settings,
      crate::redraw::Target::Overlays,
   ]);
   #[cfg(not(any(x86_desktop, target_os = "macos")))]
   crate::modal::force_redraw();
}

fn page_button(
   label: &str,
   primary: bool,
   on_press: impl Fn() + Send + Sync + 'static,
) -> ModalButton {
   ModalButton {
      label: label.to_owned(),
      danger: false,
      primary,
      on_press: Arc::new(on_press),
   }
}

/// A plugin's modal: what it is and reaches, its actions, and its settings,
/// on or off.
fn page(name: &str) -> Option<PageModalSpec> {
   let plugin = phoenix_runtime::plugins()
      .into_iter()
      .find(|p| p.name == name)?;
   let reading = READING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .contains(name);
   Some(page_of(&plugin, reading))
}

/// The page for `plugin`, whose settings are being read while it is off when
/// `reading`.
fn page_of(plugin: &phoenix_runtime::PluginInfo, reading: bool) -> PageModalSpec {
   let mut sections = Vec::new();
   if let Some(desc) = &plugin.header.description {
      sections.push(ModalSection::Text {
         title: None,
         text:  desc.clone(),
      });
   }
   sections.push(ModalSection::Text {
      title: Some("About".to_owned()),
      text:  about(plugin),
   });
   sections.push(ModalSection::Footer(page_actions(plugin)));
   let on = plugin.state.is_on();
   let supported = plugin.state.supported();
   if plugin.settings.is_empty() {
      if !on && plugin.header.has_settings {
         let text = if supported {
            if reading {
               "Loading settings…"
            } else {
               "These settings show once the plugin has been on."
            }
         } else {
            "This plugin can't run on this version of Sunbird."
         };
         sections.push(ModalSection::Text {
            title: Some("Settings".to_owned()),
            text:  text.to_owned(),
         });
      }
      return PageModalSpec {
         title: plugin.display_name(),
         sections,
      };
   }
   if !on {
      sections.push(ModalSection::Text {
         title: None,
         text:  if supported {
            "This plugin is off. Changes save now and apply when you turn it on."
         } else {
            "This plugin can't run on this version of Sunbird. Its saved settings are below."
         }
         .to_owned(),
      });
   }
   for setting in &plugin.settings {
      // A button runs something in the plugin, which needs it on.
      if !on && matches!(setting.control, Control::Button) {
         continue;
      }
      sections.push(setting_section(&plugin.name, setting));
   }
   PageModalSpec {
      title: plugin.display_name(),
      sections,
   }
}

/// What the plugin is, reaches, supports on desktop, and last failed with.
fn about(plugin: &phoenix_runtime::PluginInfo) -> String {
   let mut about = Vec::new();
   match (&plugin.header.version, &plugin.header.author) {
      (Some(version), Some(author)) => about.push(format!("v{version} by {author}")),
      (Some(version), None) => about.push(format!("v{version}")),
      (None, Some(author)) => about.push(format!("By {author}")),
      (None, None) => {},
   }
   if plugin.permissions.is_empty() {
      about.push("Needs no special access".to_owned());
   } else {
      let labels = plugin
         .permissions
         .iter()
         .map(|permission| permission.label());
      about.push(format!("Can use: {}", labels.collect::<Vec<_>>().join(", ")));
   }
   match DesktopCompat::of(&plugin.name, &plugin.header.platform) {
      DesktopCompat::Full => {},
      DesktopCompat::Partial => about.push("Works with some limits on this device".to_owned()),
      DesktopCompat::Unsupported => about.push("Can't run on this device".to_owned()),
   }
   let broken = crate::holds::missing(&plugin.name);
   if plugin.state.is_on() && !broken.is_empty() {
      about.push(format!("Not working in this Discord version: {}", broken.join(", ")));
   }
   if let Some(err) = plugin.state.error() {
      about.push(format!("Error: {err}"));
   }
   about.join("\n")
}

/// Edit Code, then Reload while the plugin runs, or Remove while it is off.
fn page_actions(plugin: &phoenix_runtime::PluginInfo) -> Vec<ModalButton> {
   let mut actions = Vec::new();
   // A wasm plugin has no JS source to edit.
   if !phoenix_runtime::runs_wasm(&plugin.name) {
      let owned = plugin.name.clone();
      actions.push(page_button("Edit Code", false, move || {
         // Edit Code does not touch the GPUI window or app context.
         run(
            Action::EditPluginCode(owned.clone()),
            ptr::null_mut(),
            ptr::null_mut(),
         );
      }));
   }
   if plugin.state.is_on() && plugin.installed {
      let owned = plugin.name.clone();
      actions.push(page_button("Reload", false, move || {
         phoenix_runtime::reload(&owned);
         refresh(&owned);
      }));
   }
   if !plugin.state.is_on() && plugin.installed {
      let owned = plugin.name.clone();
      actions.push(ModalButton {
         label:    "Remove".to_owned(),
         danger:   true,
         primary:  false,
         on_press: Arc::new(move || {
            // Removing a plugin does not touch the GPUI window or app context.
            run(
               Action::UninstallPlugin(owned.clone()),
               ptr::null_mut(),
               ptr::null_mut(),
            );
            if let Some(id) = page_id(&owned) {
               crate::modal::close_page(id);
            }
         }),
      });
   }
   actions
}

/// One setting on a plugin's modal. Each change shows the page again.
fn setting_section(plugin: &str, setting: &phoenix_runtime::Setting) -> ModalSection {
   let title = |shown: Option<&str>| {
      let mut line = setting.title.clone();
      for part in [setting.description.as_deref(), shown]
         .into_iter()
         .flatten()
      {
         if !part.is_empty() {
            line.push_str(" · ");
            line.push_str(part);
         }
      }
      Some(line)
   };
   let (plugin, key) = (plugin.to_owned(), setting.key.clone());
   match &setting.control {
      Control::Switch(checked) => {
         ModalSection::Switch {
            id:          format!("sunbird-set-{plugin}-{key}"),
            label:       setting.title.clone(),
            description: setting.description.clone(),
            checked:     *checked,
            on_toggle:   Arc::new(move |on| {
               phoenix_runtime::set_setting(&plugin, &key, Chosen::Switch(on));
               refresh(&plugin);
            }),
         }
      },
      Control::Select { options, chosen } => {
         select_section(&plugin, &key, setting, options, Picked::One(chosen))
      },
      Control::Multi { options, chosen } => {
         select_section(&plugin, &key, setting, options, Picked::Many(chosen))
      },
      Control::Button => {
         ModalSection::Buttons {
            title:   setting.description.clone(),
            buttons: vec![page_button(&setting.title, false, move || {
               phoenix_runtime::press(&plugin, &key);
            })],
         }
      },
      Control::Notice { danger } => {
         ModalSection::Notice {
            title:  setting.title.clone(),
            text:   setting.description.clone().unwrap_or_default(),
            danger: *danger,
         }
      },
      Control::Text(value) => {
         ModalSection::Field {
            id:          format!("sunbird-set-{plugin}-{key}"),
            label:       setting.title.clone(),
            description: setting.description.clone(),
            initial:     value.clone(),
            multiline:   setting.multiline,
            on_change:   Arc::new(move |text| {
               phoenix_runtime::set_setting(&plugin, &key, Chosen::Text(text));
            }),
         }
      },
      Control::Number(value) => {
         ModalSection::Field {
            id:          format!("sunbird-set-{plugin}-{key}"),
            label:       setting.title.clone(),
            description: setting.description.clone(),
            initial:     value.to_string(),
            multiline:   false,
            // Text that is not a number yet waits for the next change.
            on_change:   Arc::new(move |text| {
               if let Ok(number) = text.trim().parse::<f64>()
                  && number.is_finite()
               {
                  phoenix_runtime::set_setting(&plugin, &key, Chosen::Number(number));
               }
            }),
         }
      },
      // A secret is never drawn, so it is typed into the editor, which starts
      // empty.
      Control::Secret(value) => {
         let shown = if value.is_empty() { "not set" } else { "set" };
         let reopen = plugin.clone();
         let field = SettingField {
            plugin,
            key,
            title: setting.title.clone(),
            // Closing the editor brings the page back, still showing the old
            // value.
            then: Some(Arc::new(move || refresh(&reopen))),
         };
         ModalSection::Buttons {
            title:   title(Some(shown)),
            buttons: vec![page_button("Edit", false, move || {
               crate::modal::open_setting_editor(field.clone());
            })],
         }
      },
   }
}

/// What a select (one value) or multiselect (any number) setting holds.
#[derive(Clone, Copy)]
enum Picked<'a> {
   One(&'a str),
   Many(&'a [String]),
}

impl Picked<'_> {
   fn has(self, value: &str) -> bool {
      match self {
         Self::One(chosen) => chosen == value,
         Self::Many(chosen) => chosen.iter().any(|picked| picked == value),
      }
   }
}

/// A select or multiselect setting as a dropdown, open while [`OPEN_SELECT`]
/// names it. A multiselect's menu stays open while options are ticked.
fn select_section(
   plugin: &str,
   key: &str,
   setting: &phoenix_runtime::Setting,
   options: &[phoenix_runtime::Choice],
   picked: Picked<'_>,
) -> ModalSection {
   let this = (plugin.to_owned(), key.to_owned());
   let (opened, open) = {
      let open = OPEN_SELECT.lock().unwrap_or_else(PoisonError::into_inner);
      (open.opened, open.select.as_ref() == Some(&this))
   };
   let labels: Vec<&str> = options
      .iter()
      .filter(|option| picked.has(&option.value))
      .map(|option| option.label.as_str())
      .collect();
   let shown = match (picked, labels.as_slice()) {
      (Picked::One(chosen), []) => chosen.to_owned(),
      (Picked::Many(_), []) => "None".to_owned(),
      (_, [one]) => (*one).to_owned(),
      (_, [first, second]) => format!("{first}, {second}"),
      (_, [first, rest @ ..]) => format!("{first} and {} more", rest.len()),
   };
   let many = matches!(picked, Picked::Many(_));
   let options = options
      .iter()
      .map(|option| {
         let (plugin, key, value) = (plugin.to_owned(), key.to_owned(), option.value.clone());
         // A second tick can land before the page rebuilds, so the press reads
         // what the setting holds then, and finds its option by value.
         let pick: OnPress = Arc::new(move || {
            if !many {
               let mut open = OPEN_SELECT.lock().unwrap_or_else(PoisonError::into_inner);
               if open
                  .select
                  .as_ref()
                  .is_some_and(|(owner, open_key)| *owner == plugin && *open_key == key)
               {
                  open.select = None;
               }
               drop(open);
            }
            if let Some(next) = phoenix_runtime::plugins()
               .into_iter()
               .find(|info| info.name == plugin)
               .and_then(|info| info.settings.into_iter().find(|setting| setting.key == key))
               .and_then(|setting| {
                  let (Control::Select { options, .. } | Control::Multi { options, .. }) =
                     &setting.control
                  else {
                     return None;
                  };
                  let at = options.iter().position(|choice| choice.value == value)?;
                  setting.control.pick(at)
               })
            {
               phoenix_runtime::set_setting(&plugin, &key, next);
            }
            refresh(&plugin);
         });
         (option.label.clone(), picked.has(&option.value), pick)
      })
      .collect();
   ModalSection::Select {
      id: format!("sunbird-set-{plugin}-{key}"),
      label: setting.title.clone(),
      description: setting.description.clone(),
      chosen: shown,
      open,
      checks: many,
      toggle: Arc::new(move || {
         let mut open = OPEN_SELECT.lock().unwrap_or_else(PoisonError::into_inner);
         if open.opened != opened {
            return;
         }
         open.select = if open.select.as_ref() == Some(&this) {
            None
         } else {
            Some(this.clone())
         };
         drop(open);
         refresh(&this.0);
      }),
      options,
   }
}

#[cfg(test)]
mod tests {
   use phoenix_runtime::{
      Control,
      Header,
      PluginInfo,
      PluginState,
      Setting,
   };

   use super::*;

   fn plugin(
      name: &str,
      state: PluginState,
      settings: Vec<Setting>,
      has_settings: bool,
   ) -> PluginInfo {
      PluginInfo {
         name: name.to_owned(),
         state,
         installed: true,
         bundled: true,
         header: Header {
            description: Some("What it does.".to_owned()),
            author: Some("DavidHiFi".to_owned()),
            has_settings,
            ..Header::default()
         },
         settings,
         permissions: Vec::new(),
      }
   }

   fn switch(key: &str) -> Setting {
      Setting {
         key: key.to_owned(),
         title: "A switch".to_owned(),
         description: None,
         control: Control::Switch(false),
         multiline: false,
      }
   }

   fn texts(spec: &PageModalSpec) -> Vec<String> {
      spec.sections
         .iter()
         .filter_map(|section| match section {
            ModalSection::Text { text, .. } => Some(text.clone()),
            _ => None,
         })
         .collect()
   }

   fn switches(spec: &PageModalSpec) -> usize {
      spec.sections
         .iter()
         .filter(|section| matches!(section, ModalSection::Switch { .. }))
         .count()
   }

   #[test]
   fn a_plugin_without_settings_shows_no_settings_section() {
      let spec = page_of(&plugin("plain", PluginState::Off, Vec::new(), false), false);
      assert_eq!(spec.title, "Plain");
      assert!(texts(&spec).iter().all(|text| !text.contains("settings")));
   }

   #[test]
   fn an_off_plugin_shows_its_settings_with_a_note() {
      let spec = page_of(
         &plugin("hc-thing", PluginState::Off, vec![switch("one")], true),
         false,
      );
      assert_eq!(spec.title, "Thing");
      assert_eq!(switches(&spec), 1);
      assert!(
         texts(&spec)
            .iter()
            .any(|text| text.contains("Changes save now"))
      );
   }

   #[test]
   fn an_on_plugin_shows_its_settings_without_the_note() {
      let spec = page_of(
         &plugin("hc-thing", PluginState::On, vec![switch("one")], true),
         false,
      );
      assert_eq!(switches(&spec), 1);
      assert!(
         texts(&spec)
            .iter()
            .all(|text| !text.contains("Changes save now"))
      );
   }

   #[test]
   fn an_off_plugin_being_read_says_loading() {
      let spec = page_of(
         &plugin("hc-thing", PluginState::Off, Vec::new(), true),
         true,
      );
      assert!(texts(&spec).iter().any(|text| text.contains("Loading")));
   }

   #[test]
   fn a_failed_plugin_is_treated_as_on_and_shows_its_error() {
      let spec = page_of(
         &plugin(
            "hc-thing",
            PluginState::Failed("boom".to_owned()),
            vec![switch("one")],
            true,
         ),
         false,
      );
      assert_eq!(switches(&spec), 1);
      assert!(texts(&spec).iter().any(|text| text.contains("boom")));
   }

   #[test]
   fn an_unsupported_plugin_says_it_cannot_run() {
      let spec = page_of(
         &plugin(
            "hc-thing",
            PluginState::Unsupported { requested: false },
            Vec::new(),
            true,
         ),
         false,
      );
      assert!(texts(&spec).iter().any(|text| text.contains("can't run")));
   }

   #[test]
   fn an_unsupported_plugin_with_settings_says_they_are_saved() {
      let spec = page_of(
         &plugin(
            "hc-thing",
            PluginState::Unsupported { requested: false },
            vec![switch("one")],
            true,
         ),
         false,
      );
      assert_eq!(switches(&spec), 1);
      assert!(
         texts(&spec)
            .iter()
            .any(|text| text.contains("saved settings"))
      );
   }

   #[test]
   fn the_page_is_titled_by_the_plugin_s_own_name() {
      let mut info = plugin("hc-chat-gpt", PluginState::Off, Vec::new(), false);
      info.header.display_name = Some("Chat GPT".to_owned());
      assert_eq!(page_of(&info, false).title, "Chat GPT");
   }
}
