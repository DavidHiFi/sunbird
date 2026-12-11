//! The Plugins tab's filters, kept in `plugin-filters.conf` in Sunbird's home
//! so the tab opens the way it was left. `key=value` lines: `status`,
//! `source` and `author`. Delete the file to reset them.

use std::path::PathBuf;

use super::{
   PluginFilter,
   PluginSource,
   UiState,
};

const FILE: &str = "plugin-filters.conf";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Filters {
   pub(super) status: PluginFilter,
   pub(super) source: PluginSource,
   pub(super) author: Option<String>,
}

impl Default for Filters {
   fn default() -> Self {
      Self {
         status: PluginFilter::All,
         source: PluginSource::All,
         author: None,
      }
   }
}

impl Filters {
   /// Unknown keys and values fall back to the defaults.
   pub(super) fn parse(text: &str) -> Self {
      let mut filters = Self::default();
      for (key, value) in text
         .lines()
         .filter_map(|line| line.split_once('='))
         .map(|(key, value)| (key.trim(), value.trim()))
      {
         match key {
            "status" => {
               filters.status = PluginFilter::ALL
                  .into_iter()
                  .find(|status| status.key() == value)
                  .unwrap_or(PluginFilter::All);
            },
            "source" => {
               filters.source = PluginSource::ALL
                  .into_iter()
                  .find(|source| source.key() == value)
                  .unwrap_or(PluginSource::All);
            },
            "author" => filters.author = (!value.is_empty()).then(|| value.to_owned()),
            _ => {},
         }
      }
      filters
   }

   pub(super) fn format(&self) -> String {
      format!(
         "status={}\nsource={}\nauthor={}\n",
         self.status.key(),
         self.source.key(),
         self
            .author
            .as_deref()
            .unwrap_or_default()
            .replace(['\n', '\r'], " "),
      )
   }

   fn of(ui: &UiState) -> Self {
      Self {
         status: ui.filter,
         source: ui.source,
         author: ui.author.clone(),
      }
   }
}

fn path() -> Option<PathBuf> {
   phoenix_runtime::state().map(|state| state.home.join(FILE))
}

/// Fills `ui`'s filters from the file once, after Sunbird's home is known.
pub(super) fn load_once(ui: &mut UiState) {
   if ui.filters_loaded {
      return;
   }
   let Some(path) = path() else {
      return;
   };
   ui.filters_loaded = true;
   let Ok(text) = std::fs::read_to_string(path) else {
      return;
   };
   let Filters {
      status,
      source,
      author,
   } = Filters::parse(&text);
   ui.filter = status;
   ui.source = source;
   ui.author = author;
}

/// Writes `ui`'s filters. A few bytes, written in place so two quick changes
/// can't land out of order.
pub(super) fn save(ui: &UiState) {
   let Some(path) = path() else {
      return;
   };
   if let Err(err) = std::fs::write(&path, Filters::of(ui).format()) {
      log::warn!("{FILE}: {err}");
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn filters_survive_a_round_trip() {
      let filters = Filters {
         status: PluginFilter::Disabled,
         source: PluginSource::HaloCord,
         author: Some("DavidHiFi".to_owned()),
      };
      assert_eq!(Filters::parse(&filters.format()), filters);
   }

   #[test]
   fn a_missing_or_odd_file_means_no_filters() {
      assert_eq!(Filters::parse(""), Filters::default());
      assert_eq!(
         Filters::parse("status=sideways\nsource=\nauthor=\nnoise"),
         Filters::default()
      );
   }
}
