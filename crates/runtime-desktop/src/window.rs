//! The window tweaks on Windows: Windows' own titlebar in place of Discord's
//! strip, a frosted glass backdrop the titlebar and body share, the app icon
//! everywhere Windows shows it, and the window's minimum size.
//!
//! Saved in `window.conf` in Sunbird's home as `key=value` lines, apart from
//! `launcher.conf`, which the launchers read with `/bin/sh`.

use std::{
   path::PathBuf,
   sync::{
      Mutex,
      PoisonError,
   },
};

use phoenix_themes::{
   Color,
   parse_css_color,
};

#[cfg(windows)] mod windows;

/// A setting with a fixed set of choices, saved by name.
pub trait Choice: Copy + PartialEq + Sized + 'static {
   const ALL: &'static [Self];
   fn name(self) -> &'static str;
   fn label(self) -> &'static str;
   fn parse(raw: &str) -> Option<Self> {
      Self::ALL.iter().copied().find(|choice| choice.name() == raw.trim())
   }
}

macro_rules! choice {
   ($ty:ident { $($variant:ident => $name:literal, $label:literal),+ $(,)? }) => {
      #[derive(Clone, Copy, Debug, PartialEq, Eq)]
      pub enum $ty { $($variant),+ }

      impl Choice for $ty {
         const ALL: &'static [Self] = &[$(Self::$variant),+];

         fn name(self) -> &'static str {
            match self { $(Self::$variant => $name),+ }
         }

         fn label(self) -> &'static str {
            match self { $(Self::$variant => $label),+ }
         }
      }
   };
}

choice!(Glass {
   Frosted => "frosted", "Frosted",
   Clear => "clear", "Tinted, no blur",
   Off => "off", "Off (solid)",
});

choice!(Unfocused {
   Keep => "keep", "Stay glass",
   Solid => "solid", "Go solid",
});

choice!(Corners {
   Round => "round", "Round",
   Small => "small", "Slightly round",
   Square => "square", "Square",
});

choice!(Icon {
   Mocha => "mocha", "HaloCord Mocha",
   Green => "green", "HaloCord green",
   Discord => "discord", "Discord",
   Custom => "custom", "Your own file",
});

/// Every window setting, with [`Default`] as the reset.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "each flag is its own setting")]
pub struct WindowConfig {
   /// Windows draws the titlebar and its buttons, and Discord's strip hides.
   pub native_titlebar: bool,
   pub glass:           Glass,
   /// The colour the glass is tinted with.
   pub tint:            Color,
   /// How strongly the tint covers the blur, 0 to 100 percent.
   pub strength:        u8,
   /// How much of their own colour panels keep over the glass, 0 to
   /// [`MAX_SHADE`] percent. The window's main surface stays clear at every
   /// value, so the titlebar joins it; zero makes the panels one sheet too.
   pub shade:           u8,
   pub unfocused:       Unfocused,
   /// Keeps the glass on battery saver, which otherwise turns it solid.
   pub battery_glass:   bool,
   pub corners:         Corners,
   pub icon:            Icon,
   /// The `.ico` or `.png` for [`Icon::Custom`].
   pub icon_path:       String,
   /// The tray icon follows the app icon.
   pub tray_icon:       bool,
   /// The Start menu, desktop and pinned taskbar shortcuts follow it too.
   pub shortcuts:       bool,
   /// Lets the window shrink below Discord's own minimum size.
   pub no_min_size:     bool,
}

/// The most panel shade the setting allows, past which glass reads flat.
pub const MAX_SHADE: u8 = 65;

/// Catppuccin Mocha's base, the house glass tint. The same colour as the
/// theme's main surface, so the tinted titlebar meets it without a step.
const MOCHA: Color = Color::rgb(0x1e, 0x1e, 0x2e);

impl Default for WindowConfig {
   fn default() -> Self {
      Self {
         native_titlebar: true,
         glass:           Glass::Frosted,
         tint:            MOCHA,
         // Measured on a live window against the caption: a heavier tint
         // reads darker than the titlebar, a lighter one lighter.
         strength:        25,
         shade:           50,
         unfocused:       Unfocused::Keep,
         battery_glass:   false,
         corners:         Corners::Round,
         icon:            Icon::Mocha,
         icon_path:       String::new(),
         tray_icon:       true,
         shortcuts:       true,
         no_min_size:     false,
      }
   }
}

