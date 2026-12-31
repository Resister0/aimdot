//! Auto-update: the shared, std-only part (no network code here - the overlay stays crate-free).
//!
//! Who does what (docs/release-plan.md "Auto-update"):
//! - `aimdot-settings --check-update` (settings/src/update.rs) asks
//!   `https://sonela.app/aimdot/update/<windows|linux>/<x86_64|aarch64>/<version>`: 204 = up to date, 200 = JSON
//!   `{version, notes, pub_date, url, signature}` (Echo's / Tauri's updater format). The answer goes into
//!   `update.ini` in the config folder (this file reads and writes it).
//! - The overlay starts that check in the background every few hours (`spawn_check_if_due`) and shows
//!   "Update to Aimdot X" in its tray menu (`tray_label`); a click opens `aimdot-settings --update`.
//! - The settings window checks on start + every few hours, shows the update, and installs it (download, minisign
//!   check, then the installer / the new AppImage).
//!
//! Only release builds (CI sets AIMDOT_RELEASE=1 at build time) ever check; own builds never do.

use std::path::PathBuf;

/// The update server (the sonela-hub Worker). `AIMDOT_UPDATE_URL` overrides it at run time (tests).
pub const UPDATE_BASE: &str = "https://sonela.app/aimdot/update";
/// Where people download Aimdot by hand (portable zip, tar.gz, or when an update can't install itself).
pub const DOWNLOAD_PAGE: &str = "https://sonela.app/aimdot";
/// How often the overlay starts a background check.
pub const CHECK_EVERY_SECS: u64 = 4 * 3600;

/// True for CI release builds (AIMDOT_RELEASE=1 when this was compiled). Own builds never check for updates.
pub fn is_release_build() -> bool {
    option_env!("AIMDOT_RELEASE").is_some_and(|v| v == "1") || std::env::var_os("AIMDOT_TEST_RELEASE").is_some()
}

/// This copy's version (`AIMDOT_FAKE_VERSION` for tests).
pub fn current_version() -> String {
    std::env::var("AIMDOT_FAKE_VERSION").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| crate::VERSION.to_string())
}

pub fn os() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

pub fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    }
}

/// The URL this copy asks (+ `?ch=beta|dev` on those update channels; stable = no parameter = the old request).
pub fn check_url() -> String {
    let base = std::env::var("AIMDOT_UPDATE_URL").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| UPDATE_BASE.to_string());
    check_url_for(&base, &current_version(), &channel().0)
}

fn check_url_for(base: &str, version: &str, channel: &str) -> String {
    let q = if channel == "stable" { String::new() } else { format!("?ch={channel}") };
    format!("{}/{}/{}/{version}{q}", base.trim_end_matches('/'), os(), arch())
}

// ----- update channels (21 Nov 2026, Echo's method): Settings > About > Updates > Update channel -----
// stable = the normal releases; beta = new versions a little earlier (sonela.app offers the newest of stable + beta);
// dev = testers, needs the code from the developer (sent as header x-sonela-code; a wrong code = stable). Kept in
// channel.ini in the config folder: `channel=<stable|beta|dev>`, `code=<dev code>`. No file = stable.

pub fn channel_path() -> PathBuf {
    crate::paths::config_dir().join("channel.ini")
}

fn parse_channel(text: &str) -> (String, String) {
    let get = |k: &str| text.lines().find_map(|l| l.trim().strip_prefix(&format!("{k}="))).unwrap_or("").trim().to_string();
    let ch = match get("channel").as_str() {
        "beta" => "beta",
        "dev" => "dev",
        _ => "stable",
    };
    let code = if ch == "dev" { get("code") } else { String::new() };
    (ch.to_string(), code)
}

/// ("stable" | "beta" | "dev", the dev code - "" unless dev)
pub fn channel() -> (String, String) {
    parse_channel(&std::fs::read_to_string(channel_path()).unwrap_or_default())
}

