use std::cell::RefCell;

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   gateway::{
      Filter,
      Payload,
      Subscription,
      online_friends,
      subscribe,
   },
   host::{
      defer,
      sleep,
   },
   log::{
      Level,
      write,
   },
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
   },
};
use sunbird_sdk::{
   Event as Gateway,
   Slot,
};

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Button,
   Presence,
}

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum Mode {
   #[choice(value = "friends", label = "Online friends")]
   Friends,
   #[choice(value = "servers", label = "Servers")]
   Servers,
   #[choice(value = "both", label = "Online friends and servers")]
   Both,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(key = "mode", title = "Show in server list", default = Mode::Friends)]
   mode: Mode,
}

/// Equicord's `FriendsIcon` and `ServerIcon`, drawn beside each count.
const FRIENDS_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="currentColor" d="M13 10a4 4 0 1 0 0-8 4 4 0 0 0 0 8Z"/><path fill="currentColor" d="M3 5v-.75C3 3.56 3.56 3 4.25 3s1.24.56 1.33 1.25C6.12 8.65 9.46 12 13 12h1a8 8 0 0 1 8 8 2 2 0 0 1-2 2 .21.21 0 0 1-.2-.15 7.65 7.65 0 0 0-1.32-2.3c-.15-.2-.42-.06-.39.17l.25 2c.02.15-.1.28-.25.28H9a2 2 0 0 1-2-2v-2.22c0-1.57-.67-3.05-1.53-4.37A15.85 15.85 0 0 1 3 5Z"/></svg>"#;
const SERVER_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="currentColor" d="M10.55 4.4c.13-.24.1-.54-.12-.71L8.6 2.24a1 1 0 0 0-1.24 0l-4 3.15a1 1 0 0 0-.38.79v4.03c0 .43.5.66.82.39l2.28-1.9a3 3 0 0 1 3.84 0c.03.02.08 0 .08-.04V6.42a4 4 0 0 1 .55-2.02ZM7.36 10.23a1 1 0 0 1 1.28 0l1.18.99 2.98 2.48 1.84 1.53a1 1 0 0 1-.67 1.77.1.1 0 0 0-.1.09l-.23 3.06a2 2 0 0 1-2 1.85H4.36a2 2 0 0 1-2-1.85l-.24-3.16a1 1 0 0 1-.76-1.76l6-5Z"/><path fill="currentColor" d="M12 10.2c0 .14.07.28.18.38l3.74 3.12a3 3 0 0 1 .03 4.58.55.55 0 0 0-.2.37l-.12 1.65a4 4 0 0 1-.17.9c-.12.38.13.8.52.8H20a2 2 0 0 0 2-2V3.61a1.5 1.5 0 0 0-2-1.41l-6.66 2.33A2 2 0 0 0 12 6.42"/></svg>"#;

/// One count: its icon beside the number, or nothing while the mode hides it.
struct Indicator {
   icon: &'static str,
   node: Node,
   _mounted: Mounted,
}

thread_local! {
   /// The friends count, then the servers count, top to bottom.
   static INDICATORS: RefCell<Vec<Indicator>> = const { RefCell::new(Vec::new()) };
   static HOOK: RefCell<Option<Subscription>> = const { RefCell::new(None) };
}

/// A blank button with no icon is not drawn, which hides a count.
fn button(count: Option<Option<usize>>, icon: &str) -> Component {
   let (label, icon) = match count {
      Some(count) => (
         count.map_or_else(|| "?".to_owned(), |n| n.to_string()),
         Some(Icon::Svg(icon.to_owned())),
      ),
      None => (String::new(), None),
   };
   Component::Button(Button {
      label,
      icon,
      style: ButtonStyle::Secondary,
      active: false,
      disabled: false,
   })
}

const SERVERS: &str = "SELECT count(*) FROM guilds";

async fn rows(query: &str) -> Option<Vec<Vec<Cell>>> {
   sql(query.to_owned(), Vec::new())
      .await
      .inspect_err(|err| write(Level::Warn, &format!("server-list-indicators: {err}")))
      .ok()
      .map(|rows| rows.rows)
}

async fn count_servers() -> Option<usize> {
   match rows(SERVERS).await?.first()?.first()? {
      Cell::Integer(count) => usize::try_from(*count).ok(),
      _ => None,
   }
}

async fn refresh() {
   let (friends, servers) = match Options::load().mode {
      Mode::Friends => (true, false),
      Mode::Servers => (false, true),
      Mode::Both => (true, true),
   };
   let friends = if friends {
      Some(online_friends().and_then(|n| usize::try_from(n).ok()))
   } else {
      None
   };
   let servers = if servers {
      Some(count_servers().await)
   } else {
      None
   };
   INDICATORS.with_borrow(|indicators| {
      for (indicator, count) in indicators.iter().zip([friends, servers]) {
         if let Err(err) = indicator.node.update(&button(count, indicator.icon)) {
            write(Level::Warn, &format!("server-list-indicators: {err}"));
         }
      }
   });
}

struct ServerListIndicators;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [gateway],
   settings: Options,
   description: "Shows online friend and server counts under Home in the desktop server list",
   version: "1.1.0",
   author: "hadros, port of Vencord's ServerListIndicators by Rini",
   tags: Hook,
)]
impl Plugin for ServerListIndicators {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      HOOK.set(subscribe(Hook::Presence.into(), Gateway::PresenceUpdate.name(), all).ok());
      defer(0, 0);
      for icon in [FRIENDS_ICON, SERVER_ICON] {
         let node = Node::create(Hook::Button.into(), &button(None, icon))?;
         match mount(Slot::ServerList.name(), &node) {
            Ok(mounted) => INDICATORS.with_borrow_mut(|indicators| {
               indicators.push(Indicator {
                  icon,
                  node,
                  _mounted: mounted,
               });
            }),
            Err(err) => {
               write(
                  Level::Info,
                  &format!(
                     "server-list-indicators: no server list button: {}",
                     err.name()
                  ),
               );
               return Ok(());
            },
         }
      }
      Ok(())
   }

   async fn deferred(_tag: Hook, _id: u64) {
      loop {
         refresh().await;
         sleep(30_000).await;
      }
   }

   async fn gateway_event(_tag: Hook, payload: &Payload) {
      // A friend's presence comes without a server, a member's with one.
      if payload.guild().is_none() {
         refresh().await;
      }
   }

   async fn ui_event(_tag: Hook, event: Event, _place: Place) {
      if matches!(event, Event::Press) {
         refresh().await;
      }
   }

   async fn setting_changed(_key: OptionsKey, _options: Options) {
      refresh().await;
   }
}
