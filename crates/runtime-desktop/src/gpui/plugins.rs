//! The Plugins tab: one toolbar for search, install and bulk actions, then an
//! equal-height card grid.

use phoenix_runtime::PluginInfo;

use super::{
   Action,
   BtnSize,
   BtnVariant,
   Builder,
   DesktopCompat,
   OpenMenu,
   PluginFilter,
   RawDiv,
   UiState,
   chain,
   chrome::Theme,
   developer_of,
   display_title,
   fraction,
   gpui_px,
   matches_query,
   source_of,
};

/// Settings' gear, for a card whose plugin or theme has settings.
pub(super) const GEAR_SVG: &str =
   "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path fill-rule=\"evenodd\" \
    d=\"M19.90 9.81 L22.64 10.17 L22.64 13.83 L19.90 14.19 L19.13 16.04 L20.82 18.23 L18.23 20.82 \
    L16.04 19.13 L14.19 19.90 L13.83 22.64 L10.17 22.64 L9.81 19.90 L7.96 19.13 L5.77 20.82 L3.18 \
    18.23 L4.87 16.04 L4.10 14.19 L1.36 13.83 L1.36 10.17 L4.10 9.81 L4.87 7.96 L3.18 5.77 L5.77 \
    3.18 L7.96 4.87 L9.81 4.10 L10.17 1.36 L13.83 1.36 L14.19 4.10 L16.04 4.87 L18.23 3.18 L20.82 \
    5.77 L19.13 7.96Z M12 8.6 A3.4 3.4 0 1 0 12 15.4 A3.4 3.4 0 1 0 12 8.6Z\"/></svg>";

/// An `i` in a ring, for a card whose plugin has only details.
const INFO_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path \
                        fill-rule=\"evenodd\" d=\"M12 2 A10 10 0 1 0 12 22 A10 10 0 1 0 12 2Z M12 \
                        3.8 A8.2 8.2 0 1 1 12 20.2 A8.2 8.2 0 1 1 12 3.8Z M10.9 10.5 H13.1 V17 \
                        H10.9Z M12 6.4 A1.35 1.35 0 1 0 12 9.1 A1.35 1.35 0 1 0 12 6.4Z\"/></svg>";

const FILTERS: [PluginFilter; 3] = [
   PluginFilter::All,
   PluginFilter::Enabled,
   PluginFilter::Disabled,
];

const KNOWN_SOURCES: [&str; 5] = ["HaloCord", "TestCord", "Equicord", "Vencord", "Sunbird"];

/// The filters, the install buttons and the bulk controls, then the plugin
/// grid.
pub(super) fn render_tab(
   b: &Builder,
   root: RawDiv,
   plugins: &[PluginInfo],
   ui: &UiState,
   search: Option<crate::modal::PageField>,
) -> RawDiv {
   // The catalog entries carry each plugin's title, source and developer;
   // fetch them so those show here too, not only in the Catalog tab.
   phoenix_runtime::repos::fetch_all(false);
   phoenix_runtime::update::fetch_catalog();

   let mut dropdowns = vec![super::page::Dropdown {
      id:      "sunbird-plugin-filter",
      label:   ui.filter.label().to_owned(),
      open:    ui.open_menu == OpenMenu::Filter,
      toggle:  Action::ToggleFilterMenu,
      options: FILTERS
         .into_iter()
         .map(|filter| {
            (
               filter.label().to_owned(),
               filter == ui.filter,
               Action::SetFilter(filter),
            )
         })
         .collect(),
   }];

   source_developer_dropdowns(&mut dropdowns, plugins, ui);

   let (root, query) =
      super::page::toolbar(b, root, search, &dropdowns, toolbar_actions(b));

   // Only the first window of cards is built; building every card on every
   // draw stalls the page at a few hundred installed plugins.
   let kept: Vec<&PluginInfo> = plugins
      .iter()
      .filter(|plugin| {
         ui.filter.keeps(plugin)
            && ui
               .source_filter
               .as_deref()
               .is_none_or(|source| source_of(plugin) == Some(source))
            && ui
               .developer_filter
               .as_deref()
               .is_none_or(|developer| developer_of(plugin) == Some(developer))
            && matches_query(
               &plugin.name,
               &[
                  plugin.header.title.as_deref(),
                  plugin.header.description.as_deref(),
                  source_of(plugin),
                  developer_of(plugin),
               ],
               &query,
            )
      })
      .collect();
   let total = kept.len();
   let shown = ui.plugins_shown.min(total);
   let cards: Vec<RawDiv> = kept
      .into_iter()
      .take(shown)
      .map(|plugin| card(b, plugin))
      .collect();
   let empty = if plugins.is_empty() {
      "Open Plugin Catalog to install plugins."
   } else {
      "No plugins match the current filters."
   };
   let mut root = b.push_div(root, grid(b, "Plugins", cards, empty, total));
   if shown < total {
      let mut row = b.h_row(6.0, false);
      row = b.push_button(
         row,
         "sunbird-plugins-show-more",
         &format!("Show more ({shown} of {total})"),
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::ShowMorePlugins,
      );
      root = b.push_div(root, row);
   }
   root
}

