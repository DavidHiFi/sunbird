//! Linux versions of desktop calls that had a Windows backend only: the save
//! dialog behind `ui.save-file`, and the player behind `ui.play-sound`.

use std::{
   path::PathBuf,
   process::{
      Child,
      Command,
      Stdio,
   },
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicU64,
         Ordering,
      },
   },
};

use phoenix_runtime::UiRefusal;

/// The user's downloads folder: `XDG_DOWNLOAD_DIR` from `user-dirs.dirs`,
/// else `~/Downloads`.
pub fn downloads() -> Option<PathBuf> {
   let home = PathBuf::from(std::env::var_os("HOME")?);
   let config = std::env::var_os("XDG_CONFIG_HOME")
      .map(PathBuf::from)
      .filter(|dir| dir.is_absolute())
      .unwrap_or_else(|| home.join(".config"));
   let named = std::fs::read_to_string(config.join("user-dirs.dirs"))
      .ok()
      .and_then(|text| download_dir_of(&text, &home));
   Some(named.unwrap_or_else(|| home.join("Downloads")))
}

/// `XDG_DOWNLOAD_DIR` in a `user-dirs.dirs` file's `text`.
fn download_dir_of(text: &str, home: &std::path::Path) -> Option<PathBuf> {
   text.lines().find_map(|line| {
      let value = line.trim().strip_prefix("XDG_DOWNLOAD_DIR=")?.trim_matches('"');
      let path = value.strip_prefix("$HOME").map_or_else(
         || PathBuf::from(value),
         |rest| home.join(rest.trim_start_matches('/')),
      );
      (path.is_absolute() && path != home).then_some(path)
   })
}

