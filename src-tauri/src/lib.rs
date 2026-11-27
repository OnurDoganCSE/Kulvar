mod config;
mod discord;
#[doc(hidden)]
pub mod engine;
mod log;
mod probe;
mod win;

/// Process / registry identifier and display name.
pub const APP_ID: &str = "kulvar";
pub const APP_NAME: &str = "Kulvar";

#[doc(hidden)]
pub use probe::cli as probe_cli;

#[doc(hidden)]
pub fn log_null() -> log::Log {
    log::Log::null()
}

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use serde::Serialize;
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State, WindowEvent,
};

use config::{Config, Settings};
use engine::{
    desync::{self, Strategy},
    dns::Resolver,
    ProxyHandle, Shared, Stats, StatsSnapshot,
};
use log::{now_ms, Log, LogLine};
use probe::ProbeResult;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Serialize, Clone, Default)]
struct Health {
    ok: Option<bool>,
    /// Median of the last few successful checks (one slow check isn't news).
    latency_ms: Option<u64>,
    samples: u32,
    checked_at: Option<u64>,
    detail: String,
}

const LATENCY_SAMPLES: usize = 5;

pub struct App {
    cfg: Mutex<Config>,
    cfg_path: PathBuf,
    proxy: tokio::sync::Mutex<Option<ProxyHandle>>,
    running: AtomicBool,
    shared: Shared,
    probing: AtomicBool,
    health: Mutex<Health>,
    fails: AtomicU32,
    latencies: Mutex<std::collections::VecDeque<u64>>,
    /// Another DPI tool running at the same time (GoodbyeDPI, zapret...).
    conflict: Mutex<Option<String>>,
}

#[derive(Serialize)]
struct Snapshot {
    running: bool,
    port: Option<u16>,
    strategy: Strategy,
    stats: StatsSnapshot,
    health: Health,
    config: Config,
    discord: Option<discord::DiscordInfo>,
    discord_state: discord::RunState,
    probing: bool,
    probe_tests: u32,
    conflict: Option<String>,
    doh: &'static str,
    version: &'static str,
}

#[derive(Serialize, Clone)]
struct Tick {
    running: bool,
    stats: StatsSnapshot,
}

type AppState<'a> = State<'a, Arc<App>>;

impl App {
    fn save(&self) {
        let c = self.cfg.lock().unwrap().clone();
        if let Err(e) = config::save(&self.cfg_path, &c) {
            self.shared.log.error(format!("Ayarlar kaydedilemedi: {e:#}"));
        }
    }

    fn strategy(&self) -> Strategy {
        desync::by_id(&self.cfg.lock().unwrap().strategy_id)
    }

    async fn port(&self) -> Option<u16> {
        self.proxy.lock().await.as_ref().map(|h| h.port)
    }

    async fn connect(&self) -> anyhow::Result<u16> {
        let mut g = self.proxy.lock().await;
        if let Some(h) = g.as_ref() {
            return Ok(h.port);
        }
        let port = self.cfg.lock().unwrap().port;
        let strat = self.strategy();
        let h = match engine::start(port, strat.clone(), self.shared.clone()).await {
            Ok(h) => h,
            Err(e) => {
                self.shared.log.warn(format!("{e:#} — boş bir port kullanılıyor"));
                engine::start(0, strat.clone(), self.shared.clone()).await?
            }
        };
        let p = h.port;
        *g = Some(h);
        self.running.store(true, Ordering::Relaxed);
        self.fails.store(0, Ordering::Relaxed);
        self.shared.log.ok(format!("Yerel proxy hazır · 127.0.0.1:{p} · {}", strat.name));
        Ok(p)
    }

    async fn disconnect(&self) {
        if let Some(h) = self.proxy.lock().await.take() {
            h.shutdown().await;
            self.shared.log.info("Koruma kapatıldı");
        }
        self.running.store(false, Ordering::Relaxed);
        *self.health.lock().unwrap() = Health::default();
        self.latencies.lock().unwrap().clear();
    }

