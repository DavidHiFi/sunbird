//! The General and Updater tabs: Sunbird's own switches and its update state.

use std::sync::{
   Arc,
   OnceLock,
};

use phoenix_runtime::update::{
   self,
   Channel,
};

use super::{
   Action,
   BtnSize,
   BtnVariant,
   Builder,
   ChannelStep,
   RawDiv,
   RELEASE,
   W_FULL,
};
#[cfg(any(windows, target_os = "linux"))]
use std::sync::PoisonError;
#[cfg(any(windows, target_os = "linux"))]
use super::{
   DiscordStep,
   SELECT_FN_VTBL,
   UI_STATE,
   fraction,
   native_select,
   register_action,
};

/// HaloCord's Discord server.
pub(super) const SERVER_INVITE: &str = "https://discord.gg/cfwuEE33aJ";

pub(super) fn render_tab(b: &Builder, mut root: RawDiv) -> RawDiv {
   root = heading(b, root, "QuickCSS");
   root = b.push_div(
      root,
      super::themes::quick_css_card(b, crate::mana_theme::is_supported()),
   );
   root = heading(b, root, "Developer");
   root = b.push_div(root, developer_card(b));
   root = heading(b, root, "Startup");
   root = b.push_div(root, startup_card(b));
   root = heading(b, root, "Plugins");
   root = b.push_div(root, native_card(b));
   #[cfg(windows)]
   {
      root = heading(b, root, "Window");
      root = b.push_div(root, super::window_card::card(b));
   }
   root = heading(b, root, "Support");
   root = b.push_div(root, server_card(b));
   root
}

/// The HaloCord server's icon on Discord's CDN, sized for the support card.
const SERVER_ICON: &str =
   "https://cdn.discordapp.com/icons/1508424848995647579/43d0bad020d6fdac9e8d201408231653.png?size=96";

/// HaloCord's server, for help, bug reports and new releases, behind its icon.
fn server_card(b: &Builder) -> RawDiv {
   const ICON_PX: f32 = 40.0;
   let card = b.card(12.0, 16.0, 8.0, 0.20);
   let mut row = b.h_row(14.0, false);
   if let Some(mut icon) = super::image_any(SERVER_ICON, ICON_PX, ICON_PX, ICON_PX / 2.0) {
      b.push_any(&mut row, &mut icon);
   }
   let mut join = b.action_row(
      "halocord-join-server",
      "HaloCord Server",
      "Get help, report bugs and follow new releases",
      "Join Server",
      BtnVariant::Secondary,
      BtnSize::Medium,
      Action::JoinServer,
   );
   b.style_div(&mut join, |s| s.length(s.at.size[0], W_FULL));
   b.style_div(&mut row, |s| s.length(s.at.size[0], W_FULL));
   b.push_div(card, b.push_div(row, join))
}

/// A muted heading above a card, so a long tab reads as groups.
fn heading(b: &Builder, mut root: RawDiv, title: &str) -> RawDiv {
   if let Some(label) = b.text_line_weighted(title, b.theme.muted, 13.0, Some(600.0)) {
      root = b.push_div(root, label);
   }
   root
}

