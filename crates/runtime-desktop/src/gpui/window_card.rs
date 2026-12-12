//! The General tab's Window card: Windows' titlebar, the glass, the corners,
//! the app icon and the minimum size, each with its default and one reset.

use std::sync::Arc;

use super::{
   Action,
   BtnSize,
   BtnVariant,
   Builder,
   RawDiv,
   SELECT_FN_VTBL,
   fraction,
   native_select,
   register_action,
};
use crate::window::{
   self,
   Choice,
   Corners,
   Glass,
   Icon,
   MAX_SHADE,
   MIN_MENU_OPACITY,
   Unfocused,
   WindowConfig,
};

/// What a Window card button or picker does.
#[derive(Clone, Copy)]
pub(super) enum WindowStep {
   Glass(Glass),
   Unfocused(Unfocused),
   Corners(Corners),
   Icon(Icon),
   PickIcon,
   Tint,
   Strength,
   Shade,
   MenuFill,
   MenuOpacity,
   Reset,
}

pub(super) fn card(b: &Builder) -> RawDiv {
   let config = window::load();
   let mut rows = glass_rows(b, &config);
   rows.extend(icon_rows(b, &config));
   let mut card = b.card(12.0, 16.0, 8.0, 0.20);
   for (at, row) in rows.into_iter().enumerate() {
      if at > 0 {
         card = b.push_div(card, b.divider());
      }
      card = b.push_div(card, row);
   }
   card
}

/// The titlebar, the glass and how it looks.
fn glass_rows(b: &Builder, config: &WindowConfig) -> Vec<RawDiv> {
   let defaults = WindowConfig::default();
   let mut rows = titlebar_rows(b, config);
   rows.extend(sheet_rows(b, config, &defaults));
   rows.extend(menu_rows(b, config, &defaults));
   rows.extend(background_rows(b, config));
   rows
}

/// The two titlebar switches.
fn titlebar_rows(b: &Builder, config: &WindowConfig) -> Vec<RawDiv> {
   let mut rows = vec![b.switch_row(
         "sunbird-window-native-titlebar",
         "Windows titlebar",
         Some(
            "Windows draws the titlebar, its buttons and snap layouts in place of Discord's \
             strip, and shows the channel name as the title.",
         ),
         config.native_titlebar,
         Action::SetWindowSwitch(|config, on| config.native_titlebar = on),
      ),
   ];
   rows.push(
      b.switch_row(
         "sunbird-window-hide-title-row",
         "Hide Discord's title row",
         Some(
            "With the native titlebar on, the row under it with back and forward, the inbox, help \
             and Discord's own window buttons hides, so only one titlebar shows. Off, the row \
             stays.",
         ),
         config.hide_title_row,
         Action::SetWindowSwitch(|config, on| config.hide_title_row = on),
      ),
   );
   rows
}

/// The glass sheet, its tint and how much of it the panels keep.
fn sheet_rows(b: &Builder, config: &WindowConfig, defaults: &WindowConfig) -> Vec<RawDiv> {
   let mut rows = Vec::new();
   rows.push(
      pick(
         b,
         "sunbird-window-glass",
         "Glass",
         "Frosted blur behind the titlebar and the window, as one sheet. Tinted keeps the colour \
          with no blur, and Off makes the window solid. Menus, pop-ups and tooltips draw inside \
          the window, where Windows cannot blur them, so they keep the menu backing below.",
         config.glass,
         WindowStep::Glass,
      ),
   );
   rows.push(
      b.action_row(
         "sunbird-window-tint",
         "Glass tint",
         &format!(
            "The colour laid over the blur, at {} percent. Default {} at {} percent.",
            config.strength,
            window::hex(defaults.tint),
            defaults.strength,
         ),
         &window::hex(config.tint),
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::Window(WindowStep::Tint),
      ),
   );
   rows.push(
      b.action_row(
         "sunbird-window-strength",
         "Tint strength",
         "How much the tint covers the blur, 0 to 100 percent. Lower shows more of what is \
          behind, blurred.",
         &format!("{}%", config.strength),
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::Window(WindowStep::Strength),
      ),
   );
   rows.push(
      b.action_row(
         "sunbird-window-shade",
         "Panel shade",
         &format!(
            "How much of their own colour the side bars and lists keep over the glass, 0 to \
             {MAX_SHADE} percent. The chat under the titlebar stays clear at every value, so the \
             two read as one sheet. 0 makes the side bars clear too. Default {} percent.",
            defaults.shade,
         ),
         &format!("{}%", config.shade),
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::Window(WindowStep::Shade),
      ),
   );
   rows
}

