use phoenix_runtime::Decoration;
use plugin_harness::{
   App,
   Change,
   scenario,
};

const SPEAKER: &str = "\u{1F50A}";
const STRUCK: &str = "\u{1F507}";

fn beside(app: &App, spot: Decoration, user: u64) -> Vec<String> {
   app.decorations(spot, user)
      .iter()
      .map(|drawn| drawn.text())
      .collect()
}

scenario!(marks_someone_while_they_are_in_voice, |app| {
   let user = app.user().id();

   app.change(Change::Voice {
      user,
      channel: Some(500),
   });
   assert_eq!(beside(app, Decoration::MemberName, user), [SPEAKER]);
   assert_eq!(beside(app, Decoration::AuthorName, user), [SPEAKER]);

   app.change(Change::Voice {
      user,
      channel: None,
   });
   assert_eq!(beside(app, Decoration::MemberName, user), [""; 0]);
});

scenario!(strikes_the_speaker_for_a_muted_microphone, |app| {
   let user = app.user().id();

   app.change(Change::VoiceMuted { user, channel: 500 });

   assert_eq!(beside(app, Decoration::MemberName, user), [STRUCK]);
});

scenario!(draws_only_where_it_is_switched_on, |app| {
   let user = app.user().id();
   app.change(Change::Voice {
      user,
      channel: Some(500),
   });

   app.setting("memberList").switch(false);

   assert_eq!(beside(app, Decoration::MemberName, user), [""; 0]);
   assert_eq!(beside(app, Decoration::AuthorName, user), [SPEAKER]);
});

scenario!(draws_only_in_the_member_list_with_headers_off, |app| {
   let user = app.user().id();
   app.change(Change::Voice {
      user,
      channel: Some(500),
   });

   app.setting("messageHeaders").switch(false);

   assert_eq!(beside(app, Decoration::MemberName, user), [SPEAKER]);
   assert_eq!(beside(app, Decoration::AuthorName, user), [""; 0]);
});

scenario!(draws_again_once_switched_back_on, |app| {
   let user = app.user().id();
   app.change(Change::Voice {
      user,
      channel: Some(500),
   });

   app.setting("memberList").switch(false);
   app.setting("memberList").switch(true);

   assert_eq!(beside(app, Decoration::MemberName, user), [SPEAKER]);
});

scenario!(keeps_a_place_switched_off_after_a_restart, |app| {
   let user = app.user().id();
   app.setting("memberList").switch(false);

   app.restart();
   app.change(Change::Voice {
      user,
      channel: Some(500),
   });

   assert_eq!(beside(app, Decoration::MemberName, user), [""; 0]);
   assert_eq!(beside(app, Decoration::AuthorName, user), [SPEAKER]);
});

scenario!(forgets_server_voice_on_a_reconnect_but_not_calls, |app| {
   let (in_server, in_call) = (app.user().id(), app.user().id());
   app.change(Change::Streaming {
      user:    in_server,
      server:  Some(app.server().id()),
      channel: 500,
   });
   app.change(Change::Streaming {
      user:    in_call,
      server:  None,
      channel: 501,
   });

   app.change(Change::Presences);

   assert_eq!(beside(app, Decoration::MemberName, in_server), [""; 0]);
   assert_eq!(beside(app, Decoration::MemberName, in_call), [SPEAKER]);
});