/// Saves the channel. A change forgets the known update (it was the old channel's answer) so the next check decides.
pub fn set_channel(ch: &str, code: &str) -> std::io::Result<()> {
    let (ch, code) = parse_channel(&format!("channel={ch}\ncode={}", code.trim().replace(['\n', '\r'], "")));
    if channel() != (ch.clone(), code.clone()) {
        let _ = std::fs::remove_file(state_path());
    }
    std::fs::create_dir_all(crate::paths::config_dir())?;
    std::fs::write(channel_path(), format!("channel={ch}\ncode={code}\n"))
}

/// a > b for "x.y.z" versions (anything after - or + is ignored).
pub fn ver_gt(a: &str, b: &str) -> bool {
    ver_key(a) > ver_key(b)
}

/// 1.0.8 -> (1, 0, 8, MAX); a beta / dev build 1.0.8-dev.3 -> (1, 0, 8, 3): OLDER than the Stable 1.0.8 it leads up
/// to, newer than 1.0.7 (24 Nov 2026, like Echo's; ci/build.yml names them). Beta and dev share one count.
fn ver_key(s: &str) -> (u64, u64, u64, u64) {
    let s = s.trim().trim_start_matches('v');
    let s = s.split('+').next().unwrap_or("");
    let (core, pre) = s.split_once('-').map_or((s, None), |(c, p)| (c, Some(p)));
    let n: Vec<u64> = core.split('.').take(3).map(|x| x.parse().unwrap_or(0)).collect();
    let pre = pre.map_or(u64::MAX, |p| p.rsplit('.').next().and_then(|x| x.parse().ok()).unwrap_or(0));
    (n.first().copied().unwrap_or(0), n.get(1).copied().unwrap_or(0), n.get(2).copied().unwrap_or(0), pre)
}

/// What the last check found (`update.ini`). `version` empty = up to date.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub version: String,
    pub notes: String,
    pub url: String,
    pub signature: String,
    /// unix seconds of the last answer (or failure)
    pub checked: u64,
    /// last failure ("" = the last check worked)
    pub error: String,
    /// the server says: this version the old way (Windows, updswap.rs)
    pub no_swap: bool,
}

impl State {
    /// A newer version than this copy is known.
    pub fn newer(&self) -> bool {
        !self.version.is_empty() && ver_gt(&self.version, &current_version())
    }
}

pub fn state_path() -> PathBuf {
    crate::paths::config_dir().join("update.ini")
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Values on one line: \ and newlines escaped.
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "")
}

fn unesc(s: &str) -> String {
    let mut o = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => o.push('\n'),
                Some(x) => o.push(x),
                None => {}
            }
        } else {
            o.push(c);
        }
    }
    o
}

pub fn read() -> State {
    let mut s = State::default();
    let Ok(t) = std::fs::read_to_string(state_path()) else { return s };
    for l in t.lines() {
        let Some((k, v)) = l.split_once('=') else { continue };
        let v = unesc(v);
        match k.trim() {
            "version" => s.version = v,
            "notes" => s.notes = v,
            "url" => s.url = v,
            "signature" => s.signature = v,
            "checked" => s.checked = v.trim().parse().unwrap_or(0),
            "error" => s.error = v,
            "swap" => s.no_swap = v.trim() == "0",
            _ => {}
        }
    }
    s
}

/// Temp file + rename (the overlay may read it at the same moment).
pub fn write(s: &State) -> std::io::Result<()> {
    let p = state_path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let text = format!(
        "# Aimdot update check (written by aimdot-settings; safe to delete)\nversion={}\nnotes={}\nurl={}\nsignature={}\nchecked={}\nerror={}\nswap={}\n",
        esc(&s.version),
        esc(&s.notes),
        esc(&s.url),
        esc(&s.signature),
        s.checked,
        esc(&s.error),
        u8::from(!s.no_swap)
    );
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &p)
}

/// A check is due: release build, and the last one is `every` seconds old (a failed one: retried after 15 min).
pub fn due(every: u64) -> bool {
    if !is_release_build() {
        return false;
    }
    let s = read();
    let wait = if s.error.is_empty() { every } else { every.min(15 * 60) };
    now().saturating_sub(s.checked) >= wait
}