/// The source and developer filter dropdowns, each only when some plugin
/// carries a source or developer to filter by.
fn source_developer_dropdowns(
   dropdowns: &mut Vec<super::page::Dropdown>,
   plugins: &[PluginInfo],
   ui: &UiState,
) {
   let mut sources: Vec<String> = KNOWN_SOURCES
      .into_iter()
      .filter(|known| plugins.iter().any(|plugin| source_of(plugin) == Some(*known)))
      .map(str::to_owned)
      .collect();
   let mut extra: Vec<String> = plugins
      .iter()
      .filter_map(|plugin| source_of(plugin).map(str::to_owned))
      .filter(|source| !sources.contains(source))
      .collect::<std::collections::BTreeSet<_>>()
      .into_iter()
      .collect();
   sources.append(&mut extra);
   if !sources.is_empty() {
      let mut options = vec![(
         "All sources".to_owned(),
         ui.source_filter.is_none(),
         Action::SetSourceFilter(None),
      )];
      options.extend(sources.into_iter().map(|source| {
         (
            source.clone(),
            ui.source_filter.as_deref() == Some(source.as_str()),
            Action::SetSourceFilter(Some(source)),
         )
      }));
      dropdowns.push(super::page::Dropdown {
         id:      "sunbird-plugin-source-filter",
         label:   ui.source_filter.clone().unwrap_or_else(|| "All sources".to_owned()),
         open:    ui.open_menu == OpenMenu::Source,
         toggle:  Action::ToggleSourceMenu,
         options,
      });
   }

   let developers: Vec<String> = plugins
      .iter()
      .filter_map(|plugin| developer_of(plugin).map(str::to_owned))
      .collect::<std::collections::BTreeSet<_>>()
      .into_iter()
      .collect();
   if !developers.is_empty() {
      let mut options = vec![(
         "All developers".to_owned(),
         ui.developer_filter.is_none(),
         Action::SetDeveloperFilter(None),
      )];
      options.extend(developers.into_iter().map(|developer| {
         (
            developer.clone(),
            ui.developer_filter.as_deref() == Some(developer.as_str()),
            Action::SetDeveloperFilter(Some(developer)),
         )
      }));
      dropdowns.push(super::page::Dropdown {
         id:      "sunbird-plugin-developer-filter",
         label:   ui.developer_filter.clone().unwrap_or_else(|| "All developers".to_owned()),
         open:    ui.open_menu == OpenMenu::Developer,
         toggle:  Action::ToggleDeveloperMenu,
         options,
      });
   }
}