/// Discord's staff switches, Sunbird's developer mode, and the runtime
/// controls.
fn developer_card(b: &Builder) -> RawDiv {
   let mut dev_card = b.card(12.0, 16.0, 8.0, 0.20);
   dev_card = b.push_div(
      dev_card,
      b.switch_row(
         "sunbird-staff-unlock",
         "Staff Unlock",
         Some("Unlock Discord staff-only settings, experiments, and internal developer menus."),
         phoenix_runtime::staff_enabled(),
         Action::ToggleStaff,
      ),
   );
   dev_card = b.push_div(dev_card, b.divider());
   dev_card = b.push_div(
      dev_card,
      b.switch_row(
         "sunbird-developer-mode",
         "Developer Mode",
         Some(
            "Unlock unsupported options such as installing any Windows Discord build from \
             manifests. You will not receive support while this is enabled.",
         ),
         crate::config::load().developer_mode,
         Action::ToggleDeveloperMode,
      ),
   );
   dev_card = b.push_div(dev_card, b.divider());
   dev_card = b.push_div(
      dev_card,
      b.action_row(
         "sunbird-open-devtools",
         "Runtime Console & DevTools",
         &format!(
            "Evaluate JavaScript in QuickJS and view live runtime logs ({}).",
            phoenix_ui_desktop::DEVTOOLS_SHORTCUT
         ),
         "Open DevTools",
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::OpenDevTools,
      ),
   );
   dev_card = b.push_div(dev_card, b.divider());
   dev_card = b.push_div(
      dev_card,
      b.switch_row(
         "sunbird-debug-shell",
         "Debug shell at launch",
         Some(
            "Start the local debug shell when Discord starts, without opening DevTools. Only \
             tools that can read its token file reach it. Takes effect on the next start.",
         ),
         crate::config::load().debug_shell,
         Action::SetStartupSetting(|config, on| config.debug_shell = on),
      ),
   );
   dev_card = b.push_div(dev_card, b.divider());
   let (desc, button, action) = if crate::safe_mode::reason().is_some() {
      (
         "Plugins are off for this start. Restart to load them again.",
         "Restart Normally",
         Action::RestartSunbird,
      )
   } else {
      (
         "Restart Discord with every plugin off for one start, to find one that crashes or \
          freezes it. Your plugin choices are kept.",
         "Restart Without Plugins",
         Action::RestartWithoutPlugins,
      )
   };
   dev_card = b.push_div(
      dev_card,
      b.action_row(
         "sunbird-safe-mode",
         "Safe Mode",
         desc,
         button,
         BtnVariant::Secondary,
         BtnSize::Medium,
         action,
      ),
   );
   dev_card
}

/// Whether plugins' native code loads without asking, with its warning and
/// reset.
fn native_card(b: &Builder) -> RawDiv {
   let mut card = b.card(12.0, 16.0, 8.0, 0.20);
   card = b.push_div(
      card,
      b.switch_row(
         "sunbird-native-auto-allow",
         "Always allow native code from plugins",
         Some(
            "Plugins that ask to run native code load without asking. Warning: native code can do \
             anything Discord can, so only install plugins you trust.",
         ),
         crate::config::load().native_auto_allow,
         Action::SetStartupSetting(|config, on| config.native_auto_allow = on),
      ),
   );
   card = b.push_div(card, b.divider());
   b.push_div(
      card,
      b.action_row(
         "sunbird-native-auto-allow-reset",
         "Reset",
         "Puts this back to its default: off, so HaloCord asks first.",
         "Reset",
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::ResetNativeAutoAllow,
      ),
   )
}

/// How the launcher starts Sunbird (`launcher.conf`), and what failed to hook.
fn startup_card(b: &Builder) -> RawDiv {
   let config = crate::config::load();
   let mut start_card = b.card(12.0, 16.0, 8.0, 0.20);
   start_card = b.push_div(
      start_card,
      b.switch_row(
         "sunbird-auto-start",
         "Start HaloCord on login",
         Some("Open Discord with HaloCord when you sign in to your computer."),
         config.auto_start,
         Action::SetStartupSetting(|config, on| config.auto_start = on),
      ),
   );
   #[cfg(windows)]
   {
      start_card = b.push_div(start_card, b.divider());
      start_card = b.push_div(
         start_card,
         b.switch_row(
            "sunbird-start-minimized",
            "Start minimized on login",
            Some("Open Discord in the system tray when HaloCord starts at Windows sign-in."),
            config.start_minimized,
            Action::SetStartupSetting(|config, on| config.start_minimized = on),
         ),
      );
   }
   start_card = b.push_div(start_card, b.divider());
   start_card = b.push_div(
      start_card,
      b.switch_row(
         "sunbird-hide-build-expiry",
         "Hide build expiry notice",
         Some(
            "Hide Discord's \"This build expires\" bar and keep this build working after that \
             date. Takes effect next time Discord starts.",
         ),
         config.patch_build_expiry,
         Action::SetStartupSetting(|config, on| config.patch_build_expiry = on),
      ),
   );
   let failed = crate::health::snapshot().feature_failures();
   if !failed.is_empty() {
      let names = failed
         .iter()
         .map(|patch| patch.name)
         .collect::<Vec<_>>()
         .join(", ");
      start_card = b.push_div(start_card, b.divider());
      start_card = b.push_div(
         start_card,
         b.text_block(
            "Patch Health",
            &format!(
               "Some features did not hook on this Discord build and are off: {names}. The rest \
                of HaloCord works."
            ),
         ),
      );
   }
   start_card
}