/// The tray menu item, e.g. "Update to Aimdot 0.1.7" - None when nothing newer is known.
pub fn tray_label() -> Option<String> {
    let s = read();
    (is_release_build() && s.newer()).then(|| format!("Update to Aimdot {}", s.version))
}

/// Overlay: start `aimdot-settings --check-update` in the background when a check is due (it writes update.ini
/// and exits). Cheap to call often (reads one small file).
pub fn spawn_check_if_due() {
    spawn_check_if_due_then(|| {});
}

/// `spawn_check_if_due`, and `done` runs once that check has exited (the Linux tray re-reads `tray_label` then).
/// Not due / couldn't start = `done` never runs.
pub fn spawn_check_if_due_then(done: impl FnOnce() + Send + 'static) {
    if !due(CHECK_EVERY_SECS) {
        return;
    }
    // mark it as started now, so a slow / failing check isn't started again on the next call
    let mut s = read();
    s.checked = now();
    let _ = write(&s);
    spawn_settings("--check-update", done);
}

/// Overlay tray click: open the settings window and install the known update there.
pub fn spawn_install() {
    spawn_settings("--update", || {});
}

/// Starts `aimdot-settings <arg>` and waits for it on a small thread, so a finished one doesn't stay behind as a
/// zombie ("<defunct>") under the overlay on Linux (13 Nov 2026); then runs `done`.
fn spawn_settings(arg: &str, done: impl FnOnce() + Send + 'static) {
    let Ok(mut child) = std::process::Command::new(crate::paths::sibling_exe(crate::SETTINGS_EXE)).arg(arg).spawn() else {
        return;
    };
    let reaper = std::thread::Builder::new().name("update-wait".into()).stack_size(64 * 1024).spawn(move || {
        let _ = child.wait();
        done();
    });
    if let Err(e) = reaper {
        crate::log::line("update", &format!("can't wait for aimdot-settings {arg}: {e}"));
    }
}

// ----- an update on Windows that looks like a restart (updswap.rs) -----

/// The new overlay started by an update: wait until the old one has quit instead of only waking it
const REPLACE_ENV: &str = "AIMDOT_REPLACE";
/// the file the new overlay leaves as its first sign (updswap.rs `HERE`)
const SIGN_ENV: &str = "AIMDOT_SIGN";
pub const APP: crate::updswap::App = crate::updswap::App { name: "Aimdot", exe: "aimdot.exe", others: &["aimdot-settings.exe"] };

/// The folder Aimdot-Setup.exe installed this copy into (Windows)
pub fn installed() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    (cfg!(windows) && dir.join("uninstall.exe").exists()).then_some(dir)
}

/// The overlay's start: an exchange of the files that a power cut ended in the middle, and what the version before left behind
pub fn mend() {
    let Some(dir) = installed() else { return };
    if let Some(said) = crate::updswap::mend(&dir) {
        crate::log::line("update", &said);
        crate::updswap::listed(&APP, crate::VERSION);
    }
    crate::updswap::clean(&dir, None);
}

/// The new overlay's start: `sign` is the file that says it got this far
pub fn new_overlay(dir: &std::path::Path, sign: &std::path::Path) -> std::process::Command {
    let mut c = std::process::Command::new(dir.join(APP.exe));
    c.arg("--tray").env(REPLACE_ENV, "1").env(SIGN_ENV, sign);
    c
}

/// In the new overlay: leaves the sign. true = an update started it, so the old one is about to quit
pub fn say_here() -> bool {
    if let Some(sign) = std::env::var_os(SIGN_ENV) {
        std::env::remove_var(SIGN_ENV);
        let _ = std::fs::write(sign, "1");
    }
    let replaces = std::env::var_os(REPLACE_ENV).is_some();
    std::env::remove_var(REPLACE_ENV);
    replaces
}

/// `"swap": false` in the server's answer: this version goes the old way
pub fn swap_off(body: &str) -> bool {
    body.replace([' ', '\n'], "").contains("\"swap\":false")
}