/// The path a save dialog printed: its output without the one line break it
/// ends with, so a chosen name that itself ends in one keeps it.
fn chosen_path(output: &str) -> Option<PathBuf> {
   let path = output.strip_suffix('\n').unwrap_or(output);
   (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Asks where to save a file with zenity (else kdialog), suggesting `name`
/// in the downloads folder. `None` when the user cancels.
pub fn save_path(name: &str) -> Result<Option<PathBuf>, UiRefusal> {
   let suggested = downloads().map_or_else(|| PathBuf::from(name), |dir| dir.join(name));
   let suggested = suggested.to_string_lossy().into_owned();
   let mut zenity = Command::new("zenity");
   zenity
      .args(["--file-selection", "--save", "--confirm-overwrite", "--title=Save File"])
      .arg(format!("--filename={suggested}"));
   let mut kdialog = Command::new("kdialog");
   kdialog.args(["--title", "Save File", "--getsavefilename", &suggested]);
   // The first dialog that starts decides; a cancel there is final.
   let Some(output) = [zenity, kdialog].into_iter().find_map(|mut dialog| {
      dialog
         .stdin(Stdio::null())
         .stderr(Stdio::null())
         .output()
         .ok()
   }) else {
      return Err(UiRefusal::NotOnThisPlatform);
   };
   if !output.status.success() {
      return Ok(None);
   }
   let path = String::from_utf8(output.stdout).map_err(|_| UiRefusal::Failed)?;
   Ok(chosen_path(&path))
}

/// The player of the last sound, its number and the file it reads, so the
/// next sound cuts it off and the file goes with it.
static PLAYING: Mutex<Option<(u64, Child, PathBuf)>> = Mutex::new(None);
static SOUNDS: AtomicU64 = AtomicU64::new(0);

/// A new file for one sound, created here and nowhere else (never through a
/// link or over a file already there), readable by this user only, in the
/// user's runtime folder.
fn new_sound_file(wav: &[u8]) -> std::io::Result<(u64, PathBuf)> {
   use std::{
      io::Write as _,
      os::unix::fs::OpenOptionsExt as _,
   };
   let dir = std::env::var_os("XDG_RUNTIME_DIR")
      .map(PathBuf::from)
      .filter(|dir| dir.is_absolute())
      .unwrap_or_else(std::env::temp_dir);
   let nanos = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map_or(0, |since| since.subsec_nanos());
   let number = SOUNDS.fetch_add(1, Ordering::Relaxed);
   let path = dir.join(format!("sunbird-sound-{}-{number}-{nanos}.wav", std::process::id()));
   let mut file = std::fs::OpenOptions::new()
      .write(true)
      .create_new(true)
      .mode(0o600)
      .open(&path)?;
   if let Err(err) = file.write_all(wav) {
      drop(file);
      let _ = std::fs::remove_file(&path);
      return Err(err);
   }
   Ok((number, path))
}

/// Plays `wav` (already checked and scaled) with `pw-play`, `paplay` or
/// `aplay`, cutting off the last sound; without one, only stops it. A file, not
/// a pipe: a player that quits early must never raise `SIGPIPE` in Discord.
pub fn play_sound(wav: Option<Vec<u8>>) -> Result<(), UiRefusal> {
   let mut playing = PLAYING.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some((_, mut child, path)) = playing.take() {
      // Our own child: stop it and reap it, then drop its file.
      let _ = child.kill();
      let _ = child.wait();
      let _ = std::fs::remove_file(path);
   }
   let Some(wav) = wav else {
      return Ok(());
   };
   let (number, path) = new_sound_file(&wav).map_err(|err| {
      log::warn!("play-sound: {}", err.kind());
      UiRefusal::Failed
   })?;
   let players: [(&str, &[&str]); 3] = [("pw-play", &[]), ("paplay", &[]), ("aplay", &["-q"])];
   for (program, args) in players {
      let spawned = Command::new(program)
         .args(args)
         .arg(&path)
         .stdin(Stdio::null())
         .stdout(Stdio::null())
         .stderr(Stdio::null())
         .spawn();
      if let Ok(child) = spawned {
         *playing = Some((number, child, path));
         drop(playing);
         return reap_when_done(number);
      }
   }
   let _ = std::fs::remove_file(&path);
   Err(UiRefusal::NotOnThisPlatform)
}

/// Reaps sound `number`'s player and drops its file once it ends by itself.
/// A later sound reaps and drops it first when it cuts it off. Without a
/// thread to wait on it, the sound is stopped and dropped at once.
fn reap_when_done(number: u64) -> Result<(), UiRefusal> {
   let watched = std::thread::Builder::new().name("sunbird-sound".to_owned()).spawn(move || {
      loop {
         std::thread::sleep(std::time::Duration::from_millis(200));
         let ended = {
            let mut playing = PLAYING.lock().unwrap_or_else(PoisonError::into_inner);
            match playing.as_mut() {
               Some((current, child, _)) if *current == number => {
                  if matches!(child.try_wait(), Ok(None)) {
                     None
                  } else {
                     playing.take()
                  }
               },
               // Cut off by a later sound, which reaped it.
               _ => return,
            }
         };
         if let Some((_, _, path)) = ended {
            let _ = std::fs::remove_file(path);
            return;
         }
      }
   });
   if let Err(err) = watched {
      log::warn!("play-sound: {err}");
      let stopped = {
         let mut playing = PLAYING.lock().unwrap_or_else(PoisonError::into_inner);
         if playing.as_ref().is_some_and(|(current, ..)| *current == number) {
            playing.take()
         } else {
            None
         }
      };
      if let Some((_, mut child, path)) = stopped {
         let _ = child.kill();
         let _ = child.wait();
         let _ = std::fs::remove_file(path);
      }
      return Err(UiRefusal::Failed);
   }
   Ok(())
}

#[cfg(test)]
mod tests {
   use std::path::{
      Path,
      PathBuf,
   };

   use super::{
      chosen_path,
      download_dir_of,
   };

   #[test]
   fn only_the_dialogs_own_line_break_goes() {
      assert_eq!(chosen_path("/users/a/x.txt\n"), Some(PathBuf::from("/users/a/x.txt")));
      assert_eq!(chosen_path("/users/a/x\n\n"), Some(PathBuf::from("/users/a/x\n")));
      assert_eq!(chosen_path("/users/a/x"), Some(PathBuf::from("/users/a/x")));
      assert_eq!(chosen_path("\n"), None);
      assert_eq!(chosen_path(""), None);
   }

   #[test]
   fn the_download_folder_comes_from_user_dirs() {
      let home = Path::new("/users/a");
      let text = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Down\"\n";
      assert_eq!(download_dir_of(text, home), Some(Path::new("/users/a/Down").to_path_buf()));
      let text = "XDG_DOWNLOAD_DIR=\"/data/dl\"\n";
      assert_eq!(download_dir_of(text, home), Some(Path::new("/data/dl").to_path_buf()));
      // Unset folders point at $HOME itself, which is no downloads folder.
      assert_eq!(download_dir_of("XDG_DOWNLOAD_DIR=\"$HOME/\"\n", home), None);
      assert_eq!(download_dir_of("XDG_DOWNLOAD_DIR=\"rel\"\n", home), None);
      assert_eq!(download_dir_of("", home), None);
   }
}