/// HaloCord's own updates and their switches, then Discord's own update on
/// Windows and Linux.
pub(super) fn updater_card(b: &Builder) -> RawDiv {
   #[cfg(windows)]
   let (desc, button, variant, action) = halocord_state();
   #[cfg(not(windows))]
   let (desc, button, variant, action) = update_state();
   let mut card = b.card(10.0, 16.0, 8.0, 0.20);
   card = b.push_div(
      card,
      b.action_row(
         "sunbird-updates",
         "HaloCord Updates",
         &desc,
         button,
         variant,
         BtnSize::Medium,
         action,
      ),
   );
   #[cfg(windows)]
   {
      card = halocord_rows(b, card);
   }
   card = b.push_div(b.push_div(card, b.divider()), channel_row(b));
   #[cfg(any(windows, target_os = "linux"))]
   {
      // A switch to prerelease shows its download under the switch.
      if !matches!(crate::channel_gate::gate(), crate::channel_gate::Gate::Staging(_)) {
         card = b.push_div(b.push_div(card, b.divider()), discord_row(b));
      }
      card = b.push_div(
         b.push_div(card, b.divider()),
         b.switch_row(
            "sunbird-auto-update-discord",
            "Update Discord automatically",
            Some(
               "Download new Discord builds once HaloCord is checked against them. They \
                install next time Discord starts.",
            ),
            crate::config::load().auto_update_discord,
            Action::SetStartupSetting(|config, on| config.auto_update_discord = on),
         ),
      );
      if crate::config::load().developer_mode {
         card = b.push_div(
            b.push_div(card, b.divider()),
            b.switch_row(
               "sunbird-hold-discord-pin",
               "Keep Discord on HaloCord's build",
               Some(
                  "Don't install a Discord build newer than the one HaloCord is checked against. \
                   Newer builds can break HaloCord's patches until it supports them.",
               ),
               crate::config::load().hold_discord_at_pin,
               Action::SetStartupSetting(|config, on| config.hold_discord_at_pin = on),
            ),
         );
         card = b.push_div(b.push_div(card, b.divider()), discord_manifest_row(b));
      }
   }
   #[cfg(target_os = "macos")]
   if let Some(row) = discord_info_row(b) {
      card = b.push_div(b.push_div(card, b.divider()), row);
   }
   card
}

/// What a HaloCord update button does.
#[cfg(windows)]
#[derive(Clone, Copy)]
pub(super) enum HaloCordStep {
   Check,
   Install,
   Restart,
   RollBack,
   Reset,
}

#[cfg(windows)]
pub(super) fn run_halocord_step(step: HaloCordStep) {
   use crate::halocord_update as updates;
   match step {
      HaloCordStep::Check => {
         std::thread::spawn(|| updates::check(true));
      },
      HaloCordStep::Install => updates::install_available(),
      HaloCordStep::Restart => updates::restart_now(),
      HaloCordStep::RollBack => updates::roll_back(),
      HaloCordStep::Reset => {
         std::thread::spawn(|| {
            crate::config::reset_updates();
            updates::unhold();
            phoenix_ui_desktop::toast("Update settings are back to their defaults.");
            crate::settings::refresh();
         });
      },
   }
}

