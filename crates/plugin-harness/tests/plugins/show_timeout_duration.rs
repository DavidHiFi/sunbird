use std::time::Duration;

use phoenix_runtime::Decoration;
use plugin_harness::{
   App,
   Event,
   Message,
   scenario,
};

fn header(app: &App, message: u64) -> Vec<String> {
   app.decorations(Decoration::MessageHeader, message)
      .iter()
      .map(|drawn| drawn.text())
      .collect()
}

scenario!(reads_a_timeout_from_the_cache, |app| {
   let server = app.server();
   let user = app.user();
   server
      .member(user)
      .time_out_until("2099-01-01T00:00:00.000000+00:00");

   let message = Message::new(900).by(user.id()).in_server(server);
   app.gateway(Event::MessageCreate, &message);

   assert_eq!(app.decorations(Decoration::MessageHeader, 900).len(), 1);
});

scenario!(leaves_a_member_who_is_not_timed_out_alone, |app| {
   let server = app.server();
   let user = app.user();
   server.member(user);

   let message = Message::new(900).by(user.id()).in_server(server);
   app.gateway(Event::MessageCreate, &message);

   assert_eq!(app.decorations(Decoration::MessageHeader, 900), []);
});

scenario!(draws_the_time_left_in_its_two_largest_units, |app| {
   let server = app.server();
   let (hours, day) = (app.user(), app.user());
   server
      .member(hours)
      .time_out_for(Duration::from_secs(3 * 3600 + 20 * 60 + 30));
   server
      .member(day)
      .time_out_for(Duration::from_secs(86_400 + 5 * 60 + 30));

   app.gateway(
      Event::MessageCreate,
      &Message::new(900).by(hours.id()).in_server(server),
   );
   app.gateway(
      Event::MessageCreate,
      &Message::new(901).by(day.id()).in_server(server),
   );

   assert_eq!(header(app, 900), ["3h 20m"]);
   assert_eq!(header(app, 901), ["1d"]);
});

scenario!(leaves_a_timeout_that_has_ended, |app| {
   let server = app.server();
   let user = app.user();
   server
      .member(user)
      .time_out_until("2001-01-01T00:00:00.000000+00:00");

   let message = Message::new(900).by(user.id()).in_server(server);
   app.gateway(Event::MessageCreate, &message);

   assert_eq!(header(app, 900), [""; 0]);
});

scenario!(leaves_a_timed_out_member_alone_elsewhere, |app| {
   let (strict, other) = (app.server(), app.server());
   let user = app.user();
   strict
      .member(user)
      .time_out_until("2099-01-01T00:00:00.000000+00:00");
   other.member(user);

   app.gateway(
      Event::MessageCreate,
      &Message::new(900).by(user.id()).in_server(other),
   );
   app.gateway(Event::MessageCreate, &Message::new(901).by(user.id()));
   app.gateway(
      Event::MessageCreate,
      &Message::new(902).by(user.id()).in_server(strict),
   );

   assert_eq!(header(app, 902).len(), 1);
   assert_eq!(header(app, 900), [""; 0]);
   assert_eq!(header(app, 901), [""; 0]);
});

scenario!(reads_the_author_of_an_edited_message, |app| {
   let server = app.server();
   let user = app.user();
   server
      .member(user)
      .time_out_for(Duration::from_secs(3 * 3600 + 20 * 60 + 30));

   let message = Message::new(900).by(user.id()).in_server(server);
   app.gateway(Event::MessageUpdate, &message);

   assert_eq!(header(app, 900), ["3h 20m"]);
});