    /// Applies the configured strategy to the running proxy without dropping
    /// open connections (voice, gateway). New connections use it immediately.
    async fn apply_strategy(&self) {
        if let Some(h) = self.proxy.lock().await.as_ref() {
            h.set_strategy(self.strategy());
        }
    }

    /// Full restart; only needed when the port changes. Drops open connections.
    async fn restart_if_running(&self) -> anyhow::Result<()> {
        let old = self.proxy.lock().await.take();
        if let Some(h) = old {
            h.shutdown().await;
            self.running.store(false, Ordering::Relaxed);
            self.connect().await?;
        }
        Ok(())
    }

    async fn snapshot(&self) -> Snapshot {
        let port = self.port().await;
        let discord = discord::find();
        let discord_state = discord.as_ref().map_or(discord::RunState::Closed, |d| discord::state(&d.exe_name, port));
        Snapshot {
            running: port.is_some(),
            port,
            strategy: self.strategy(),
            stats: self.shared.stats.snapshot(),
            health: self.health.lock().unwrap().clone(),
            config: self.cfg.lock().unwrap().clone(),
            discord,
            discord_state,
            probing: self.probing.load(Ordering::Relaxed),
            probe_tests: probe::TESTS,
            conflict: self.conflict.lock().unwrap().clone(),
            doh: self.shared.resolver.provider_name(),
            version: VERSION,
        }
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

async fn health_check(app: Arc<App>, handle: AppHandle) {
    let Some(port) = app.port().await else { return };
    let r = probe::health(port).await;
    if !app.running.load(Ordering::Relaxed) {
        return;
    }
    let h = {
        let mut h = app.health.lock().unwrap();
        match &r {
            Ok(ms) => {
                let mut l = app.latencies.lock().unwrap();
                l.push_back(*ms);
                while l.len() > LATENCY_SAMPLES {
                    l.pop_front();
                }
                let mut v: Vec<u64> = l.iter().copied().collect();
                v.sort_unstable();
                *h = Health { ok: Some(true), latency_ms: Some(v[v.len() / 2]), samples: v.len() as u32, checked_at: Some(now_ms()), detail: String::new() }
            }
            Err(e) => *h = Health { ok: Some(false), latency_ms: None, samples: 0, checked_at: Some(now_ms()), detail: e.to_string() },
        }
        h.clone()
    };
    let _ = handle.emit("health", &h);
    match r {
        Ok(_) => app.fails.store(0, Ordering::Relaxed),
        Err(e) => {
            let n = app.fails.fetch_add(1, Ordering::Relaxed) + 1;
            app.shared.log.warn(format!("Discord erişim kontrolü başarısız ({n}/3): {e}"));
            if n >= 3 {
                app.fails.store(0, Ordering::Relaxed);
                fallback(&app, &handle).await;
            }
        }
    }
}

/// Switches to the next strategy from the last scan's ranking.
async fn fallback(app: &Arc<App>, handle: &AppHandle) {
    let next = {
        let c = app.cfg.lock().unwrap();
        if !c.auto_fallback || c.ranked.len() < 2 {
            None
        } else {
            let pos = c.ranked.iter().position(|id| *id == c.strategy_id);
            let idx = pos.map_or(0, |p| (p + 1) % c.ranked.len());
            Some(c.ranked[idx].clone()).filter(|id| *id != c.strategy_id)
        }
    };
    let Some(id) = next else {
        app.shared.log.warn("Çalışan yedek strateji yok — Strateji sayfasından yeniden tara");
        notify(handle, "Discord'a erişilemiyor", "Kulvar'ın yöntemi bu hatta artık çalışmıyor. Kulvar'ı açıp yeniden tarama yap.");
        return;
    };
    app.cfg.lock().unwrap().strategy_id = id.clone();
    app.save();
    app.shared.log.warn(format!("Yedek stratejiye geçiliyor: {} (açık bağlantılar korunuyor)", desync::by_id(&id).name));
    notify(handle, "Yedek yönteme geçildi", &format!("Discord erişimi koptuğu için \"{}\" yöntemine geçildi. Açık bağlantılar korunuyor.", desync::by_id(&id).name));
    app.apply_strategy().await;
    let _ = handle.emit("state-changed", ());
}

fn spawn_health(app: &Arc<App>, handle: &AppHandle) {
    let (a, h) = (app.clone(), handle.clone());
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        health_check(a, h).await;
    });
}