/// The automatic install and restart switches, the rollback and the reset.
#[cfg(windows)]
fn halocord_rows(b: &Builder, mut card: RawDiv) -> RawDiv {
   let config = crate::config::load();
   card = b.push_div(
      b.push_div(card, b.divider()),
      b.switch_row(
         "halocord-auto-install",
         "Install updates automatically",
         Some("Download, check and install new HaloCord builds in the background."),
         config.auto_install,
         Action::SetUpdateSetting(|config, on| config.auto_install = on),
      ),
   );
   card = b.push_div(
      b.push_div(card, b.divider()),
      b.switch_row(
         "halocord-auto-restart",
         "Restart automatically",
         Some(
            "Restart Discord to finish an update once you're not in a call or streaming. A \
             notice shows first.",
         ),
         config.auto_restart,
         Action::SetUpdateSetting(|config, on| config.auto_restart = on),
      ),
   );
   if crate::halocord_update::can_roll_back() {
      card = b.push_div(
         b.push_div(card, b.divider()),
         b.action_row(
            "halocord-roll-back",
            "Roll Back",
            "Go back to the HaloCord build the last update replaced. Discord restarts, and that \
             update won't install again by itself.",
            "Roll Back",
            BtnVariant::Secondary,
            BtnSize::Medium,
            Action::HaloCordUpdate(HaloCordStep::RollBack),
         ),
      );
   }
   b.push_div(
      b.push_div(card, b.divider()),
      b.action_row(
         "halocord-update-reset",
         "Reset Update Settings",
         "Turn both switches back on.",
         "Reset",
         BtnVariant::Secondary,
         BtnSize::Medium,
         Action::HaloCordUpdate(HaloCordStep::Reset),
      ),
   )
}

/// The HaloCord Updates row: what the updater is doing, and its button.
#[cfg(windows)]
fn halocord_state() -> (String, &'static str, BtnVariant, Action) {
   use crate::halocord_update::{
      self as updates,
      State,
   };
   let step = Action::HaloCordUpdate;
   let built = updates::describe(updates::BUILD);
   match updates::state() {
      State::Checking => (
         "Checking for updates...".to_owned(),
         "Working...",
         BtnVariant::Secondary,
         step(HaloCordStep::Check),
      ),
      State::Downloading(build) => (
         format!(
            "Downloading and checking the build from {}...",
            updates::describe(&build)
         ),
         "Working...",
         BtnVariant::Secondary,
         step(HaloCordStep::Check),
      ),
      State::Installed(build) => {
         let when = if updates::waiting_for_call() {
            "Discord restarts once your call or stream ends."
         } else if updates::held() || !crate::config::load().auto_restart {
            "Restart Discord to finish."
         } else {
            "Discord restarts in a moment."
         };
         (
            format!(
               "The build from {} is installed. {when}",
               updates::describe(&build)
            ),
            "Restart Now",
            BtnVariant::Primary,
            step(HaloCordStep::Restart),
         )
      },
      State::Available(feed) => (
         format!(
            "The build from {} is available. You're on the build from {built}.",
            updates::describe(&feed.build)
         ),
         "Install Update",
         BtnVariant::Primary,
         step(HaloCordStep::Install),
      ),
      State::RolledBack => (
         "Rolled back. Discord is restarting.".to_owned(),
         "Restart Now",
         BtnVariant::Primary,
         step(HaloCordStep::Restart),
      ),
      State::Failed(why) => (why, "Try Again", BtnVariant::Secondary, step(HaloCordStep::Check)),
      State::Current => (
         format!("HaloCord {RELEASE} is up to date (build from {built})."),
         "Check for Updates",
         BtnVariant::Secondary,
         step(HaloCordStep::Check),
      ),
      State::Unchecked => (
         format!("HaloCord {RELEASE}, build from {built}. Updates are checked in the background."),
         "Check for Updates",
         BtnVariant::Secondary,
         step(HaloCordStep::Check),
      ),
   }
}

