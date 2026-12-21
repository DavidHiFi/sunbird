#[path = "../platform.rs"] mod platform;

use std::process::Command;

fn main() {
   platform::aliases();
   halocord_build();
}

/// Bakes `HALOCORD_BUILD`, the commit's UTC time and short hash
/// (`202612181015-0c6291bf`), which the `HaloCord` app's own updater compares with its
/// feed. The runtime's `PHOENIX_VERSION` is pinned to the upstream build these
/// loaders track, so it can't tell two `HaloCord` builds apart. `HALOCORD_BUILD`
/// in the environment wins; with neither it is `0`, older than any build.
fn halocord_build() {
   println!("cargo:rerun-if-changed=../../.git/logs/HEAD");
   println!("cargo:rerun-if-env-changed=HALOCORD_BUILD");
   let git = || {
      Command::new("git")
         .args([
            "log",
            "-1",
            "--no-show-signature",
            "--format=%cd-%h",
            "--date=format-local:%Y%m%d%H%M",
         ])
         .env("TZ", "UTC0")
         .output()
         .ok()
         .filter(|output| output.status.success())
         .and_then(|output| String::from_utf8(output.stdout).ok())
         .map(|build| build.trim().to_owned())
         .filter(|build| !build.is_empty())
   };
   let build = std::env::var("HALOCORD_BUILD")
      .ok()
      .filter(|build| !build.is_empty())
      .or_else(git)
      .unwrap_or_else(|| "0".to_owned());
   assert!(
      build.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.'),
      "HALOCORD_BUILD must be digits, letters, dots and dashes, not {build:?}"
   );
   println!("cargo:rustc-env=HALOCORD_BUILD={build}");
}