/// Shows Sunbird's plugins folder in the file manager. The opener waits for
/// its child, so it runs off Discord's UI thread.
pub(super) fn open_folder() {
   let Some(dir) = phoenix_runtime::state().map(phoenix_runtime::State::plugins_dir) else {
      return;
   };
   std::thread::spawn(move || crate::gpui_theme::open_dir(&dir));
}

/// The install buttons, the folder button and the bulk switches beside the
/// filter.
fn toolbar_actions(b: &Builder) -> RawDiv {
   let mut actions = b.h_row(6.0, false);
   // Five buttons can still be wider than a narrow page.
   const FLEX_WRAP: u8 = 1;
   b.style_div(&mut actions, |s| s.set(s.at.flex_wrap, FLEX_WRAP));
   actions = b.push_button(
      actions,
      "sunbird-toolbar-install-url",
      "+ URL",
      BtnVariant::Primary,
      BtnSize::Small,
      Action::OpenInstallUrl,
   );
   actions = b.push_button(
      actions,
      "sunbird-toolbar-install-file",
      "+ File",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::InstallFromFile,
   );
   actions = b.push_button(
      actions,
      "sunbird-plugins-folder",
      "Open Folder",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::OpenPluginsFolder,
   );

   actions = b.push_button(
      actions,
      "sunbird-bulk-enable",
      "Enable All",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::SetAllPlugins(true),
   );
   actions = b.push_button(
      actions,
      "sunbird-bulk-disable",
      "Disable All",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::SetAllPlugins(false),
   );
   actions
}

/// HSLA red for a plugin whose patch this Discord build lacks.
const BROKEN: [f32; 4] = [0.0, 0.85, 0.68, 1.0];

/// A plugin's card: its name, description and desktop support on the left,
/// the gear or info icon and its switch on the right.
fn card(b: &Builder, plugin: &PluginInfo) -> RawDiv {
   let mut desc = plugin.header.description.clone().unwrap_or_default();
   let meta = match (source_of(plugin), developer_of(plugin)) {
      (Some(source), Some(developer)) => format!("{source} · by {developer}"),
      (Some(source), None) => source.to_owned(),
      (None, Some(developer)) => format!("by {developer}"),
      (None, None) => String::new(),
   };
   if !meta.is_empty() {
      if !desc.is_empty() {
         desc.push_str(" · ");
      }
      desc.push_str(&meta);
   }
   // The modal shows the whole error; a stack trace would stretch the card.
   if let Some(err) = plugin.state.error().and_then(|err| err.lines().next()) {
      if !desc.is_empty() {
         desc.push_str(" · ");
      }
      desc.push_str("Error: ");
      desc.push_str(err);
   }
   let broken = plugin.state.is_on() && !crate::holds::missing(&plugin.name).is_empty();
   let badge = if broken {
      b.chip("Broken on this Discord build", BROKEN, 0.14)
   } else {
      b.compat_badge(DesktopCompat::of(&plugin.name, &plugin.header.platform))
   };
   let text = card_text(b, &display_title(plugin), &desc, badge);

   let mut controls = b.h_row(8.0, false);
   let (svg, fallback) = if plugin.settings.is_empty() {
      (INFO_SVG, "i")
   } else {
      (GEAR_SVG, "\u{2699}")
   };
   if let Some(icon) = b.icon_button(svg, fallback, Action::OpenPlugin(plugin.name.clone())) {
      controls = b.push_div(controls, icon);
   }
   // A plugin this platform cannot run has nothing to switch.
   if plugin.state.supported() {
      controls = b.push_div(
         controls,
         b.switch_row(
            &format!("sunbird-plugin-{}", plugin.name),
            "",
            None,
            plugin.state.is_on(),
            Action::TogglePlugin(plugin.name.clone()),
         ),
      );
   }
   frame(b, text, controls)
}