/// The Stable/Prerelease switch. The launcher fetches the chosen channel's
/// loader when it next starts Discord, and this run keeps the channel it
/// started with until then, so a switch shows a restart. A switch to
/// prerelease waits for the Discord build prerelease needs
/// (`channel_gate`), and the switch stays off meanwhile.
fn channel_row(b: &Builder) -> RawDiv {
   use crate::channel_gate::Gate;

   let chosen = crate::config::load().channel;
   let active = update::channel();
   let gate = crate::channel_gate::gate();
   let desc = match (&gate, chosen, active) {
      (Gate::Checking, ..) => "Checking which Discord build Prerelease needs...".to_owned(),
      (_, Channel::Stable, Channel::Stable) => {
         "Get HaloCord builds from the prerelease branch before they reach a release. They can \
          break: if one won't start, run HaloCord's installer or launcher with --channel stable."
            .to_owned()
      },
      (_, Channel::Prerelease, Channel::Prerelease) => {
         format!(
            "On the prerelease channel (build {}). Turn this off to go back to Stable.",
            update::VERSION
         )
      },
      _ => {
         format!(
            "On {} until Discord restarts, then {}.",
            active.label(),
            chosen.label()
         )
      },
   };
   let switch = b.switch_row(
      "sunbird-prerelease",
      "Prerelease Channel",
      Some(&desc),
      chosen == Channel::Prerelease,
      Action::SetPrerelease,
   );
   let mut stack = b.v_stack(8.0);
   stack = b.push_div(stack, switch);
   stack = channel_prompt(b, stack, &gate);
   if chosen == active {
      return stack;
   }
   // A Discord staged for the switch goes in through the launcher's own
   // restart, which a stale launcher wouldn't do.
   #[cfg(any(windows, target_os = "linux"))]
   let restart = if matches!(
      crate::discord_update::state(),
      crate::discord_update::State::Ready(_)
   ) {
      Action::DiscordUpdate(DiscordStep::Restart)
   } else {
      Action::RestartSunbird
   };
   #[cfg(not(any(windows, target_os = "linux")))]
   let restart = Action::RestartSunbird;
   b.push_div(
      stack,
      b.action_row(
         "sunbird-channel-restart",
         "Restart Needed",
         &format!(
            "The launcher fetches HaloCord from {} when it starts Discord again.",
            chosen.label()
         ),
         "Restart Discord",
         BtnVariant::Primary,
         BtnSize::Medium,
         restart,
      ),
   )
}

/// What a switch to prerelease waits on or found, under the switch.
fn channel_prompt(b: &Builder, mut stack: RawDiv, gate: &crate::channel_gate::Gate) -> RawDiv {
   use crate::channel_gate::Gate;

   match gate {
      Gate::Offer(pin) => {
         let (title, body) = crate::channel_gate::offer_text(pin);
         stack = b.push_div(stack, b.text_block(&title, &body));
         let mut buttons = b.h_row(8.0, false);
         buttons = b.push_button(
            buttons,
            "sunbird-channel-download",
            "Download",
            BtnVariant::Primary,
            BtnSize::Medium,
            Action::ChannelStep(ChannelStep::Download),
         );
         buttons = b.push_button(
            buttons,
            "sunbird-channel-cancel",
            "Cancel",
            BtnVariant::Secondary,
            BtnSize::Medium,
            Action::ChannelStep(ChannelStep::Cancel),
         );
         stack = b.push_div(stack, buttons);
      },
      #[cfg(any(windows, target_os = "linux"))]
      Gate::Staging(pin) => {
         let (line, fraction) =
            crate::discord_update::describe(&crate::discord_update::state());
         stack = b.push_div(
            stack,
            b.action_row(
               "sunbird-channel-staging",
               &format!("Downloading Discord {} for Prerelease", pin.version),
               &line,
               "Cancel",
               BtnVariant::Secondary,
               BtnSize::Medium,
               Action::ChannelStep(ChannelStep::Cancel),
            ),
         );
         stack = b.push_div(stack, b.progress_bar(fraction.unwrap_or(0.0)));
      },
      Gate::Refused(why) => {
         stack = b.push_div(stack, b.text_block("Channel not switched", why));
      },
      Gate::Note(note) => {
         stack = b.push_div(stack, b.text_block("Discord", note));
      },
      _ => {},
   }
   stack
}

/// Asks for explicit confirmation before enabling Sunbird Developer Mode.
pub(super) fn confirm_developer_mode() {
   use crate::modal::{
      ModalButton,
      ModalSection,
      PageModalSpec,
   };

   let page_id = Arc::new(OnceLock::<u64>::new());
   let close_id = Arc::clone(&page_id);
   let id = crate::modal::open_page(PageModalSpec {
      title:    "Enable HaloCord Developer Mode?".to_owned(),
      sections: vec![
         ModalSection::Text {
            title: Some("No support while enabled".to_owned()),
            text:  "Developer Mode unlocks unsupported tools such as installing unverified or \
                    older Discord builds from manifests. Builds installed this way can break \
                    HaloCord patches or crash Discord.\n\nYou will not receive support while \
                    Developer Mode is enabled."
               .to_owned(),
         },
         ModalSection::Footer(vec![ModalButton {
            label:    "Enable Developer Mode".to_owned(),
            icon:     None,
            size:     None,
            danger:   true,
            primary:  false,
            on_press: Arc::new(move || {
               if let Some(&id) = close_id.get() {
                  crate::modal::close_page(id);
               }
               crate::config::update(|config| config.developer_mode = true);
               std::thread::spawn(crate::config::save_or_report);
               log::warn!("sunbird developer mode enabled");
               crate::settings::refresh();
            }),
         }]),
      ],
      frames:   Vec::new(),
   });
   let _ = page_id.set(id);
}

