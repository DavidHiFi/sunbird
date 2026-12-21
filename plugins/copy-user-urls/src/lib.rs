//! Port of Vencord's CopyUserURLs by castdrian.
//! https://github.com/Vendicated/Vencord/tree/main/src/plugins/copyUserURLs

use std::cell::RefCell;

use sunbird::plugin::{
   entities::Message,
   types::Icon,
   ui::{
      Action,
      Choice,
      MenuAction,
      MenuTarget,
      MessageAction,
      UiError,
      add_menu_action,
      add_message_action,
      copy,
      toast,
   },
};

fn row(label: &str) -> Choice {
   Choice {
      label:  label.to_owned(),
      icon:   Some(Icon::Mana("BrowserLink".to_owned())),
      danger: false,
   }
}

fn author(message: &Message) -> Option<u64> {
   message.author().and_then(|author| author.id())
}

fn copy_url(id: u64) {
   copy(&format!("https://discord.com/users/{id}"));
   toast("URL copied");
}

thread_local! {
   static HELD: RefCell<Vec<Action>> = const { RefCell::new(Vec::new()) };
}

struct CopyUserUrls;

#[sunbird_sdk::plugin(
   grants: [],
   description: "Adds Copy User URL to user and message menus",
   version: "1.0.0",
   author: "castdrian, Zergiv2",
)]
impl Plugin for CopyUserUrls {
   async fn init() -> Result<(), String> {
      let mut held = vec![
         add_message_action(0, &MessageAction {
            row:         row("Copy author URL"),
            priority:    0,
            conditional: true,
            children:    vec![],
         })
         .map_err(|err| err.name())?,
      ];
      let user = MenuAction {
         row:         row("Copy User URL"),
         priority:    0,
         conditional: false,
         children:    vec![],
      };
      match add_menu_action(0, MenuTarget::User, &user) {
         Ok(action) => held.push(action),
         // Phones refuse person menu rows; the message row covers them.
         Err(UiError::NotOnThisPlatform) => {},
         Err(err) => return Err(err.name().into()),
      }
      HELD.set(held);
      Ok(())
   }

   fn action_visible(_tag: u32, message: &Message) -> bool {
      author(message).is_some()
   }

   async fn message_action(_tag: u32, _child: Option<u32>, message: &Message) {
      if let Some(id) = author(message) {
         copy_url(id);
      }
   }

   async fn menu_action(_tag: u32, _child: Option<u32>, _target: MenuTarget, id: u64) {
      copy_url(id);
   }
}
