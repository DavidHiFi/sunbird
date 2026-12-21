use phoenix_runtime::{
   MountSlot,
   Tweak,
};
use plugin_harness::{
   App,
   Change,
   Host,
   scenario,
};

const NO_NITRO: &str =
   "Always super needs Nitro: Discord sends super reactions only from Nitro accounts";

/// What the plugin holds while on. Phones have no super reactions tweak, so
/// there it resends each reaction as a super one instead.
fn held(app: &App) -> Vec<Tweak> {
   if matches!(app.host(), Host::Android | Host::Ios) {
      Vec::new()
   } else {
      vec![Tweak::SuperReactions]
   }
}

scenario!(holds_super_reactions_until_switched_off, |app| {
   assert_eq!(app.tweaks(), held(app));

   app.setting("enabled").switch(false);

   assert_eq!(app.tweaks(), []);
});

scenario!(switches_off_from_the_chat_bar, |app| {
   // Phones have no chat bar button.
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let button = || app.button(MountSlot::ComposerActions);
   assert_eq!(button().label(), "Always super (on)");

   button().press();

   assert_eq!(button().label(), "Always super (off)");
   assert_eq!(app.tweaks(), []);
});

scenario!(holds_super_reactions_again_when_switched_on, |app| {
   app.setting("enabled").switch(false);
   app.setting("enabled").switch(true);

   assert_eq!(app.tweaks(), held(app));
});

scenario!(relabels_the_chat_bar_button_from_settings, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }

   app.setting("enabled").switch(false);

   assert_eq!(
      app.button(MountSlot::ComposerActions).label(),
      "Always super (off)"
   );
});

scenario!(lets_go_of_super_reactions_without_nitro, |app| {
   app.change(Change::SignedIn);

   assert_eq!(app.tweaks(), []);
   assert_eq!(app.toasts(), [NO_NITRO]);
});

scenario!(says_once_that_it_needs_nitro, |app| {
   app.change(Change::SignedIn);
   app.change(Change::SignedIn);
   app.restart();
   app.change(Change::SignedIn);

   assert_eq!(app.toasts(), [NO_NITRO]);
});

scenario!(stays_off_after_a_restart_once_pressed_off, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   app.button(MountSlot::ComposerActions).press();

   app.restart();

   assert_eq!(
      app.button(MountSlot::ComposerActions).label(),
      "Always super (off)"
   );
   assert_eq!(app.tweaks(), []);
});