#[cfg(any(windows, target_os = "linux"))]
pub(super) fn run_discord_step(step: DiscordStep) {
   use crate::discord_update as discord;
   match step {
      DiscordStep::Check => discord::check(),
      DiscordStep::Download => discord::download(),
      DiscordStep::Cancel => discord::cancel(),
      DiscordStep::Restart => discord::restart(),
      DiscordStep::RefreshManifests => discord::refresh_manifests(),
      DiscordStep::SelectManifest(index) => {
         UI_STATE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .manifest_open = false;
         discord::select_manifest(index);
      },
      DiscordStep::ToggleManifestMenu => {
         let mut ui = UI_STATE.lock().unwrap_or_else(PoisonError::into_inner);
         ui.manifest_open = !ui.manifest_open;
         drop(ui);
         crate::settings::refresh();
      },
      DiscordStep::InstallSelected => discord::install_selected_manifest(),
      DiscordStep::CustomManifest => open_custom_manifest_prompt(),
   }
}

/// Developer-mode inline select and controls to install any Discord
/// build from live manifests or a custom channel/version.
#[cfg(any(windows, target_os = "linux"))]
fn discord_manifest_row(b: &Builder) -> RawDiv {
   use crate::discord_update::{
      self as discord,
      ManifestState,
   };

   let state = discord::manifests();
   if matches!(state, ManifestState::Unchecked) {
      discord::refresh_manifests();
   }
   let busy = discord::busy();
   let mut stack = b.v_stack(10.0);

   match state {
      ManifestState::Unchecked | ManifestState::Loading => {
         b.push_div(
            stack,
            b.action_row(
               "sunbird-discord-manifest-loading",
               "Discord Manifest Builds",
               "Fetching live Discord manifests (canary, development, ptb, stable) and HaloCord's \
                pinned build...",
               "Loading...",
               BtnVariant::Secondary,
               BtnSize::Medium,
               Action::DiscordUpdate(DiscordStep::RefreshManifests),
            ),
         )
      },
      ManifestState::Loaded { catalog, selected } => {
         let desc = "Developer Mode: select any Discord build from live manifests (including \
                     downgrades and channel switches) or enter a custom channel and version.";
         stack = b.push_div(stack, b.text_block("Discord Manifest Builds", desc));
         let actions = discord_manifest_actions(b, !catalog.entries.is_empty(), busy);
         if catalog.entries.is_empty() {
            return b.push_div(stack, actions);
         }
         discord_manifest_picker(b, stack, &catalog.entries, selected, actions)
      },
   }
}

#[cfg(any(windows, target_os = "linux"))]
fn discord_manifest_actions(b: &Builder, has_entries: bool, busy: bool) -> RawDiv {
   let mut actions = b.h_row(8.0, false);
   if has_entries {
      let install_label = if busy { "Working..." } else { "Install" };
      actions = b.push_button(
         actions,
         "sunbird-discord-manifest-install",
         install_label,
         BtnVariant::Primary,
         BtnSize::Medium,
         Action::DiscordUpdate(DiscordStep::InstallSelected),
      );
   }
   actions = b.push_button(
      actions,
      "sunbird-discord-manifest-custom",
      "Custom...",
      BtnVariant::Secondary,
      BtnSize::Medium,
      Action::DiscordUpdate(DiscordStep::CustomManifest),
   );
   b.push_button(
      actions,
      "sunbird-discord-manifest-refresh",
      "Refresh",
      BtnVariant::Secondary,
      BtnSize::Medium,
      Action::DiscordUpdate(DiscordStep::RefreshManifests),
   )
}