/// How menus, pop-ups and cards back and fade.
fn menu_rows(b: &Builder, config: &WindowConfig, defaults: &WindowConfig) -> Vec<RawDiv> {
   let mut rows = Vec::new();
   rows.push(
      b.action_row(
         "sunbird-window-menu-fill",
         "Menu backing",
         &format!(
            "Menus, pop-ups and cards draw over other things in the window. When a theme gives \
             them a see-through colour, it is laid on this one so text behind never reads \
             through. Default {}.",
            window::hex(defaults.menu_fill),
         ),
         &window::hex(config.menu_fill),
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::Window(WindowStep::MenuFill),
      ),
   );
   rows.push(
      b.action_row(
         "sunbird-window-menu-opacity",
         "Menu opacity",
         &format!(
            "How solid menus, pop-ups and cards draw, {MIN_MENU_OPACITY} to 100 percent. Default \
             {} percent, where nothing behind them shows.",
            defaults.menu_opacity,
         ),
         &format!("{}%", config.menu_opacity),
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::Window(WindowStep::MenuOpacity),
      ),
   );
   rows
}

/// The window's background when focus or the battery saver moves.
fn background_rows(b: &Builder, config: &WindowConfig) -> Vec<RawDiv> {
   let mut rows = vec![pick(
         b,
         "sunbird-window-unfocused",
         "When the window is in the background",
         "Glass can stay, or the window can go solid while another app has focus.",
         config.unfocused,
         WindowStep::Unfocused,
      ),
   ];
   rows.push(
      b.switch_row(
         "sunbird-window-battery-glass",
         "Glass on battery saver",
         Some("Keep the glass while battery saver is on. Off, the window goes solid to save power."),
         config.battery_glass,
         Action::SetWindowSwitch(|config, on| config.battery_glass = on),
      ),
   );
   rows
}

/// The corners, the app icon and the rest.
fn icon_rows(b: &Builder, config: &WindowConfig) -> Vec<RawDiv> {
   let mut rows = Vec::new();
   rows.push(
      pick(
         b,
         "sunbird-window-corners",
         "Corners",
         "The window's corners, drawn by Windows.",
         config.corners,
         WindowStep::Corners,
      ),
   );
   rows.push(
      pick(
         b,
         "sunbird-window-icon",
         "App icon",
         "The icon on the window, the taskbar, Alt+Tab and the tray. Discord puts its own back \
          everywhere.",
         config.icon,
         WindowStep::Icon,
      ),
   );
   let file = if config.icon_path.is_empty() {
      "None chosen yet.".to_owned()
   } else {
      config.icon_path.clone()
   };
   rows.push(
      b.action_row(
         "sunbird-window-icon-file",
         "Your own icon",
         &format!("A .ico or .png file. {file}"),
         "Choose File",
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::Window(WindowStep::PickIcon),
      ),
   );
   rows.push(
      b.switch_row(
         "sunbird-window-tray-icon",
         "Tray icon follows",
         Some("The tray shows the app icon too, in place of Discord's own and its unread dot."),
         config.tray_icon,
         Action::SetWindowSwitch(|config, on| config.tray_icon = on),
      ),
   );
   rows.push(
      b.switch_row(
         "sunbird-window-shortcuts",
         "Shortcuts follow",
         Some(
            "The Start menu, desktop and pinned taskbar shortcuts for Discord and Sunbird show \
             the app icon. Each is backed up before its first change.",
         ),
         config.shortcuts,
         Action::SetWindowSwitch(|config, on| config.shortcuts = on),
      ),
   );
   rows.push(
      b.switch_row(
         "sunbird-window-no-min-size",
         "Let the window shrink",
         Some("Resize the window below Discord's own minimum size."),
         config.no_min_size,
         Action::SetWindowSwitch(|config, on| config.no_min_size = on),
      ),
   );
   rows.push(b.text_block("Status", &window::status()));
   rows.push(
      b.action_row(
         "sunbird-window-reset",
         "Reset window settings",
         "Every setting on this card goes back to its default.",
         "Reset",
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::Window(WindowStep::Reset),
      ),
   );
   rows
}

