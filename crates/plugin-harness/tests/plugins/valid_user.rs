use phoenix_runtime::Tweak;
use plugin_harness::{
   Api,
   App,
   Event,
   Message,
   Read,
   Received,
   scenario,
};
use serde::{
   Deserialize,
   Serialize,
};

const WRITER: u64 = 100_000_000_000_000_001;
const STRANGER: u64 = 100_000_000_000_000_002;

/// A profile Discord's client opened, as far as its user goes.
#[derive(Deserialize, Serialize)]
struct Opened {
   user: Stranger,
}

#[derive(Deserialize, Serialize)]
struct Stranger {
   id:       String,
   username: String,
}

fn mentioning(app: &App, message: u64, users: &[u64]) -> Received {
   let content = users
      .iter()
      .map(|user| format!("<@{user}>"))
      .collect::<Vec<String>>()
      .join(" ");
   app.receive(
      Event::MessageCreate,
      &Message::new(message).saying(&content),
   )
   .expect("Discord takes the message")
}

scenario!(names_someone_who_wrote_earlier, |app| {
   let earlier = Message::new(900).by(WRITER).saying("hi");
   app.receive(Event::MessageCreate, &earlier)
      .expect("Discord takes the message");

   assert_eq!(mentioning(app, 901, &[WRITER]).mentions(), [WRITER]);
   assert_eq!(app.requests(), []);
});

scenario!(fetches_someone_unknown_then_updates_the_message, |app| {
   app.reply(Api::Profile { user: STRANGER }, 200);

   assert!(mentioning(app, 901, &[STRANGER]).mentions().is_empty());

   let edited = app.edited().expect("the plugin updates the message");
   assert_eq!(edited.mentions(), [STRANGER]);
   assert_eq!(mentioning(app, 902, &[STRANGER]).mentions(), [STRANGER]);
   assert_eq!(app.requests(), [Api::Profile { user: STRANGER }]);
});

scenario!(asks_once_for_someone_discord_does_not_know, |app| {
   app.reply(Api::Profile { user: STRANGER }, 404);

   assert!(mentioning(app, 901, &[STRANGER]).mentions().is_empty());
   assert!(app.edited().is_none());
   assert!(mentioning(app, 902, &[STRANGER]).mentions().is_empty());
   assert_eq!(app.requests(), [Api::Profile { user: STRANGER }]);
});

scenario!(asks_for_nobody_in_a_message_that_mentions_many, |app| {
   let many = [STRANGER, STRANGER + 1, STRANGER + 2, STRANGER + 3];

   assert!(mentioning(app, 901, &many).mentions().is_empty());
   assert_eq!(app.requests(), []);
});

scenario!(names_someone_tagged_by_nickname, |app| {
   let earlier = Message::new(900).by(WRITER).saying("hi");
   app.receive(Event::MessageCreate, &earlier)
      .expect("Discord takes the message");

   let tagged = Message::new(901).saying(&format!("<@!{WRITER}>"));
   let received = app
      .receive(Event::MessageCreate, &tagged)
      .expect("Discord takes the message");

   assert_eq!(received.mentions(), [WRITER]);
});

scenario!(names_someone_in_an_edited_message, |app| {
   let earlier = Message::new(900).by(WRITER).saying("hi");
   app.receive(Event::MessageCreate, &earlier)
      .expect("Discord takes the message");

   let edit = Message::new(901).saying(&format!("<@{WRITER}>"));
   let received = app
      .receive(Event::MessageUpdate, &edit)
      .expect("Discord takes the edit");

   assert_eq!(received.mentions(), [WRITER]);
   assert_eq!(app.requests(), []);
});

scenario!(learns_someone_from_a_profile_discord_opened, |app| {
   let opened = Opened {
      user: Stranger {
         id:       STRANGER.to_string(),
         username: "stranger".to_owned(),
      },
   };
   let _: Opened = app.reads(Read::Profile { user: STRANGER }, &opened);

   assert_eq!(mentioning(app, 901, &[STRANGER]).mentions(), [STRANGER]);
   assert_eq!(app.requests(), []);
});

scenario!(asks_for_each_of_three_strangers_in_a_message, |app| {
   let three = [STRANGER, STRANGER + 1, STRANGER + 2];
   for user in three {
      app.reply(Api::Profile { user }, 200);
   }

   assert!(mentioning(app, 901, &three).mentions().is_empty());

   let edited = app.edited().expect("the plugin updates the message");
   assert_eq!(edited.mentions(), three);
   assert_eq!(app.requests(), three.map(|user| Api::Profile { user }));
});

scenario!(still_asks_for_a_stranger_first_seen_among_many, |app| {
   app.reply(Api::Profile { user: STRANGER }, 200);
   let many = [STRANGER, STRANGER + 1, STRANGER + 2, STRANGER + 3];
   drop(mentioning(app, 901, &many));

   assert!(mentioning(app, 902, &[STRANGER]).mentions().is_empty());

   let edited = app.edited().expect("the plugin updates the message");
   assert_eq!(edited.mentions(), [STRANGER]);
   assert_eq!(app.requests(), [Api::Profile { user: STRANGER }]);
});

scenario!(makes_mentions_of_unloaded_people_clickable, |app| {
   assert_eq!(app.tweaks(), [Tweak::OpenUnloadedUsers]);
});
