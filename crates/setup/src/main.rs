//! HaloCord's setup window.
//!
//! With no arguments it opens the window: Discord Stable, PTB, Canary or a
//! folder, the install folder, Install, Repair and Uninstall. The window is
//! shown without taking focus.
//!
//! `--plan`, `--install`, `--repair` and `--uninstall` do the same decisions
//! without a window. They never start Discord. `--out <file>` receives the
//! one-line result, which is how a check can read it when this program has no
//! console.
//!
//! This is not the retired Yapfast installer.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod decide;
mod disk;
#[cfg(windows)] mod window;

use std::{
   env,
   fs,
   path::PathBuf,
   process::ExitCode,
};

use decide::{
   Channel,
   Verb,
};

struct Flags {
   plan:    bool,
   verb:    Option<Verb>,
   channel: Option<Channel>,
   discord: Option<PathBuf>,
   install: Option<PathBuf>,
   local:   Option<PathBuf>,
   out:     Option<PathBuf>,
}

fn parse(args: &[String]) -> Result<Flags, String> {
   let mut flags = Flags {
      plan: false,
      verb: None,
      channel: None,
      discord: None,
      install: None,
      local: None,
      out: None,
   };
   let mut index = 0;
   while index < args.len() {
      let arg = args[index].as_str();
      let next = || {
         args.get(index + 1).cloned().ok_or_else(|| format!("{arg} needs a value."))
      };
      match arg {
         "--plan" => {
            flags.plan = true;
            if let Some(name) = args.get(index + 1).and_then(|name| Verb::parse(name)) {
               flags.verb = Some(name);
               index += 1;
            }
         },
         "--install" => flags.verb = Some(Verb::Install),
         "--repair" => flags.verb = Some(Verb::Repair),
         "--uninstall" => flags.verb = Some(Verb::Uninstall),
         "--channel" => {
            let name = next()?;
            flags.channel = Some(Channel::parse(&name).ok_or_else(|| {
               format!("{name} is not a Discord version. Use stable, ptb, canary or folder.")
            })?);
            index += 1;
         },
         "--discord" => {
            flags.discord = Some(PathBuf::from(next()?));
            index += 1;
         },
         "--install-dir" => {
            flags.install = Some(PathBuf::from(next()?));
            index += 1;
         },
         "--local" => {
            flags.local = Some(PathBuf::from(next()?));
            index += 1;
         },
         "--out" => {
            flags.out = Some(PathBuf::from(next()?));
            index += 1;
         },
         other => return Err(format!("Unknown argument {other}.")),
      }
      index += 1;
   }
   Ok(flags)
}

fn local_dir(flags: &Flags) -> Result<PathBuf, String> {
   if let Some(path) = &flags.local {
      return Ok(path.clone());
   }
   env::var_os("LOCALAPPDATA")
      .filter(|value| !value.is_empty())
      .map(PathBuf::from)
      .ok_or_else(|| "Windows didn't say where your AppData folder is.".to_owned())
}

fn report(out: Option<&std::path::Path>, text: &str) {
   if let Some(path) = out {
      let _ = fs::write(path, format!("{text}\n"));
   }
   println!("{text}");
}

fn run(args: &[String]) -> Result<u8, String> {
   let flags = parse(args)?;
   if flags.verb.is_none() && !flags.plan && flags.discord.is_none() && flags.install.is_none() {
      #[cfg(windows)]
      {
         window::open(local_dir(&flags)?)?;
         return Ok(0);
      }
      #[cfg(not(windows))]
      {
         return Err("The setup window is for Windows.".into());
      }
   }
   let verb = flags.verb.ok_or_else(|| "Say install, repair or uninstall.".to_owned())?;
   let channel = flags.channel.unwrap_or(Channel::Stable);
   let local = local_dir(&flags)?;
   let custom = flags.discord.as_deref();
   let chosen = flags.install.as_deref();
   if flags.plan {
      let choice = disk::plan(verb, channel, custom, chosen, &local)?;
      report(flags.out.as_deref(), &choice.describe());
      return Ok(0);
   }
   let message = disk::perform(verb, channel, custom, chosen, &local)?;
   report(flags.out.as_deref(), &message);
   Ok(0)
}

fn main() -> ExitCode {
   let args: Vec<String> = env::args().skip(1).collect();
   if !args.is_empty() {
      // SAFETY: attaching to the parent console does not open a new window.
      unsafe { AttachConsole(u32::MAX) };
   }
   match run(&args) {
      Ok(code) => ExitCode::from(code),
      Err(err) => {
         let out = parse(&args).ok().and_then(|flags| flags.out);
         report(out.as_deref(), &err);
         ExitCode::from(1)
      },
   }
}

#[link(name = "kernel32")]
unsafe extern "system" {
   fn AttachConsole(pid: u32) -> i32;
}

#[cfg(test)]
mod tests {
   use super::run;
   use std::fs;

   fn scratch() -> std::path::PathBuf {
      let dir = std::env::temp_dir().join(format!(
         "halocord-setup-cli-{}",
         std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
      ));
      let _ = fs::remove_dir_all(&dir);
      fs::create_dir_all(&dir).unwrap();
      dir
   }

   #[test]
   fn the_plan_verb_names_the_version_and_writes_nothing() {
      let root = scratch();
      let local = root.join("local");
      let install = root.join("HaloCord");
      let out = root.join("plan.txt");
      let code = run(&[
         "--plan".into(),
         "install".into(),
         "--channel".into(),
         "canary".into(),
         "--local".into(),
         local.display().to_string(),
         "--install-dir".into(),
         install.display().to_string(),
         "--out".into(),
         out.display().to_string(),
      ])
      .unwrap();
      assert_eq!(code, 0);
      let text = fs::read_to_string(&out).unwrap();
      assert!(text.starts_with("install canary "), "{text}");
      assert!(text.contains(&install.display().to_string()), "{text}");
      assert!(!install.exists());
      let _ = fs::remove_dir_all(&root);
   }
}
