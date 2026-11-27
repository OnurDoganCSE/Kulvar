use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{engine::desync, probe::{self, ProbeResult}, win};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub port: u16,
    pub strategy_id: String,
    pub auto_connect: bool,
    pub launch_discord_on_connect: bool,
    pub start_with_windows: bool,
    pub start_minimized: bool,
    pub auto_fallback: bool,
    pub discord_fail_open: bool,
    /// Restart Discord through the proxy when it is opened some other way.
    pub guard_discord: bool,
    pub ranked: Vec<String>,
    pub last_probe: Vec<ProbeResult>,
    pub last_probe_at: Option<u64>,
    /// Scan results from an older test set are discarded (field default 0).
    #[serde(default)]
    pub probe_schema: u32,
    pub first_run: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            port: 47120,
            strategy_id: desync::DEFAULT_ID.into(),
            auto_connect: true,
            launch_discord_on_connect: false,
            start_with_windows: false,
            start_minimized: false,
            auto_fallback: true,
            discord_fail_open: true,
            guard_discord: true,
            ranked: vec![],
            last_probe: vec![],
            last_probe_at: None,
            probe_schema: probe::SCHEMA,
            first_run: true,
        }
    }
}

#[derive(Deserialize, Debug)]
pub struct Settings {
    pub port: u16,
    pub auto_connect: bool,
    pub launch_discord_on_connect: bool,
    pub start_with_windows: bool,
    pub start_minimized: bool,
    pub auto_fallback: bool,
    pub discord_fail_open: bool,
    pub guard_discord: bool,
}

pub fn load(path: &Path) -> Config {
    let mut c: Config = std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if !desync::exists(&c.strategy_id) {
        c.strategy_id = desync::DEFAULT_ID.into();
    }
    let n = desync::presets().len();
    if c.probe_schema != probe::SCHEMA || (!c.last_probe.is_empty() && c.last_probe.len() != n) {
        c.last_probe.clear();
        c.ranked.clear();
        c.last_probe_at = None;
        c.probe_schema = probe::SCHEMA;
    }
    c
}

pub fn save(path: &Path, c: &Config) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(c)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

/// Per-user autostart entry (HKCU Run, no admin needed).
pub fn set_autostart(enable: bool) -> Result<()> {
    // Value written by builds from before the rename.
    let _ = win::set_run_value("discordns", None);
    if enable {
        let exe = std::env::current_exe()?;
        win::set_run_value(crate::APP_ID, Some(&format!("\"{}\" --minimized", exe.display())))
    } else {
        win::set_run_value(crate::APP_ID, None)
    }
}