fn flag(raw: &str) -> Option<bool> {
   match raw.trim() {
      "true" => Some(true),
      "false" => Some(false),
      _ => None,
   }
}

fn percent(raw: &str, max: u8) -> Option<u8> {
   raw.trim().parse::<u8>().ok().filter(|&value| value <= max)
}

/// `#rrggbb`, dropping alpha, which [`WindowConfig::strength`] sets instead.
pub fn hex(color: Color) -> String {
   format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

impl WindowConfig {
   /// Reads `text`, keeping the default for every key it lacks or can't read.
   #[must_use]
   pub fn parse(text: &str) -> Self {
      let mut config = Self::default();
      for line in text.lines() {
         let Some((key, raw)) = line.split_once('=') else {
            continue;
         };
         let _ = match key.trim() {
            "native_titlebar" => flag(raw).map(|v| config.native_titlebar = v),
            "glass" => Glass::parse(raw).map(|v| config.glass = v),
            "tint" => parse_css_color(raw.trim()).map(|v| config.tint = v.with_alpha(u8::MAX)),
            "strength" => percent(raw, 100).map(|v| config.strength = v),
            "shade" => percent(raw, MAX_SHADE).map(|v| config.shade = v),
            "unfocused" => Unfocused::parse(raw).map(|v| config.unfocused = v),
            "battery_glass" => flag(raw).map(|v| config.battery_glass = v),
            "corners" => Corners::parse(raw).map(|v| config.corners = v),
            "icon" => Icon::parse(raw).map(|v| config.icon = v),
            "icon_path" => {
               raw.trim().clone_into(&mut config.icon_path);
               Some(())
            },
            "tray_icon" => flag(raw).map(|v| config.tray_icon = v),
            "shortcuts" => flag(raw).map(|v| config.shortcuts = v),
            "no_min_size" => flag(raw).map(|v| config.no_min_size = v),
            _ => None,
         };
      }
      config
   }

   #[must_use]
   pub fn render(&self) -> String {
      format!(
         "native_titlebar={}\nglass={}\ntint={}\nstrength={}\nshade={}\nunfocused={}\n\
          battery_glass={}\ncorners={}\nicon={}\nicon_path={}\ntray_icon={}\nshortcuts={}\n\
          no_min_size={}\n",
         self.native_titlebar,
         self.glass.name(),
         hex(self.tint),
         self.strength,
         self.shade,
         self.unfocused.name(),
         self.battery_glass,
         self.corners.name(),
         self.icon.name(),
         self.icon_path.replace(['\r', '\n'], ""),
         self.tray_icon,
         self.shortcuts,
         self.no_min_size,
      )
   }

   /// The tint as Windows' accent policy takes it.
   #[must_use]
   pub fn accent_tint(&self) -> u32 {
      phoenix_themes::glass::accent_tint(self.tint, self.strength)
   }

   /// The alpha panels keep over the glass.
   #[must_use]
   pub fn shade_alpha(&self) -> u8 {
      u8::try_from(u32::from(self.shade.min(MAX_SHADE)) * 255 / 100).unwrap_or(u8::MAX)
   }
}

/// The settings as last read or written.
static CURRENT: Mutex<Option<WindowConfig>> = Mutex::new(None);

/// Keeps saves in order across save threads.
static SAVE: Mutex<()> = Mutex::new(());

fn path() -> Option<PathBuf> {
   phoenix_runtime::state().map(|state| state.home.join("window.conf"))
}

fn load_from_disk() -> WindowConfig {
   path().map_or_else(WindowConfig::default, |path| match std::fs::read_to_string(&path) {
      Ok(text) => WindowConfig::parse(&text),
      Err(err) => {
         if err.kind() != std::io::ErrorKind::NotFound {
            log::warn!("window.conf could not be read, using defaults: {err}");
         }
         WindowConfig::default()
      },
   })
}

/// The saved settings, or the defaults when there are none yet.
pub fn load() -> WindowConfig {
   CURRENT
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .get_or_insert_with(load_from_disk)
      .clone()
}

/// Changes the settings, applies them to the open windows and saves them,
/// off the calling thread.
pub fn update(change: impl FnOnce(&mut WindowConfig)) {
   let config = {
      let mut current = CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
      let config = current.get_or_insert_with(load_from_disk);
      change(config);
      let config = config.clone();
      drop(current);
      config
   };
   apply(&config);
   let spawned = std::thread::Builder::new()
      .name("sunbird-window-save".to_owned())
      .spawn(save);
   if let Err(err) = spawned {
      log::warn!("window.conf: {err}");
   }
}

/// Puts every window setting back to its default.
pub fn reset() {
   update(|config| *config = WindowConfig::default());
}

fn save() {
   let _writing = SAVE.lock().unwrap_or_else(PoisonError::into_inner);
   let Some(path) = path() else {
      return;
   };
   let text = load().render();
   let tmp = path.with_extension("conf.tmp");
   let written = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &path));
   if let Err(err) = written {
      log::warn!("window.conf: {}: {err}", path.display());
      phoenix_ui_desktop::toast(&format!("Could not save the window settings: {err}"));
   }
}

