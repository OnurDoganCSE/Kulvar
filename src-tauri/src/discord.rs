//! Finds the Discord install and launches it pointed at the local proxy.
//! Discord's program files are never modified and nothing is injected; the only
//! write is one documented key in Discord's user settings.json (opt-out).

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::win;

#[derive(Serialize, Clone)]
pub struct DiscordInfo {
    pub flavor: String,
    pub exe_name: String,
    pub exe: String,
    pub version: String,
}

pub fn find() -> Option<DiscordInfo> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    for (dir, exe) in [("Discord", "Discord.exe"), ("DiscordPTB", "DiscordPTB.exe"), ("DiscordCanary", "DiscordCanary.exe")] {
        let root = Path::new(&local).join(dir);
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        let mut best: Option<(Vec<u32>, PathBuf, String)> = None;
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some(v) = name.strip_prefix("app-") else { continue };
            let p = e.path().join(exe);
            if !p.exists() {
                continue;
            }
            let key: Vec<u32> = v.split('.').map(|x| x.parse().unwrap_or(0)).collect();
            if best.as_ref().is_none_or(|b| key > b.0) {
                best = Some((key, p, v.to_string()));
            }
        }
        if let Some((_, p, v)) = best {
            return Some(DiscordInfo { flavor: dir.into(), exe_name: exe.into(), exe: p.display().to_string(), version: v });
        }
    }
    None
}

/// Is Discord running, and was it started through our proxy on `port`?
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Closed,
    /// Running with `--proxy-server` pointing at our current port.
    Proxied,
    /// Running without our proxy (or with a stale port) — needs a restart.
    Direct,
}

pub fn proxy_flag(port: u16) -> String {
    format!("--proxy-server=socks5://127.0.0.1:{port}")
}

/// Checks the main (browser) process's command line; Chromium child
/// processes carry `--type=` and don't repeat the proxy flag.
pub fn state(exe_name: &str, port: Option<u16>) -> RunState {
    let pids = win::pids(exe_name);
    if pids.is_empty() {
        return RunState::Closed;
    }
    let Some(port) = port else { return RunState::Direct };
    let flag = proxy_flag(port);
    let proxied = pids
        .iter()
        .filter_map(|&p| win::cmdline(p))
        .filter(|c| !c.contains("--type="))
        .any(|c| c.split_whitespace().any(|a| a.trim_matches('"') == flag));
    if proxied { RunState::Proxied } else { RunState::Direct }
}

pub fn is_running(exe_name: &str) -> bool {
    !win::pids(exe_name).is_empty()
}

/// Ends Discord's processes (Discord's own close button only hides it to the
/// tray, so there is no gentler way to make it pick up the proxy flag).
pub fn kill(exe_name: &str) {
    for pid in win::pids(exe_name) {
        win::terminate(pid);
    }
}

pub fn launch(info: &DiscordInfo, port: u16) -> Result<()> {
    use std::{os::windows::process::CommandExt, process::Stdio};
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let exe = PathBuf::from(&info.exe);
    let dir = exe.parent().context("Discord klasörü bulunamadı")?.to_path_buf();
    // Discord must outlive us: if we sit in a kill-on-close job (dev runner,
    // some launchers) try to break away; fall back if the job forbids it.
    let spawn = |flags: u32| {
        // Chromium side uses the flag; the env vars cover Discord's native updater.
        Command::new(&exe)
            .arg(proxy_flag(port))
            .env("HTTPS_PROXY", format!("http://127.0.0.1:{port}"))
            .env("HTTP_PROXY", format!("http://127.0.0.1:{port}"))
            .env("ALL_PROXY", format!("socks5h://127.0.0.1:{port}"))
            .env_remove("NO_PROXY")
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    spawn(base | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| spawn(base)).context("Discord başlatılamadı")?;
    Ok(())
}

/// Discord's own settings key: once this many ms pass without a successful
/// update check, the splash screen "fails open" and starts the installed build.
pub const DEADLINE_KEY: &str = "DESKTOP_TTI_UPDATE_CHECK_DEADLINE_MS";
pub const DEADLINE_MS: u64 = 8000;

fn settings_path(info: &DiscordInfo) -> Option<PathBuf> {
    let roaming = std::env::var_os("APPDATA")?;
    Some(Path::new(&roaming).join(info.flavor.to_lowercase()).join("settings.json"))
}

fn read_settings(path: &Path) -> Result<serde_json::Map<String, serde_json::Value>> {
    match std::fs::read_to_string(path) {
        Ok(s) if !s.trim().is_empty() => match serde_json::from_str::<serde_json::Value>(&s)? {
            serde_json::Value::Object(m) => Ok(m),
            _ => anyhow::bail!("settings.json bir nesne değil"),
        },
        Ok(_) => Ok(Default::default()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(e) => Err(e.into()),
    }
}

fn write_settings(path: &Path, m: &serde_json::Map<String, serde_json::Value>) -> Result<()> {
    let backup = path.with_extension("json.kulvar.bak");
    // Builds before the rename kept their pristine backup under the old name.
    let old_backup = path.with_extension("json.discordns.bak");
    if path.exists() && !backup.exists() && !old_backup.exists() {
        std::fs::copy(path, &backup).context("settings.json yedeklenemedi")?;
    }
    let tmp = path.with_extension("json.kulvar.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(m)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Makes sure Discord won't wait forever on a blocked update check.
/// Returns true if the file was changed. Call only while Discord is closed.
pub fn ensure_fail_open(info: &DiscordInfo) -> Result<bool> {
    let path = settings_path(info).context("APPDATA bulunamadı")?;
    let mut m = read_settings(&path)?;
    if let Some(v) = m.get(DEADLINE_KEY).and_then(|v| v.as_u64()) {
        if v > 0 && v <= DEADLINE_MS {
            return Ok(false);
        }
    }
    m.insert(DEADLINE_KEY.into(), DEADLINE_MS.into());
    write_settings(&path, &m)?;
    Ok(true)
}

/// Removes the key again (when the user turns the option off).
pub fn remove_fail_open(info: &DiscordInfo) -> Result<bool> {
    let path = settings_path(info).context("APPDATA bulunamadı")?;
    let mut m = read_settings(&path)?;
    if m.shift_remove(DEADLINE_KEY).is_none() {
        return Ok(false);
    }
    write_settings(&path, &m)?;
    Ok(true)
}

/// Uninstall: drop our key (and our backups) from every Discord flavor's
/// settings.json, whether or not that flavor is still installed.
pub fn remove_fail_open_everywhere() {
    let Some(roaming) = std::env::var_os("APPDATA") else { return };
    for flavor in ["discord", "discordptb", "discordcanary"] {
        let path = Path::new(&roaming).join(flavor).join("settings.json");
        if let Ok(mut m) = read_settings(&path) {
            if m.shift_remove(DEADLINE_KEY).is_some() {
                let tmp = path.with_extension("json.kulvar.tmp");
                if serde_json::to_string_pretty(&m).ok().and_then(|j| std::fs::write(&tmp, j).ok()).is_some() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        }
        for ext in ["json.kulvar.bak", "json.discordns.bak"] {
            let _ = std::fs::remove_file(path.with_extension(ext));
        }
    }
}