#[cfg(any(windows, target_os = "linux"))]
fn discord_manifest_picker(
   b: &Builder,
   mut stack: RawDiv,
   entries: &[crate::discord_update::ManifestEntry],
   selected: usize,
   actions: RawDiv,
) -> RawDiv {
   let chosen = selected.min(entries.len().saturating_sub(1));
   let names: Vec<&str> = entries.iter().map(|entry| entry.label.as_str()).collect();
   let choose = register_action(Action::Choose(
      (0..entries.len())
         .map(|idx| Action::DiscordUpdate(DiscordStep::SelectManifest(idx)))
         .collect(),
   ));

   // The picker gets its own full-width line and the buttons sit under it, so a long
   // build name can never push Refresh past the card's edge.
   if b.sym.div_push_any.is_some()
      && let Some(mut select) = native_select(
         "sunbird-discord-manifest-select",
         &names,
         Some(chosen),
         &raw const SELECT_FN_VTBL,
         choose,
      )
   {
      let mut wrap = b.raw_div();
      b.style_div(&mut wrap, |s| s.length(s.at.size[0], fraction(1.0)));
      if b.push_any(&mut wrap, &mut select) {
         stack = b.push_div(stack, wrap);
         return b.push_div(stack, actions);
      }
   }

   let open = UI_STATE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .manifest_open;
   let labels: Vec<(&str, bool)> = names
      .iter()
      .enumerate()
      .map(|(idx, &label)| (label, idx == chosen))
      .collect();
   let current_label = names.get(chosen).copied().unwrap_or("Select build");
   let (picker, menu) = b.dropdown(current_label, open, &labels, false, |div, at| {
      let action = at.map_or(
         Action::DiscordUpdate(DiscordStep::ToggleManifestMenu),
         |idx| Action::DiscordUpdate(DiscordStep::SelectManifest(idx)),
      );
      b.clickable(div, action)
   });
   stack = b.push_div(stack, picker);
   if let Some(menu) = menu {
      stack = b.push_div(stack, menu);
   }
   b.push_div(stack, actions)
}

#[cfg(any(windows, target_os = "linux"))]
fn open_custom_manifest_prompt() {
   use crate::modal::Prompt;

   if crate::discord_update::busy() {
      phoenix_ui_desktop::toast("A Discord download is already in progress.");
      return;
   }
   let known = crate::discord_update::known_manifests();
   crate::modal::open_prompt(Prompt {
      title:     "Channel & version (e.g. canary 2.0.100809 or development 2.0.1)".to_owned(),
      on_submit: Arc::new(move |text| {
         match crate::discord_update::parse_custom_manifest(&text, &known) {
            Ok(entry) => crate::discord_update::install_manifest(entry),
            Err(err) => phoenix_ui_desktop::toast(&err),
         }
      }),
   });
}

/// Discord's own update: the pinned build, downloaded only on a press, with
/// a bar while it downloads.
#[cfg(any(windows, target_os = "linux"))]
fn discord_row(b: &Builder) -> RawDiv {
   use crate::discord_update::{
      self as discord,
      State,
   };
   let state = discord::state();
   if matches!(state, State::Unchecked) {
      discord::check();
   }
   let (line, fraction) = discord::describe(&state);
   let (label, variant, step) = match state {
      State::Unchecked | State::Checking => {
         ("Checking...", BtnVariant::Secondary, DiscordStep::Check)
      },
      State::Current => ("Check Again", BtnVariant::Secondary, DiscordStep::Check),
      #[cfg(target_os = "linux")]
      State::Unmanaged => ("Check Again", BtnVariant::Secondary, DiscordStep::Check),
      #[cfg(windows)]
      State::ChannelInstall => ("Check Again", BtnVariant::Secondary, DiscordStep::Check),
      State::Available(_) => ("Download", BtnVariant::Primary, DiscordStep::Download),
      State::Downloading { .. } => ("Cancel", BtnVariant::Secondary, DiscordStep::Cancel),
      State::Unpacking(_) => ("Working...", BtnVariant::Secondary, DiscordStep::Check),
      State::Ready(_) => ("Restart Discord", BtnVariant::Primary, DiscordStep::Restart),
      State::Failed(_) => ("Try Again", BtnVariant::Secondary, DiscordStep::Check),
   };
   let row = b.action_row(
      "sunbird-discord-update",
      "Discord",
      &line,
      label,
      variant,
      BtnSize::Medium,
      Action::DiscordUpdate(step),
   );
   let Some(fraction) = fraction else {
      return row;
   };
   let mut stack = b.v_stack(8.0);
   stack = b.push_div(stack, row);
   b.push_div(stack, b.progress_bar(fraction))
}