/// A title, a line under it, and a picker of `T`'s choices, or a button that
/// steps to the next choice where the native picker is missing.
fn pick<T: Choice>(
   b: &Builder,
   id: &str,
   title: &str,
   subtitle: &str,
   current: T,
   step: fn(T) -> WindowStep,
) -> RawDiv {
   let at = T::ALL.iter().position(|&choice| choice == current).unwrap_or(0);
   let names: Vec<&str> = T::ALL.iter().map(|choice| choice.label()).collect();
   if b.sym.div_push_any.is_some() {
      let choose = register_action(Action::Choose(
         T::ALL.iter().map(|&choice| Action::Window(step(choice))).collect(),
      ));
      if let Some(mut select) = native_select(id, &names, Some(at), &raw const SELECT_FN_VTBL, choose)
      {
         let mut stack = b.v_stack(8.0);
         stack = b.push_div(stack, b.text_block(title, subtitle));
         let mut wrap = b.raw_div();
         b.style_div(&mut wrap, |s| s.length(s.at.size[0], fraction(1.0)));
         if b.push_any(&mut wrap, &mut select) {
            return b.push_div(stack, wrap);
         }
      }
   }
   let next = T::ALL[(at + 1) % T::ALL.len()];
   b.action_row(
      id,
      title,
      subtitle,
      current.label(),
      BtnVariant::Secondary,
      BtnSize::Medium,
      Action::Window(step(next)),
   )
}

pub(super) fn run(step: WindowStep) {
   let defaults = WindowConfig::default();
   match step {
      WindowStep::Glass(glass) => window::update(|config| config.glass = glass),
      WindowStep::Unfocused(unfocused) => window::update(|config| config.unfocused = unfocused),
      WindowStep::Corners(corners) => window::update(|config| config.corners = corners),
      WindowStep::Icon(Icon::Custom) if window::load().icon_path.is_empty() => pick_icon(),
      WindowStep::Icon(icon) => window::update(|config| config.icon = icon),
      WindowStep::PickIcon => pick_icon(),
      WindowStep::Tint => prompt(
         &format!("Glass tint, as #rrggbb (default {})", window::hex(defaults.tint)),
         |text| {
            let color = phoenix_themes::parse_css_color(text.trim())
               .ok_or("That is not a colour. Try one like #1e1e2e.")?;
            window::update(|config| config.tint = color.with_alpha(u8::MAX));
            Ok(())
         },
      ),
      WindowStep::Strength => prompt(
         &format!("Tint strength, 0 to 100 (default {})", defaults.strength),
         |text| {
            let value = percent(text, 100)?;
            window::update(|config| config.strength = value);
            Ok(())
         },
      ),
      WindowStep::Shade => prompt(
         &format!("Panel shade, 0 to {MAX_SHADE} (default {})", defaults.shade),
         |text| {
            let value = percent(text, MAX_SHADE)?;
            window::update(|config| config.shade = value);
            Ok(())
         },
      ),
      WindowStep::MenuFill => prompt(
         &format!("Menu backing, as #rrggbb (default {})", window::hex(defaults.menu_fill)),
         |text| {
            let color = phoenix_themes::parse_css_color(text.trim())
               .ok_or("That is not a colour. Try one like #1e1e2e.")?;
            window::update(|config| config.menu_fill = color.with_alpha(u8::MAX));
            Ok(())
         },
      ),
      WindowStep::MenuOpacity => prompt(
         &format!(
            "Menu opacity, {MIN_MENU_OPACITY} to 100 (default {})",
            defaults.menu_opacity
         ),
         |text| {
            let value = percent(text, 100)?;
            if value < MIN_MENU_OPACITY {
               return Err("Below 80 percent, text behind a menu reads through it.");
            }
            window::update(|config| config.menu_opacity = value);
            Ok(())
         },
      ),
      WindowStep::Reset => {
         window::reset();
         phoenix_ui_desktop::toast("Window settings are back to their defaults.");
      },
   }
   crate::settings::refresh();
}

fn percent(text: &str, max: u8) -> Result<u8, &'static str> {
   text
      .trim()
      .trim_end_matches('%')
      .trim()
      .parse::<u8>()
      .ok()
      .filter(|&value| value <= max)
      .ok_or("That number is out of range.")
}

fn prompt(title: &str, apply: fn(&str) -> Result<(), &'static str>) {
   crate::modal::open_prompt(crate::modal::Prompt {
      title:     title.to_owned(),
      on_submit: Arc::new(move |text| {
         if let Err(err) = apply(&text) {
            phoenix_ui_desktop::toast(err);
         }
         crate::settings::refresh();
      }),
   });
}

const PICK_ICON: phoenix_ui_desktop::Pick = phoenix_ui_desktop::Pick {
   title:      "Choose an app icon (.ico, .png)",
   label:      "Icons",
   extensions: &["ico", "png"],
};

fn pick_icon() {
   let spawned = std::thread::Builder::new()
      .name("sunbird-icon-pick".to_owned())
      .spawn(|| {
         let Some(path) = phoenix_ui_desktop::pick_path(&PICK_ICON) else {
            return;
         };
         let path = path.to_string_lossy().into_owned();
         window::update(|config| {
            config.icon = Icon::Custom;
            config.icon_path = path;
         });
         crate::settings::refresh();
      });
   if let Err(err) = spawned {
      log::warn!("window: icon picker: {err}");
   }
}
