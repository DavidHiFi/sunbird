use std::cell::RefCell;

use sunbird::plugin::{
   log::{
      Level,
      write,
   },
   tweaks::{
      Held,
      take,
   },
};
use sunbird_sdk::Tweak;

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

struct VolumeBooster;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [],
   description: "Lets the User Volume slider go to 400% (Desktop)",
   version: "0.1.0",
   author: "bilgi42",
)]
impl Plugin for VolumeBooster {
   async fn init() -> Result<(), String> {
      match take(Tweak::VolumeBoost.name()) {
         Ok(held) => HELD.set(Some(held)),
         Err(err) => {
            write(
               Level::Warn,
               &format!("User Volume stays at 200% here: {}", err.name()),
            )
         },
      }
      Ok(())
   }
}
