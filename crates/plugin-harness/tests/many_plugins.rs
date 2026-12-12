//! Starts hundreds of plugins at once, proving the runtime has no fixed
//! plugin-count table.
//!
//! Like the plugin tests, it needs `SUNBIRD_STAND_IN`, `SUNBIRD_EVENTS` and
//! `SUNBIRD_PLUGINS`, as [`plugin_harness::Paths::from_env`] reads them, which
//! `scripts/test-plugins.nu` sets up. Run it with `cargo test -p
//! plugin-harness --test many_plugins`.

use std::fs;

use phoenix_runtime::PluginState;
use plugin_harness::{
   Paths,
   Session,
};

/// Well past the 304 plugins a real client loads.
const MANY: usize = 400;

#[test]
fn four_hundred_plugins_start_at_once() {
   let hosts = Paths::hosts().expect("SUNBIRD_EVENTS names a folder of <host>.events");
   let host = *hosts.first().expect("SUNBIRD_EVENTS has a <host>.events");
   let paths =
      Paths::from_env(host).expect("SUNBIRD_STAND_IN, SUNBIRD_EVENTS and SUNBIRD_PLUGINS are set");

   let mut built = fs::read_dir(&paths.plugins)
      .expect("the plugins folder reads")
      .filter_map(|entry| {
         let path = entry.ok()?.path();
         (path.extension()? == "wasm").then_some(path)
      })
      .collect::<Vec<_>>();
   // The smallest one builds and starts fastest; every copy is the same code.
   built.sort_by_key(|path| {
      (
         fs::metadata(path).map_or(u64::MAX, |meta| meta.len()),
         path.clone(),
      )
   });
   let name = built
      .first()
      .expect("SUNBIRD_PLUGINS holds a built .wasm plugin")
      .file_stem()
      .expect("a plugin file has a stem")
      .to_string_lossy()
      .into_owned();

   let _session = Session::start_many(&paths, host, &name, MANY).expect("400 plugins start");

   let listed = phoenix_runtime::plugins();
   assert_eq!(listed.len(), MANY, "the runtime lists every started plugin");
   for plugin in &listed {
      assert!(
         matches!(plugin.state, PluginState::On),
         "{}: {:?}",
         plugin.name,
         plugin.state
      );
   }
}
