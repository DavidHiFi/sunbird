use std::time::Duration;

use plugin_harness::{
   Api,
   Change,
   scenario,
};

const fn quiet(muted: bool) -> Api {
   Api::GuildSettings {
      server: 700,
      muted,
      suppress_everyone: true,
   }
}

const NOW: Change = Change::Joined {
   server: 700,
   ago:    Duration::ZERO,
};

scenario!(mutes_a_server_the_account_just_joined, |app| {
   app.reply(quiet(true), 200);
   app.change(Change::SignedIn);

   app.change(NOW);
   // Discord sends a server again whenever it reconnects.
   app.change(NOW);

   assert_eq!(app.requests(), [quiet(true)]);
});

scenario!(leaves_a_server_joined_long_ago, |app| {
   app.change(Change::SignedIn);

   app.change(Change::Joined {
      server: 700,
      ago:    Duration::from_secs(86_400),
   });

   assert_eq!(app.requests(), []);
});

scenario!(leaves_a_new_server_loud_when_set_to, |app| {
   app.reply(quiet(false), 200);
   app.setting("guild").switch(false);
   app.change(Change::SignedIn);

   app.change(NOW);

   assert_eq!(app.requests(), [quiet(false)]);
});

scenario!(leaves_a_server_the_account_was_already_in, |app| {
   let server = app.server();
   app.restart();
   app.change(Change::SignedIn);

   app.change(Change::Joined {
      server: server.id(),
      ago:    Duration::ZERO,
   });

   assert_eq!(app.requests(), []);
});

scenario!(tries_again_when_discord_refuses_the_mute, |app| {
   app.reply(quiet(true), 500);
   app.change(Change::SignedIn);
   app.change(NOW);

   app.reply(quiet(true), 200);
   app.change(NOW);
   app.change(NOW);

   assert_eq!(app.requests(), [quiet(true), quiet(true)]);
});

scenario!(lets_everyone_pings_through_when_set_to, |app| {
   let loud = Api::GuildSettings {
      server:            700,
      muted:             true,
      suppress_everyone: false,
   };
   app.reply(loud.clone(), 200);
   app.setting("everyone").switch(false);
   app.change(Change::SignedIn);

   app.change(NOW);

   assert_eq!(app.requests(), [loud]);
});

scenario!(sends_nothing_with_every_setting_off, |app| {
   for key in ["guild", "everyone", "role", "highlights", "events"] {
      app.setting(key).switch(false);
   }
   app.change(Change::SignedIn);

   app.change(NOW);

   assert_eq!(app.requests(), []);
});
