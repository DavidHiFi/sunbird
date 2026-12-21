//! Reads the settings a switched-off plugin defines, without starting it, so
//! its gear shows and its settings can be changed before it is turned on.
//!
//! A plugin only says what settings it has from inside `init`, which a
//! switched-off plugin never runs. The probe runs `init` against a linker
//! where `settings.define` only records the list and every other import
//! traps, so nothing the plugin does reaches Discord, the network or disk.

use std::{
   collections::BTreeSet,
   panic::{
      self,
      AssertUnwindSafe,
   },
   path::PathBuf,
   sync::atomic::{
      AtomicBool,
      Ordering,
   },
   thread,
   time::Duration,
};

use wasmtime::{
   Store,
   StoreContextMut,
   component::{
      Component,
      Linker,
   },
};

use super::{
   Host,
   Lifecycle,
   bindings::sunbird::plugin::settings,
   handlers,
   imports,
   lock,
};

/// Wall time `init` may run in a probe, counted in clock ticks.
const PROBE_BUDGET: Duration = Duration::from_secs(2);
/// Wait after startup so probing never competes with loading Discord.
const SETTLE: Duration = Duration::from_secs(20);
/// Pause between plugins so a long backlog stays a trickle.
const BETWEEN: Duration = Duration::from_millis(150);

static RUNNING: AtomicBool = AtomicBool::new(false);
static AGAIN: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Probe {
   specs: Option<Vec<settings::Spec>>,
}

impl Host {
   /// Probes, in the background, every switched-off plugin whose settings are
   /// not known yet. Each build of a plugin is probed once.
   pub(super) fn probe_later(&'static self) {
      if cfg!(any(target_os = "android", target_os = "ios")) {
         return;
      }
      AGAIN.store(true, Ordering::Release);
      if RUNNING.swap(true, Ordering::AcqRel) {
         return;
      }
      let spawned = thread::Builder::new()
         .name("sunbird-settings-probe".to_owned())
         .spawn(move || {
            thread::sleep(SETTLE);
            while AGAIN.swap(false, Ordering::AcqRel) {
               self.probe_all();
            }
            RUNNING.store(false, Ordering::Release);
         });
      if let Err(err) = spawned {
         RUNNING.store(false, Ordering::Release);
         log::warn!("wasm: no settings probe thread: {err}");
      }
   }

   fn probe_all(&self) {
      let path = self.cache.join("settings-probed.txt");
      let mut probed = std::fs::read_to_string(&path)
         .unwrap_or_default()
         .lines()
         .map(str::to_owned)
         .collect::<BTreeSet<_>>();
      let waiting = lock(&self.plugins)
         .values()
         .filter(|plugin| {
            plugin.header.platform.supported()
               && matches!(*lock(&plugin.state), Lifecycle::Off)
               && lock(&plugin.shared.specs).is_empty()
               && lock(&plugin.declared).is_empty()
         })
         .cloned()
         .collect::<Vec<_>>();
      let mut found = 0_usize;
      let mut tried = 0_usize;
      for plugin in waiting {
         let key = plugin.sha256.clone();
         if probed.contains(&key) {
            continue;
         }
         tried += 1;
         let name = plugin.shared.name.clone();
         let Ok(bytes) = plugin.source.read() else {
            continue;
         };
         let specs = panic::catch_unwind(AssertUnwindSafe(|| self.probe(&name, &bytes)))
            .unwrap_or_else(|_| Err("probe panicked".to_owned()));
         match specs {
            Ok(specs) if !specs.is_empty() => {
               let settings = specs
                  .iter()
                  .map(|spec| imports::setting_of(spec, None))
                  .collect::<Vec<_>>();
               crate::save_plugin_settings(&name, settings.clone());
               *lock(&plugin.declared) = settings;
               found += 1;
               crate::refresh_settings();
            },
            Ok(_) => {},
            Err(err) => log::debug!("wasm: settings probe for {name}: {err}"),
         }
         probed.insert(key);
         thread::sleep(BETWEEN);
      }
      if tried > 0 {
         if let Err(err) = write_lines(&path, &probed) {
            log::warn!("wasm: could not save the settings probe list: {err}");
         }
         log::info!("wasm: settings probe read {found} of {tried} switched-off plugins");
      }
   }

   /// Runs `name`'s `init` with only `settings.define` live and returns what
   /// it defined.
   fn probe(&self, name: &str, bytes: &[u8]) -> Result<Vec<settings::Spec>, String> {
      let component = self.compile(name, bytes).map_err(|err| err.to_string())?;
      let linker = self.probe_linker(&component).map_err(|err| format!("{err:#}"))?;
      let pre = linker.instantiate_pre(&component).map_err(|err| format!("{err:#}"))?;
      let indices =
         handlers::lifecycle::GuestIndices::new(&pre).map_err(|err| format!("{err:#}"))?;
      let mut store = Store::new(&self.engine, Probe::default());
      store.set_epoch_deadline(u64::try_from(PROBE_BUDGET.as_millis()).unwrap_or(u64::MAX));
      self.clock.enter();
      // Whatever `init` does after `define` (or a trap from an import it may
      // not use here) is expected and ignored: only the defined list counts.
      let _ = futures::executor::block_on(async {
         let instance = pre.instantiate_async(&mut store).await?;
         let lifecycle = indices.load(&mut store, &instance)?;
         store
            .run_concurrent(async |accessor| lifecycle.call_init(accessor).await)
            .await
      });
      self.clock.leave();
      Ok(store.into_data().specs.unwrap_or_default())
   }

   fn probe_linker(&self, component: &Component) -> wasmtime::Result<Linker<Probe>> {
      let mut linker = Linker::<Probe>::new(&self.engine);
      linker.instance("sunbird:plugin/settings@0.1.0")?.func_wrap(
         "define",
         |mut store: StoreContextMut<'_, Probe>, (specs,): (Vec<settings::Spec>,)| {
            store.data_mut().specs = Some(specs);
            Ok(())
         },
      )?;
      linker
         .instance("sunbird:plugin/http@0.1.0")?
         .func_wrap("require-grant", |_: StoreContextMut<'_, Probe>, (): ()| Ok(()))?;
      linker.define_unknown_imports_as_traps(component)?;
      Ok(linker)
   }
}

fn write_lines(path: &PathBuf, lines: &BTreeSet<String>) -> std::io::Result<()> {
   let mut text = String::new();
   for line in lines {
      text.push_str(line);
      text.push('\n');
   }
   let temp = path.with_extension("txt.tmp");
   std::fs::write(&temp, text)?;
   std::fs::rename(temp, path)
}