fn apply(config: &WindowConfig) {
   #[cfg(windows)]
   windows::apply(config);
   #[cfg(not(windows))]
   let _ = config;
}

/// Hooks Discord's titlebar strip and tray icon, from `prepare`.
#[cfg(windows)]
pub fn install(image: &phoenix_hook::image::Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   windows::install(image, ix);
}

/// The alpha `mana_theme` gives panels over the glass while it shows, or
/// `None` while the window is solid.
pub fn glass_shade() -> Option<u8> {
   #[cfg(windows)]
   return windows::glass_shade();
   #[cfg(not(windows))]
   None
}

/// What is hooked and dressed, in a line for the settings page.
pub fn status() -> String {
   #[cfg(windows)]
   return windows::status();
   #[cfg(not(windows))]
   String::from("Windows only")
}

/// Starts the window tweaks once the runtime is up.
pub fn start() {
   #[cfg(windows)]
   windows::start(&load());
}

#[cfg(test)]
mod tests {
   use super::{
      Choice,
      Corners,
      Glass,
      Icon,
      MAX_SHADE,
      Unfocused,
      WindowConfig,
   };

   #[test]
   fn missing_file_means_defaults() {
      assert_eq!(WindowConfig::parse(""), WindowConfig::default());
   }

   #[test]
   fn round_trips_every_setting() {
      let config = WindowConfig {
         native_titlebar: false,
         glass:           Glass::Clear,
         tint:            phoenix_themes::Color::rgb(0x1e, 0x1e, 0x2e),
         strength:        38,
         shade:           40,
         unfocused:       Unfocused::Solid,
         battery_glass:   true,
         corners:         Corners::Square,
         icon:            Icon::Custom,
         icon_path:       r"C:\Users\me\Pictures\my icon.ico".to_owned(),
         tray_icon:       false,
         shortcuts:       false,
         no_min_size:     true,
      };
      assert_eq!(WindowConfig::parse(&config.render()), config);
   }

   #[test]
   fn skips_junk_and_out_of_range_values() {
      let config = WindowConfig::parse(
         "glass=sparkly\nstrength=101\nshade=90\ntint=nope\nnative_titlebar=maybe\nicon=green\n\
          no equals sign\n",
      );
      let defaults = WindowConfig::default();
      assert_eq!(config.glass, defaults.glass);
      assert_eq!(config.strength, defaults.strength);
      assert_eq!(config.shade, defaults.shade);
      assert_eq!(config.tint, defaults.tint);
      assert_eq!(config.native_titlebar, defaults.native_titlebar);
      assert_eq!(config.icon, Icon::Green);
   }

   #[test]
   fn tint_drops_alpha_and_packs_for_windows() {
      let config = WindowConfig::parse("tint=#11111b80\nstrength=55\n");
      assert_eq!(config.tint.a, u8::MAX);
      assert_eq!(config.accent_tint(), 0x8c1b_1111);
   }

   #[test]
   fn shade_alpha_follows_percent() {
      let mut config = WindowConfig::default();
      assert_eq!(config.shade_alpha(), 0);
      config.shade = MAX_SHADE;
      assert_eq!(config.shade_alpha(), 165);
   }

   #[test]
   fn path_line_breaks_never_reach_the_file() {
      let config = WindowConfig {
         icon_path: "a\nglass=off".to_owned(),
         ..WindowConfig::default()
      };
      assert_eq!(WindowConfig::parse(&config.render()).glass, Glass::Frosted);
   }

   #[test]
   fn choices_parse_their_names() {
      for glass in Glass::ALL {
         assert_eq!(Glass::parse(glass.name()), Some(*glass));
      }
      assert_eq!(Corners::parse(" small "), Some(Corners::Small));
      assert_eq!(Icon::parse("Mocha"), None);
   }
}