/// The string value of `"key": "..."` in a flat JSON object (the server's answer; no JSON crate in core).
pub fn json_str(body: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let mut rest = &body[body.find(&pat)? + pat.len()..];
    rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let mut it = rest.strip_prefix('"')?.chars();
    let mut o = String::new();
    loop {
        match it.next()? {
            '"' => return Some(o),
            '\\' => match it.next()? {
                'n' => o.push('\n'),
                't' => o.push('\t'),
                'r' => {}
                'u' => {
                    let h: String = (0..4).filter_map(|_| it.next()).collect();
                    let c = u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('\u{fffd}');
                    o.push(c);
                }
                x => o.push(x),
            },
            c => o.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_can_send_a_version_the_old_way() {
        assert!(swap_off(r#"{"version": "2.0.0", "swap": false, "url": "x"}"#));
        assert!(!swap_off(r#"{"version":"2.0.0","swap":true}"#) && !swap_off(r#"{"version":"2.0.0"}"#));
        assert!(!swap_off(r#"{"notes":"we wrote \"swap\":false here"}"#), "a sentence in the notes");
    }

    #[test]
    fn versions() {
        assert!(ver_gt("0.1.10", "0.1.9"));
        assert!(ver_gt("1.0.0", "0.9.99"));
        assert!(!ver_gt("0.1.3", "0.1.3"));
        assert!(!ver_gt("0.1.2", "0.1.3"));
        assert!(ver_gt("v0.2.0", "0.1.3-dev"));
        // test builds named after their Stable (24 Nov 2026)
        assert!(ver_gt("1.0.8-beta.1", "1.0.7"));
        assert!(ver_gt("1.0.8", "1.0.8-dev.9"));
        assert!(ver_gt("1.0.8-dev.2", "1.0.8-beta.1"));
        assert!(ver_gt("1.0.9-dev.1", "1.0.8"));
        assert!(!ver_gt("1.0.8-dev.1", "1.0.8"));
        assert!(!ver_gt("1.0.7", "1.0.8-beta.1"));
    }

    #[test]
    fn json_fields() {
        let b = r#"{"version":"0.1.7","notes":"Line one\nsaid \"hi\" \u00e9","pub_date":"2026-11-10T20:00:00Z","url":"https://github.com/Resister0/aimdot/releases/download/latest/Aimdot-Setup.exe","signature":"dW50cnVzdGVk"}"#;
        assert_eq!(json_str(b, "version").as_deref(), Some("0.1.7"));
        assert_eq!(json_str(b, "notes").as_deref(), Some("Line one\nsaid \"hi\" é"));
        assert_eq!(json_str(b, "signature").as_deref(), Some("dW50cnVzdGVk"));
        assert_eq!(json_str(b, "missing"), None);
        assert_eq!(json_str(r#"{ "version" : "1.2.3" }"#, "version").as_deref(), Some("1.2.3"));
    }

    #[test]
    fn channels() {
        assert_eq!(parse_channel(""), ("stable".into(), "".into()));
        assert_eq!(parse_channel("channel=beta\ncode=abc\n"), ("beta".into(), "".into()));
        assert_eq!(parse_channel("channel=dev\ncode= abc123 \n"), ("dev".into(), "abc123".into()));
        assert_eq!(parse_channel("channel=nightly\n"), ("stable".into(), "".into()));
        let u = check_url_for("https://sonela.app/aimdot/update/", "1.0.7", "stable");
        assert_eq!(u, format!("https://sonela.app/aimdot/update/{}/{}/1.0.7", os(), arch()));
        assert!(check_url_for("https://x/u", "1.0.7", "beta").ends_with("/1.0.7?ch=beta"));
        assert!(check_url_for("https://x/u", "1.0.7", "dev").ends_with("/1.0.7?ch=dev"));
    }

    #[test]
    fn state_values_stay_on_one_line() {
        let notes = "a\\b\nc=d";
        let line = esc(notes);
        assert!(!line.contains('\n'));
        assert_eq!(unesc(&line), notes);
    }
}
