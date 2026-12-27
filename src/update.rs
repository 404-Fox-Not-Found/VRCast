// Checks GitHub releases and swaps in a newer vrcast.exe.
use crate::{cmd, log, Res};
use std::{env, fs, sync::Mutex, thread};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: Option<&str> = option_env!("VRCAST_REPO"); // "owner/name", set by build.ps1

pub static MESSAGE: Mutex<String> = Mutex::new(String::new());
pub static FOUND: Mutex<Option<String>> = Mutex::new(None);
static BUSY: Mutex<()> = Mutex::new(());

fn say(s: String) { log(&s); *MESSAGE.lock().unwrap() = s; }

fn number(v: &str) -> Option<(u32, u32, u32)> {
    let mut p = v.trim().trim_start_matches('v').split('.').map(|n| n.parse().ok());
    Some((p.next()??, p.next()??, p.next()??))
}

fn curl(args: &[&str]) -> Res<String> {
    let out = cmd("curl").args(["-fsSL", "--max-time", "300"]).args(args).output()?;
    if !out.status.success() { return Err("download failed".into()); }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn run(install: bool) -> Res<()> {
    let repo = REPO.filter(|r| !r.is_empty()).ok_or("this build has no GitHub repo set")?;
    // /releases/latest redirects to /releases/tag/vX.Y.Z
    let url = curl(&["-I", "-o", "NUL", "-w", "%{url_effective}",
        &format!("https://github.com/{repo}/releases/latest")])?;
    let tag = url.rsplit('/').next().unwrap_or("").to_string();
    let latest = number(&tag).ok_or("no release found")?;
    if Some(latest) <= number(VERSION) {
        *FOUND.lock().unwrap() = None;
        say(format!("v{VERSION} is up to date"));
        return Ok(());
    }
    *FOUND.lock().unwrap() = Some(tag.clone());
    if !install { say(format!("{tag} is available")); return Ok(()); }

    say(format!("Downloading {tag}..."));
    let exe = env::current_exe()?;
    let (new, old) = (exe.with_extension("new"), exe.with_extension("old"));
    let base = format!("https://github.com/{repo}/releases/download/{tag}/vrcast.exe");
    let expected = curl(&[&format!("{base}.sha256")])?.to_lowercase();
    curl(&["-o", &new.to_string_lossy(), &base])?;
    let out = cmd("certutil").arg("-hashfile").arg(&new).arg("SHA256").output()?;
    let actual = String::from_utf8_lossy(&out.stdout).lines().nth(1).unwrap_or("").replace(' ', "").to_lowercase();
    if actual.is_empty() || actual != expected {
        let _ = fs::remove_file(&new);
        return Err("checksum did not match".into());
    }
    // A running exe can't be overwritten on Windows, but it can be renamed.
    let _ = fs::remove_file(&old);
    fs::rename(&exe, &old)?;
    if let Err(e) = fs::rename(&new, &exe) {
        fs::rename(&old, &exe)?;
        return Err(e.into());
    }
    *FOUND.lock().unwrap() = None;
    say(format!("Updated to {tag}. Restart vrcast to use it"));
    Ok(())
}

pub fn check(install: bool) {
    thread::spawn(move || {
        let Ok(_one_at_a_time) = BUSY.try_lock() else { return };
        if let Err(e) = run(install) { say(format!("Update check: {e}")); }
    });
}

pub fn cleanup() {
    if let Ok(exe) = env::current_exe() { let _ = fs::remove_file(exe.with_extension("old")); }
}
