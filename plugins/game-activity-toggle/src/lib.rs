use std::cell::{
   Cell as Flag,
   RefCell,
};

use exports::sunbird::plugin::ui_handler;
use sunbird::plugin::{
   discord_write::set_game_activity,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::sleep,
   stores::{
      Cell,
      sql,
   },
   types::{
      Icon,
      Place,
   },
   ui::{
      Button,
      ButtonStyle,
      Component,
      Mounted,
      Node,
      mount,
      toast,
   },
};
use sunbird_sdk::{
   Event,
   Slot,
   USER_SETTINGS,
   UserSettings,
};

// Vencord's gameActivityToggle icon.
const GAMEPAD: &str = "M3.06 20.4q-1.53 0-2.37-1.065T.06 16.74l1.26-9q.27-1.8 1.605-2.97T6.06 3.6h11.88q1.8 0 3.135 1.17t1.605 2.97l1.26 9q.21 1.53-.63 2.595T20.94 20.4q-.63 0-1.17-.225T18.78 19.5l-2.7-2.7H7.92l-2.7 2.7q-.45.45-.99.675t-1.17.225Zm14.94-7.2q.51 0 .855-.345T19.2 12q0-.51-.345-.855T18 10.8q-.51 0-.855.345T16.8 12q0 .51.345 .855T18 13.2Zm-2.4-3.6q.51 0 .855-.345T16.8 8.4q0-.51-.345-.855T15.6 7.2q-.51 0-.855.345T14.4 8.4q0 .51.345 .855T15.6 9.6ZM6.9 13.2h1.8v-2.1h2.1v-1.8h-2.1v-2.1h-1.8v2.1h-2.1v1.8h2.1v2.1Z";
const SLASH: &str = r##"<mask id="gap"><rect fill="#fff" width="24" height="24"/><path d="M23.27 4.73 19.27 .73 -.27 20.27 3.73 24.27Z"/></mask><path d="M22.7 2.7a1 1 0 0 0-1.4-1.4l-20 20a1 1 0 1 0 1.4 1.4Z"/>"##;

/// Discord writes its cache every 2.5 s or so (3.8 s at the 90th
/// percentile), so a read sooner than this after a setting change can still
/// hold the old value.
const CACHE_LAG_MS: u32 = 5000;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Press,
   Refresh,
}

thread_local! {
   /// Whether others see what the account plays, as last read or written.
   static SHOWN: Flag<bool> = const { Flag::new(true) };
   /// True while a setting change is in flight.
   static IN_FLIGHT: Flag<bool> = const { Flag::new(false) };
   /// Monotonic counter bumped on each write, paired with `SETTLING` so
   /// `refresh` ignores stale cache reads until Discord flushes its cache
   /// without blocking an immediate second press.
   static WRITE_SEQ: Flag<u32> = const { Flag::new(0) };
   static SETTLING: Flag<bool> = const { Flag::new(false) };
   static STATE: RefCell<Option<(Node, Mounted, Vec<Subscription>)>> = const { RefCell::new(None) };
}

/// The gamepad, slashed and red (like Vencord's) while activity is hidden.
fn button(shown: bool) -> Component {
   let (label, style, slash, mask) = if shown {
      ("Hide game activity", ButtonStyle::Icon, "", "")
   } else {
      ("Show game activity", ButtonStyle::Danger, SLASH, r#" mask="url(#gap)""#)
   };
   Component::Button(Button {
      label: label.to_owned(),
      icon: Some(Icon::Svg(format!(
         r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">{slash}<path{mask} d="{GAMEPAD}"/></svg>"#
      ))),
      style,
      active: false,
      disabled: false,
   })
}

/// Redraws from the copy of the setting in Discord's cache.
async fn refresh() {
   if IN_FLIGHT.get() || SETTLING.get() {
      return;
   }
   let Ok(rows) = sql(USER_SETTINGS.to_owned(), Vec::new()).await else {
      return;
   };
   let Some(Cell::Blob(proto)) = rows.rows.first().and_then(|row| row.first()) else {
      return;
   };
   // A press may have written while the cache was read.
   if IN_FLIGHT.get() || SETTLING.get() {
      return;
   }
   draw(
      UserSettings::new(proto)
         .shows_current_game()
         .unwrap_or(true),
   );
}

fn draw(shown: bool) {
   SHOWN.set(shown);
   STATE.with_borrow(|state| {
      if let Some((node, ..)) = state {
         let _ = node.update(&button(shown));
      }
   });
}

struct GameActivityToggle;

#[sunbird_sdk::plugin(
   grants: [discord_write, gateway],
   description: "Adds a game activity button next to Mute button (Desktop)",
   version: "1.2.0",
   author: "yeongaori",
   platform: "desktop",
   // The first loader with the set-game-activity WIT function.
   min_sunbird: "2026.12.14.1516",
   tags: Hook,
)]
impl Plugin for GameActivityToggle {
   async fn init() -> Result<(), String> {
      let node = Node::create(Hook::Press.into(), &button(true))?;
      let mounted = mount(Slot::AccountActions.name(), &node)?;
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      // Builds without USER_SETTINGS_PROTO_UPDATE only catch outside changes at READY.
      let hooks = [Event::Ready, Event::UserSettingsProtoUpdate]
         .into_iter()
         .filter_map(|event| subscribe(Hook::Refresh.into(), event.name(), all).ok())
         .collect();
      STATE.set(Some((node, mounted, hooks)));
      refresh().await;
      Ok(())
   }

   async fn gateway_event(_tag: Hook, _payload: &Payload) {
      refresh().await;
   }

   async fn ui_event(_tag: Hook, event: ui_handler::Event, _place: Place) {
      if !matches!(event, ui_handler::Event::Press) || IN_FLIGHT.replace(true) {
         return;
      }
      let prev = SHOWN.get();
      let show = !prev;
      draw(show);
      let written = match set_game_activity(show).await {
         Ok(()) => {
            let seq = WRITE_SEQ.get().wrapping_add(1);
            WRITE_SEQ.set(seq);
            SETTLING.set(true);
            Some(seq)
         },
         Err(err) => {
            draw(prev);
            toast(&format!("Could not change game activity ({err})"));
            None
         },
      };
      IN_FLIGHT.set(false);
      if let Some(seq) = written {
         sleep(CACHE_LAG_MS).await;
         if WRITE_SEQ.get() == seq {
            SETTLING.set(false);
            refresh().await;
         }
      } else if !SETTLING.get() {
         refresh().await;
      }
   }
}
