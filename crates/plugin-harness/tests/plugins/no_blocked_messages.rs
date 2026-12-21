use plugin_harness::{
   Change,
   Event,
   Message,
   scenario,
};

scenario!(keeps_a_blocked_user_out_until_unblocked, |app| {
   let user = app.user().id();
   let message = Message::new(900).by(user);

   app.change(Change::Blocked { user });
   assert!(app.receive(Event::MessageCreate, &message).is_none());

   app.change(Change::Forgiven { user });
   assert!(app.receive(Event::MessageCreate, &message).is_some());
});

scenario!(keeps_an_ignored_user_out_unless_switched_off, |app| {
   let user = app.user().id();
   let message = Message::new(900).by(user);

   app.change(Change::Ignored { user });
   assert!(app.receive(Event::MessageCreate, &message).is_none());

   app.setting("applyToIgnored").switch(false);
   assert!(app.receive(Event::MessageCreate, &message).is_some());
});

scenario!(leaves_an_overridden_user_to_discord, |app| {
   let user = app.user().id();
   let message = Message::new(900).by(user);

   app.change(Change::Blocked { user });
   app.setting("overrideUsers").text(&user.to_string());
   assert!(app.receive(Event::MessageCreate, &message).is_some());

   app.setting("disableNotifications").switch(true);
   assert!(app.receive(Event::MessageCreate, &message).is_none());
});

scenario!(hides_an_edit_from_a_blocked_user, |app| {
   let user = app.user().id();
   app.change(Change::Blocked { user });

   let edit = Message::new(900).by(user).saying("edited");

   assert!(app.receive(Event::MessageUpdate, &edit).is_none());
});

scenario!(hides_a_blocked_user_with_ignored_shown, |app| {
   let user = app.user().id();
   app.setting("applyToIgnored").switch(false);

   app.change(Change::Ignored { user });
   app.change(Change::Blocked { user });

   assert!(
      app.receive(Event::MessageCreate, &Message::new(900).by(user))
         .is_none()
   );
});

scenario!(unblocks_only_the_user_forgiven, |app| {
   let (forgiven, still) = (app.user().id(), app.user().id());
   app.change(Change::Blocked { user: forgiven });
   app.change(Change::Blocked { user: still });

   app.change(Change::Forgiven { user: forgiven });

   assert!(
      app.receive(Event::MessageCreate, &Message::new(900).by(forgiven))
         .is_some()
   );
   assert!(
      app.receive(Event::MessageCreate, &Message::new(901).by(still))
         .is_none()
   );
});