async fn do_launch(app: &Arc<App>, force: bool) -> Result<&'static str, String> {
    let info = discord::find().ok_or("Discord kurulumu bulunamadı (%LOCALAPPDATA%\\Discord)")?;
    let port = app.connect().await.map_err(err)?;
    let exe_name = info.exe_name.clone();
    let state = tokio::task::spawn_blocking({
        let n = exe_name.clone();
        move || discord::state(&n, Some(port))
    })
    .await
    .unwrap_or(discord::RunState::Closed);
    if state == discord::RunState::Proxied {
        app.shared.log.info("Discord zaten korumalı olarak açık");
        return Ok("already");
    }
    if state == discord::RunState::Direct {
        if !force {
            return Ok("needs_restart");
        }
        app.shared.log.info(format!("{exe_name} kapatılıyor…"));
        let n = exe_name.clone();
        tokio::task::spawn_blocking(move || {
            discord::kill(&n);
            for _ in 0..30 {
                if !discord::is_running(&n) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        })
        .await
        .map_err(err)?;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if app.cfg.lock().unwrap().discord_fail_open {
        match discord::ensure_fail_open(&info) {
            Ok(true) => app.shared.log.info(format!(
                "Discord ayarı: güncelleme kontrolü {} sn içinde bitmezse kurulu sürüm açılacak",
                discord::DEADLINE_MS / 1000
            )),
            Ok(false) => {}
            Err(e) => app.shared.log.warn(format!("Discord ayarı yazılamadı: {e:#}")),
        }
    } else if let Ok(true) = discord::remove_fail_open(&info) {
        app.shared.log.info("Discord ayarındaki güncelleme süre sınırı kaldırıldı");
    }
    discord::launch(&info, port).map_err(err)?;
    app.shared.log.ok(format!("{} başlatıldı (v{}) · proxy 127.0.0.1:{port}", info.flavor, info.version));
    Ok("started")
}

// ───────────────────────── updates ─────────────────────────

#[derive(Serialize, Clone)]
struct UpdateInfo {
    version: String,
    notes: Option<String>,
}

async fn find_update(handle: &AppHandle) -> anyhow::Result<Option<tauri_plugin_updater::Update>> {
    use tauri_plugin_updater::UpdaterExt;
    Ok(handle.updater()?.check().await?)
}

/// Checks GitHub Releases shortly after start and then every 6 hours. Only
/// announces; installing waits for the user so a match is never interrupted.
fn spawn_update_check(app: Arc<App>, handle: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        let mut announced: Option<String> = None;
        loop {
            match find_update(&handle).await {
                Ok(Some(u)) if announced.as_deref() != Some(u.version.as_str()) => {
                    app.shared.log.info(format!("Yeni sürüm var: v{} — Panel'den güncelleyebilirsin", u.version));
                    let _ = handle.emit("update-available", UpdateInfo { version: u.version.clone(), notes: u.body.clone() });
                    notify(&handle, &format!("Kulvar v{} hazır", u.version), "Güncellemek için Kulvar'ı aç ve Panel'deki Güncelle düğmesine bas.");
                    announced = Some(u.version);
                }
                Ok(_) => {}
                Err(e) => app.shared.log.info(format!("Güncelleme denetlenemedi: {e}")),
            }
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
}

#[tauri::command]
async fn check_update(handle: AppHandle) -> Result<Option<UpdateInfo>, String> {
    let u = find_update(&handle).await.map_err(err)?;
    Ok(u.map(|u| UpdateInfo { version: u.version, notes: u.body }))
}

#[tauri::command]
async fn install_update(app: AppState<'_>, handle: AppHandle) -> Result<(), String> {
    let u = find_update(&handle).await.map_err(err)?.ok_or("Yeni sürüm bulunamadı")?;
    app.shared.log.info(format!("v{} indiriliyor…", u.version));
    let h = handle.clone();
    let mut got = 0usize;
    u.download_and_install(
        move |chunk, total| {
            got += chunk;
            if let Some(t) = total.filter(|t| *t > 0) {
                let _ = h.emit("update-progress", (got as f64 / t as f64 * 100.0).round() as u32);
            }
        },
        || {},
    )
    .await
    .map_err(err)?;
    // On Windows the installer has already taken over; this covers the rest.
    handle.restart();
}

// ───────────────────────── commands ─────────────────────────

#[tauri::command]
async fn get_snapshot(app: AppState<'_>) -> Result<Snapshot, String> {
    Ok(app.snapshot().await)
}

#[tauri::command]
fn list_strategies() -> Vec<Strategy> {
    desync::presets()
}

#[tauri::command]
fn get_logs(app: AppState<'_>) -> Vec<LogLine> {
    app.shared.log.recent()
}

#[tauri::command]
async fn connect(app: AppState<'_>, handle: AppHandle) -> Result<Snapshot, String> {
    let a = app.inner().clone();
    a.connect().await.map_err(err)?;
    spawn_health(&a, &handle);
    Ok(a.snapshot().await)
}

#[tauri::command]
async fn disconnect(app: AppState<'_>) -> Result<Snapshot, String> {
    app.disconnect().await;
    Ok(app.snapshot().await)
}

#[tauri::command]
async fn set_strategy(app: AppState<'_>, handle: AppHandle, id: String) -> Result<Snapshot, String> {
    if !desync::exists(&id) {
        return Err(format!("bilinmeyen strateji: {id}"));
    }
    let a = app.inner().clone();
    a.cfg.lock().unwrap().strategy_id = id.clone();
    a.save();
    a.shared.log.info(format!("Strateji seçildi: {}", desync::by_id(&id).name));
    a.apply_strategy().await;
    if a.running.load(Ordering::Relaxed) {
        spawn_health(&a, &handle);
    }
    Ok(a.snapshot().await)
}

#[tauri::command]
async fn run_probe(app: AppState<'_>, handle: AppHandle) -> Result<Vec<ProbeResult>, String> {
    do_probe(app.inner(), &handle).await
}

/// Runs the full strategy scan, stores the ranking and applies the best one.
async fn do_probe(a: &Arc<App>, handle: &AppHandle) -> Result<Vec<ProbeResult>, String> {
    let a = a.clone();
    if a.probing.swap(true, Ordering::SeqCst) {
        return Err("Tarama zaten sürüyor".into());
    }
    a.shared.log.info("Otomatik tarama başladı…");
    let h = handle.clone();
    let (results, ranked) = probe::run(a.shared.resolver.clone(), move |ev| {
        let _ = h.emit("probe", ev);
    })
    .await;
    a.probing.store(false, Ordering::SeqCst);
    {
        let mut c = a.cfg.lock().unwrap();
        c.last_probe = results.clone();
        c.last_probe_at = Some(now_ms());
        c.probe_schema = probe::SCHEMA;
        if let Some(best) = ranked.first() {
            c.strategy_id = best.clone();
            c.first_run = false;
        }
        c.ranked = ranked.clone();
    }
    a.save();
    match ranked.first() {
        Some(best) => {
            let ok = results.iter().filter(|r| r.ok).count();
            a.shared.log.ok(format!("Tarama bitti: {ok}/{} yöntem çalışıyor · seçilen: {}", results.len(), desync::by_id(best).name));
            a.apply_strategy().await;
            if a.running.load(Ordering::Relaxed) {
                spawn_health(&a, handle);
            }
        }
        None => a.shared.log.error("Tarama bitti: hiçbir yöntem Discord'a ulaşamadı"),
    }
    Ok(results)
}

#[tauri::command]
async fn launch_discord(app: AppState<'_>, handle: AppHandle, force: bool) -> Result<&'static str, String> {
    let a = app.inner().clone();
    let r = do_launch(&a, force).await;
    if let Err(e) = &r {
        a.shared.log.error(e.clone());
    }
    spawn_health(&a, &handle);
    r
}

#[tauri::command]
async fn save_settings(app: AppState<'_>, settings: Settings) -> Result<Snapshot, String> {
    let a = app.inner().clone();
    if settings.port != 0 && settings.port < 1024 {
        return Err("Port 1024 ile 65535 arasında olmalı".into());
    }
    let (port_changed, autostart_changed, fail_open_off) = {
        let mut c = a.cfg.lock().unwrap();
        let pc = c.port != settings.port;
        let ac = c.start_with_windows != settings.start_with_windows;
        c.port = settings.port;
        c.auto_connect = settings.auto_connect;
        c.launch_discord_on_connect = settings.launch_discord_on_connect;
        c.start_with_windows = settings.start_with_windows;
        c.start_minimized = settings.start_minimized;
        c.auto_fallback = settings.auto_fallback;
        let fo_off = c.discord_fail_open && !settings.discord_fail_open;
        c.discord_fail_open = settings.discord_fail_open;
        c.guard_discord = settings.guard_discord;
        (pc, ac, fo_off)
    };
    // While Discord runs it may rewrite settings.json on exit; then the key is
    // removed on the next launch instead (see do_launch).
    if fail_open_off {
        if let Some(info) = discord::find().filter(|d| !discord::is_running(&d.exe_name)) {
            match discord::remove_fail_open(&info) {
                Ok(true) => a.shared.log.info("Discord ayarındaki güncelleme süre sınırı kaldırıldı"),
                Ok(false) => {}
                Err(e) => a.shared.log.warn(format!("Discord ayarı güncellenemedi: {e:#}")),
            }
        }
    }
    if autostart_changed {
        if let Err(e) = config::set_autostart(settings.start_with_windows) {
            a.cfg.lock().unwrap().start_with_windows = !settings.start_with_windows;
            a.shared.log.error(format!("{e:#}"));
        }
    }
    a.save();
    if port_changed {
        a.shared.log.info("Port değişti — Discord'u yeniden başlatman gerekiyor");
        a.restart_if_running().await.map_err(err)?;
    }
    Ok(a.snapshot().await)
}

#[tauri::command]
fn quit_app(handle: AppHandle) {
    handle.exit(0);
}

// ───────────────────────── setup ─────────────────────────

fn build_tray(app: &tauri::App, state: Arc<App>) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Kulvar'ı göster", true, None::<&str>)?;
    let toggle = MenuItem::with_id(app, "toggle", "Bağlan / Bağlantıyı kes", true, None::<&str>)?;
    let launch = MenuItem::with_id(app, "discord", "Discord'u başlat", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Çıkış", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &toggle, &launch, &sep, &quit])?;

    TrayIconBuilder::with_id("main")
        .icon(tray_icon(TrayState::Off))
        .tooltip(APP_NAME)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, ev| {
            let state = state.clone();
            let handle = app.clone();
            match ev.id.as_ref() {
                "show" => show_main(app),
                "quit" => app.exit(0),
                "toggle" => {
                    tauri::async_runtime::spawn(async move {
                        if state.running.load(Ordering::Relaxed) {
                            state.disconnect().await;
                        } else if let Err(e) = state.connect().await {
                            state.shared.log.error(format!("{e:#}"));
                        } else {
                            spawn_health(&state, &handle);
                        }
                        let _ = handle.emit("state-changed", ());
                    });
                }
                "discord" => {
                    tauri::async_runtime::spawn(async move {
                        match do_launch(&state, false).await {
                            Ok("needs_restart") => {
                                show_main(&handle);
                                let _ = handle.emit("ask-restart-discord", ());
                            }
                            Ok(_) => spawn_health(&state, &handle),
                            Err(e) => state.shared.log.error(e),
                        }
                        let _ = handle.emit("state-changed", ());
                    });
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, ev| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

/// Builds before the rename stored settings under the old identifier.
fn migrate_old_config(new: &std::path::Path) {
    if new.exists() {
        return;
    }
    let Some(old) = new.parent().and_then(|d| d.parent()).map(|p| p.join("com.discordns.app").join("config.json")) else { return };
    if old.exists() {
        if let Some(dir) = new.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::copy(&old, new);
    }
}

/// First run (or no working method on record): find the best method before
/// anything else, retrying with backoff (e.g. no internet yet) until one works.
/// Then connect and get Discord onto the line.
async fn startup(st: Arc<App>, handle: AppHandle, cfg: Config) {
    let first = cfg.first_run || cfg.ranked.is_empty();
    if first {
        // Give the window a moment to subscribe to scan progress.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        st.shared.log.info("İlk kurulum: hattın için en iyi yöntem otomatik aranıyor…");
        let mut wait = 15;
        loop {
            let found = do_probe(&st, &handle).await.is_ok() && !st.cfg.lock().unwrap().ranked.is_empty();
            let _ = handle.emit("state-changed", ());
            if found {
                break;
            }
            st.shared.log.warn(format!("Çalışan yöntem bulunamadı — internet bağlantını kontrol et; {wait} sn sonra yeniden denenecek"));
            if wait == 15 {
                notify(&handle, "Çalışan yöntem bulunamadı", "İnternet bağlantını kontrol et. Kulvar kendisi yeniden denemeye devam ediyor.");
            }
            tokio::time::sleep(Duration::from_secs(wait)).await;
            wait = (wait * 2).min(300);
        }
    }
    if !(cfg.auto_connect || first) {
        return;
    }
    match st.connect().await {
        Ok(port) => {
            spawn_health(&st, &handle);
            let info = discord::find();
            let state = info.as_ref().map_or(discord::RunState::Closed, |d| discord::state(&d.exe_name, Some(port)));
            if state == discord::RunState::Direct {
                // Opened before Kulvar (or before the scan finished): it can't connect as is.
                st.shared.log.info("Discord korumasız açık — korumalı kullanmak için yeniden başlatılmalı");
                show_main(&handle);
                let _ = handle.emit("ask-restart-discord", ());
            } else if cfg.launch_discord_on_connect || (first && info.is_some() && state == discord::RunState::Closed) {
                match do_launch(&st, false).await {
                    Ok(_) => spawn_health(&st, &handle),
                    Err(e) => st.shared.log.error(e),
                }
            }
        }
        Err(e) => st.shared.log.error(format!("{e:#}")),
    }
    let _ = handle.emit("state-changed", ());
}

/// Discord started from its own shortcut, its autostart entry or its
/// self-update relaunch comes up without our proxy flag and can't connect.
/// When a Discord that wasn't there before shows up unprotected while the line
/// is open, restart it through the proxy. A Discord that was already running
/// when the line opened is left to the user (UI offers a restart) — except at
/// app start, where the initial `Closed` makes a racing autostart count as new.
fn spawn_guard(app: Arc<App>, handle: AppHandle) {
    use discord::RunState;
    tauri::async_runtime::spawn(async move {
        let mut prev = RunState::Closed;
        let mut recent: Vec<std::time::Instant> = Vec::new();
        loop {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let port = app.port().await;
            let now = tokio::task::spawn_blocking(move || discord::find().map(|d| discord::state(&d.exe_name, port)))
                .await
                .ok()
                .flatten()
                .unwrap_or(RunState::Closed);
            let guard = app.cfg.lock().unwrap().guard_discord;
            if prev == RunState::Closed && now == RunState::Direct && port.is_some() && guard {
                recent.retain(|t| t.elapsed() < Duration::from_secs(300));
                if recent.len() >= 3 {
                    app.shared.log.warn("Discord korumasız açılmaya devam ediyor — otomatik yeniden başlatma 5 dk durduruldu");
                } else {
                    recent.push(std::time::Instant::now());
                    app.shared.log.warn("Discord korumasız açıldı (kısayol veya kendi güncellemesi) — korumalı yeniden başlatılıyor");
                    notify(&handle, "Discord korumalı yeniden açılıyor", "Discord Kulvar'ın dışından açıldığı için bağlanamazdı; birkaç saniye içinde korumalı olarak yeniden açılacak.");
                    // Let a just-started Discord settle so the kill is clean.
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    match do_launch(&app, true).await {
                        Ok(_) => spawn_health(&app, &handle),
                        Err(e) => app.shared.log.error(e),
                    }
                    let _ = handle.emit("state-changed", ());
                    prev = RunState::Proxied;
                    continue;
                }
            }
            if now != prev {
                let _ = handle.emit("state-changed", ());
            }
            prev = now;
        }
    });
}

/// Windows toast, only when the window isn't in front (otherwise the UI says it).
fn notify(handle: &AppHandle, title: &str, body: &str) {
    use tauri_plugin_notification::NotificationExt;
    let in_front = handle
        .get_webview_window("main")
        .is_some_and(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false));
    if !in_front {
        let _ = handle.notification().builder().title(title).body(body).show();
    }
}

/// Other DPI tools that rewrite the same packets; running both gives
/// unpredictable results.
const CONFLICTS: &[(&str, &str)] = &[("goodbyedpi.exe", "GoodbyeDPI"), ("winws.exe", "Zapret"), ("byedpi.exe", "ByeDPI"), ("ciadpi.exe", "ByeDPI")];

fn detect_conflict() -> Option<String> {
    CONFLICTS.iter().find(|(exe, _)| !win::pids(exe).is_empty()).map(|(_, name)| name.to_string())
}

/// Address of the interface the default route uses (no packet is sent).
fn route_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("1.1.1.1:53").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

/// Watches for (a) a different network (Wi-Fi to phone hotspot, another ISP)
/// and re-validates the method there, rescanning if it no longer works, and
/// (b) conflicting DPI tools.
fn spawn_watchers(app: Arc<App>, handle: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut net = tokio::task::spawn_blocking(route_ip).await.ok().flatten();
        let mut tick = 0u64;
        loop {
            if tick % 3 == 0 {
                let found = tokio::task::spawn_blocking(detect_conflict).await.ok().flatten();
                let prev = std::mem::replace(&mut *app.conflict.lock().unwrap(), found.clone());
                if found != prev {
                    if let Some(name) = &found {
                        app.shared.log.warn(format!("{name} açık — Kulvar ile aynı anda çalışması Discord bağlantısını bozabilir; kapatman önerilir"));
                        notify(&handle, &format!("{name} açık"), &format!("{name} ile Kulvar aynı anda çalışınca Discord bağlantısı bozulabilir. {name} programını kapatman önerilir."));
                    } else if let Some(name) = prev {
                        app.shared.log.ok(format!("{name} kapandı"));
                    }
                    let _ = handle.emit("state-changed", ());
                }
            }
            tick += 1;
            tokio::time::sleep(Duration::from_secs(10)).await;

            let now = tokio::task::spawn_blocking(route_ip).await.ok().flatten();
            let Some(now) = now else { continue }; // offline: keep the last network
            if net == Some(now) {
                continue;
            }
            let first_seen = net.is_none();
            net = Some(now);
            if first_seen || !app.running.load(Ordering::Relaxed) {
                continue;
            }
            app.shared.log.info("Ağ değişti — Discord erişimi yeniden kontrol ediliyor");
            app.latencies.lock().unwrap().clear();
            tokio::time::sleep(Duration::from_secs(5)).await; // let DHCP/DNS settle
            health_check(app.clone(), handle.clone()).await;
            let failed = app.health.lock().unwrap().ok == Some(false);
            if failed && !app.probing.load(Ordering::Relaxed) {
                app.shared.log.warn("Bu ağda mevcut yöntem çalışmıyor — yeniden taranıyor");
                let before = app.cfg.lock().unwrap().strategy_id.clone();
                let _ = do_probe(&app, &handle).await;
                let (after, none) = {
                    let c = app.cfg.lock().unwrap();
                    (c.strategy_id.clone(), c.ranked.is_empty())
                };
                if none {
                    notify(&handle, "Bu ağda Discord'a erişilemiyor", "Yeni ağda çalışan bir yöntem bulunamadı. İnternet bağlantını kontrol et.");
                } else if after != before {
                    notify(&handle, "Yeni ağa uyum sağlandı", &format!("Bu ağ için \"{}\" yöntemi seçildi.", desync::by_id(&after).name));
                }
                let _ = handle.emit("state-changed", ());
            }
        }
    });
}

/// `kulvar.exe --cleanup`, run by the uninstaller: undo everything Kulvar
/// changed outside its own folder.
pub fn cleanup() {
    let _ = win::set_run_value(APP_ID, None);
    let _ = win::set_run_value("discordns", None);
    discord::remove_fail_open_everywhere();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrayState {
    Off,
    On,
    Problem,
}

fn tray_icon(s: TrayState) -> tauri::image::Image<'static> {
    let bytes: &'static [u8] = match s {
        TrayState::Off => include_bytes!("../icons/tray-off.png"),
        TrayState::On => include_bytes!("../icons/tray-on.png"),
        TrayState::Problem => include_bytes!("../icons/tray-error.png"),
    };
    tauri::image::Image::from_bytes(bytes).expect("tray icon")
}

fn set_tray(handle: &AppHandle, s: TrayState) {
    if let Some(tray) = handle.tray_by_id("main") {
        let _ = tray.set_icon(Some(tray_icon(s)));
        let tip = match s {
            TrayState::Off => format!("{APP_NAME} · kapalı"),
            TrayState::On => format!("{APP_NAME} · açık"),
            TrayState::Problem => format!("{APP_NAME} · erişim sorunu"),
        };
        let _ = tray.set_tooltip(Some(tip));
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app)))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            let cfg_path = app.path().app_config_dir()?.join("config.json");
            migrate_old_config(&cfg_path);
            let cfg = config::load(&cfg_path);
            let log = Log::new();
            log.attach(app.handle().clone());
            let shared = Shared { resolver: Arc::new(Resolver::new()?), stats: Arc::new(Stats::default()), log: log.clone() };
            let state = Arc::new(App {
                cfg: Mutex::new(cfg.clone()),
                cfg_path,
                proxy: tokio::sync::Mutex::new(None),
                running: AtomicBool::new(false),
                shared,
                probing: AtomicBool::new(false),
                health: Mutex::new(Health::default()),
                fails: AtomicU32::new(0),
                latencies: Mutex::new(Default::default()),
                conflict: Mutex::new(None),
            });
            app.manage(state.clone());
            build_tray(app, state.clone())?;

            let minimized = std::env::args().any(|a| a == "--minimized") || cfg.start_minimized;
            if !minimized {
                show_main(app.handle());
            }
            log.info(format!("{APP_NAME} v{VERSION} başlatıldı"));
            if cfg.start_with_windows {
                // Keeps the Run entry pointing at the current exe (and app name).
                if let Err(e) = config::set_autostart(true) {
                    log.warn(format!("{e:#}"));
                }
            }

            let handle = app.handle().clone();
            let st = state.clone();
            tauri::async_runtime::spawn(async move {
                tauri::async_runtime::spawn(startup(st.clone(), handle.clone(), cfg.clone()));
                spawn_guard(st.clone(), handle.clone());
                spawn_update_check(st.clone(), handle.clone());
                spawn_watchers(st.clone(), handle.clone());
                let mut tick: u64 = 0;
                let mut tray = TrayState::Off;
                set_tray(&handle, tray);
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    tick += 1;
                    let running = st.running.load(Ordering::Relaxed);
                    let want = match (running, st.health.lock().unwrap().ok) {
                        (false, _) => TrayState::Off,
                        (true, Some(false)) => TrayState::Problem,
                        (true, _) => TrayState::On,
                    };
                    if want != tray {
                        tray = want;
                        set_tray(&handle, tray);
                    }
                    let _ = handle.emit("stats", Tick { running, stats: st.shared.stats.snapshot() });
                    if running && tick % 30 == 0 {
                        health_check(st.clone(), handle.clone()).await;
                    }
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            list_strategies,
            get_logs,
            connect,
            disconnect,
            set_strategy,
            run_probe,
            launch_discord,
            save_settings,
            quit_app,
            check_update,
            install_update
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
