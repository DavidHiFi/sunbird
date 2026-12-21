use phoenix_runtime::MountSlot;
use plugin_harness::{
   Change,
   scenario,
};

scenario!(counts_online_friends, |app| {
   app.user().befriend();
   app.user().befriend();
   app.change(Change::Presences);

   app.button(MountSlot::ServerList).press();

   assert_eq!(app.button_labels(MountSlot::ServerList), ["2", ""]);
});

scenario!(counts_servers_when_set_to, |app| {
   let _server = app.server();
   app.user().befriend();
   app.change(Change::Presences);

   app.setting("mode").pick("servers");

   assert_eq!(app.button_labels(MountSlot::ServerList), ["", "1"]);
});

scenario!(puts_each_count_on_its_own_line, |app| {
   let _first = app.server();
   let _second = app.server();
   app.user().befriend();

   app.setting("mode").pick("both");

   assert_eq!(app.button_labels(MountSlot::ServerList), ["1", "2"]);
});