/// A card's name over its description, with `badge` under them.
pub(super) fn card_text(b: &Builder, name: &str, desc: &str, badge: Option<RawDiv>) -> RawDiv {
   let mut text = b.v_stack(6.0);
   // The styled lines need optional symbols; a build without them still names
   // the plugin and shows its description through the required text block.
   match (
      b.text_line_weighted(name, b.theme.text, 15.0, Some(600.0)),
      b.text_line(desc, b.theme.muted, 13.0),
   ) {
      (Some(title), Some(line)) => {
         text = b.push_div(text, title);
         text = b.push_div(text, line);
      },
      _ => text = b.push_div(text, b.text_block(name, desc)),
   }
   match badge {
      Some(badge) => b.push_div(text, badge),
      None => text,
   }
}

/// `title` and `total` over `cards`, two to a row and as tall as the
/// tallest in their row, or `empty` when there are none. `total` may exceed
/// `cards.len()` when the caller builds only a window of them.
pub(super) fn grid(
   b: &Builder,
   title: &str,
   cards: Vec<RawDiv>,
   empty: &str,
   total: usize,
) -> RawDiv {
   const ALIGN_STRETCH: u8 = 6;
   let mut body = b.v_stack(10.0);
   if let Some(label) = b.text_line_weighted(
      &format!("{title} ({total})"),
      b.theme.text,
      16.0,
      Some(600.0),
   ) {
      body = b.push_div(body, label);
   }
   if cards.is_empty() {
      let mut message = b.card(8.0, 16.0, 8.0, 0.18);
      message = b.push_div(message, b.text_block("Nothing here", empty));
      return b.push_div(body, message);
   }
   let mut rows = b.v_stack(12.0);
   let mut cards = cards.into_iter();
   while let Some(first) = cards.next() {
      let mut row = b.h_row(12.0, false);
      b.style_div(&mut row, |s| s.set(s.at.align_items, ALIGN_STRETCH));
      row = b.push_div(row, first);
      if let Some(second) = cards.next() {
         row = b.push_div(row, second);
      } else {
         // An empty half keeps a lone last card as wide as the others.
         let mut spacer = b.raw_div();
         b.style_div(&mut spacer, |s| {
            s.length(s.at.size[0], fraction(0.5));
            s.float(s.at.flex_shrink, 0.0);
         });
         row = b.push_div(row, spacer);
      }
      rows = b.push_div(rows, row);
   }
   b.push_div(body, rows)
}

/// A half-width card: `body` on the left, `controls` on the right.
pub(super) fn frame(b: &Builder, body: RawDiv, controls: RawDiv) -> RawDiv {
   const ALIGN_START: u8 = 2;
   const JUSTIFY_SPACE_BETWEEN: u8 = 6;
   let mut card = chain(b.sym.div_flex, b.raw_div());
   b.style_div(&mut card, |s| {
      s.lengths(&s.at.gap, gpui_px(12.0));
      s.set(s.at.align_items, ALIGN_START);
      s.set(s.at.justify_content, JUSTIFY_SPACE_BETWEEN);
      s.lengths(&s.at.border_widths, gpui_px(1.0));
      s.lengths(&s.at.corner_radii, gpui_px(10.0));
      s.lengths(&s.at.padding, gpui_px(14.0));
      s.hsla(s.at.border_color, Theme::alpha(b.theme.border, 0.24));
      // A faint tint of the text color lifts the card off whatever the theme
      // paints behind it, where a solid surface gray clashed with dark themes.
      s.solid_background(Theme::alpha(b.theme.text, 0.03));
      s.length(s.at.size[0], fraction(0.5));
      // Flex items keep their content's width unless allowed below it, which
      // pushed the pair past the page and the text past the controls.
      s.length(s.at.min_size[0], gpui_px(0.0));
   });
   let mut body = body;
   b.style_div(&mut body, |s| {
      s.length(s.at.min_size[0], gpui_px(0.0));
      s.float(s.at.flex_shrink, 1.0);
   });
   card = b.push_div(card, body);
   let mut controls = controls;
   b.style_div(&mut controls, |s| s.float(s.at.flex_shrink, 0.0));
   b.push_div(card, controls)
}