/// The installed Discord and the builds Sunbird is tested with. Discord's
/// own updater keeps it current on macOS, so there is nothing to download.
#[cfg(target_os = "macos")]
fn discord_info_row(b: &Builder) -> Option<RawDiv> {
   static FETCHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

   let Some(pins) = crate::discord_pins::last() else {
      if !FETCHING.swap(true, std::sync::atomic::Ordering::Relaxed) {
         std::thread::spawn(|| {
            if crate::discord_pins::fetch().is_ok() {
               crate::settings::refresh();
            }
         });
      }
      return None;
   };
   let line = pins.summary(crate::discord_version::installed().as_deref());
   (!line.is_empty()).then(|| b.text_block("Discord", &line))
}

#[cfg(not(windows))]
fn update_state() -> (String, &'static str, BtnVariant, Action) {
   let status = update::status();
   if update::busy() {
      return (
         status.unwrap_or_else(|| "Checking for updates...".to_owned()),
         "Working...",
         BtnVariant::Secondary,
         Action::CheckUpdates,
      );
   }
   if let Some(found) = update::found() {
      if let Some(version) = &found.loader
         && crate::update_is_staged(&found)
      {
         return (
            format!("HaloCord {version} is ready. Restart to apply it."),
            "Restart HaloCord",
            BtnVariant::Primary,
            Action::RestartSunbird,
         );
      }
      if let Some(version) = &found.loader
         && let Some(why) = crate::managed::kept(version)
         && !crate::loader_is_installed(version)
      {
         return (
            status.unwrap_or_else(|| {
               format!(
                  "HaloCord {version} was installed, but the restart did not load it: {}.",
                  why.describe()
               )
            }),
            "Apply Updates",
            BtnVariant::Primary,
            Action::ApplyUpdates,
         );
      }
      if !found.plugins.is_empty() {
         let plugins = found.plugins.join(", ");
         let desc = found.loader.as_ref().map_or_else(
            || {
               development_note().map_or_else(
                  || format!("Plugin updates ready: {plugins}"),
                  |note| format!("Plugin updates ready: {plugins} · {note}"),
               )
            },
            |version| {
               let hint = if crate::loader_is_installed(version) {
                  " (restart to apply)"
               } else if crate::recovery::installs_loader() {
                  ""
               } else {
                  " (restart to update)"
               };
               format!("Plugin updates ready: {plugins} · HaloCord {version} available{hint}")
            },
         );
         return (
            desc,
            "Apply Updates",
            BtnVariant::Primary,
            Action::ApplyUpdates,
         );
      }
      if let Some(version) = found.loader {
         if crate::recovery::installs_loader() {
            return (
               status.unwrap_or_else(|| format!("HaloCord {version} is available.")),
               "Apply Updates",
               BtnVariant::Primary,
               Action::ApplyUpdates,
            );
         }
         return (
            format!("HaloCord {version} is available — restart HaloCord to update."),
            "Check for Updates",
            BtnVariant::Secondary,
            Action::CheckUpdates,
         );
      }
   }
   (
      status.unwrap_or_else(|| {
         development_note().map_or_else(
            || {
               format!(
                  "HaloCord {RELEASE} is up to date (build {}).",
                  update::VERSION
               )
            },
            |note| format!("{note}. HaloCord {RELEASE} (build {}).", update::VERSION),
         )
      }),
      "Check for Updates",
      BtnVariant::Secondary,
      Action::CheckUpdates,
   )
}

/// The update page's line for a development build, which never takes the
/// site's loader.
#[cfg(not(windows))]
fn development_note() -> Option<String> {
   crate::managed::loader().updates().development_note()
}
