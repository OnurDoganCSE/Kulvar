import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

// ───────────────────────── types ─────────────────────────
type Strategy = { id: string; name: string; desc: string; tag: string; delay_ms: number };
type Stats = { active: number; total: number; desynced: number; up: number; down: number; failed: number; resets: number };
type Health = { ok: boolean | null; latency_ms: number | null; samples: number; checked_at: number | null; detail: string };
type ProbeResult = { id: string; ok: boolean; latency_ms: number | null; passed: number; total: number; detail: string };
type Config = {
  port: number;
  strategy_id: string;
  auto_connect: boolean;
  launch_discord_on_connect: boolean;
  start_with_windows: boolean;
  start_minimized: boolean;
  auto_fallback: boolean;
  discord_fail_open: boolean;
  guard_discord: boolean;
  ranked: string[];
  last_probe: ProbeResult[];
  last_probe_at: number | null;
  first_run: boolean;
};
type DiscordInfo = { flavor: string; exe_name: string; exe: string; version: string };
type Snapshot = {
  running: boolean;
  port: number | null;
  strategy: Strategy;
  stats: Stats;
  health: Health;
  config: Config;
  discord: DiscordInfo | null;
  discord_state: "closed" | "proxied" | "direct";
  probing: boolean;
  probe_tests: number;
  conflict: string | null;
  doh: string;
  version: string;
};
type LogLine = { ts: number; level: "info" | "ok" | "warn" | "error"; msg: string };
type ProbeEvent =
  | { phase: "start"; total: number }
  | { phase: "diagnose"; direct_ok: boolean; detail: string }
  | { phase: "testing"; id: string }
  | { phase: "result"; result: ProbeResult }
  | { phase: "done"; best: string | null };

// ───────────────────────── icons ─────────────────────────
const ICONS: Record<string, string> = {
  gauge: '<path d="m12 14 4-4"/><path d="M3.34 19a10 10 0 1 1 17.32 0"/>',
  layers: '<path d="m12 2 10 5-10 5L2 7z"/><path d="m2 17 10 5 10-5"/><path d="m2 12 10 5 10-5"/>',
  terminal: '<path d="m4 17 6-6-6-6"/><path d="M12 19h8"/>',
  sliders: '<path d="M4 21v-7M4 10V3M12 21v-9M12 8V3M20 21v-5M20 12V3M1 14h6M9 8h6M17 16h6"/>',
  shield: '<path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/><path d="m9 12 2 2 4-4"/>',
  power: '<path d="M12 2v10"/><path d="M18.4 6.6a9 9 0 1 1-12.77.04"/>',
  play: '<path d="M6 3l14 9-14 9z"/>',
  radar: '<path d="M19.07 4.93A10 10 0 0 0 6.99 3.34"/><path d="M4 6h.01"/><path d="M2.29 9.62A10 10 0 1 0 21.31 8.35"/><path d="M16.24 7.76A6 6 0 1 0 8.23 16.67"/><path d="M12 18h.01"/><path d="M17.99 11.66A6 6 0 0 1 15.77 16.67"/><circle cx="12" cy="12" r="2"/><path d="m13.41 10.59 5.66-5.66"/>',
  minus: '<path d="M5 12h14"/>',
  x: '<path d="M18 6 6 18M6 6l12 12"/>',
  activity: '<path d="M22 12h-4l-3 9L9 3l-3 9H2"/>',
  link: '<path d="M9 17H7A5 5 0 0 1 7 7h2"/><path d="M15 7h2a5 5 0 1 1 0 10h-2"/><path d="M8 12h8"/>',
  zap: '<path d="M13 2 3 14h9l-1 8 10-12h-9z"/>',
  arrows: '<path d="M7 17V3M3 7l4-4 4 4M17 7v14M21 17l-4 4-4-4"/>',
  chip: '<rect x="5" y="5" width="14" height="14" rx="2"/><path d="M9 1v4M15 1v4M9 19v4M15 19v4M1 9h4M1 15h4M19 9h4M19 15h4"/>',
  ban: '<circle cx="12" cy="12" r="9"/><path d="m5.7 5.7 12.6 12.6"/>',
  user: '<circle cx="12" cy="8" r="4"/><path d="M4 21a8 8 0 0 1 16 0"/>',
  filter: '<path d="M22 3H2l8 9.46V19l4 2v-8.54z"/>',
  copy: '<rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/>',
  check: '<path d="M20 6 9 17l-5-5"/>',
  alert: '<path d="M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/><path d="M12 9v4M12 17h.01"/>',
  loader: '<path d="M21 12a9 9 0 1 1-6.22-8.56"/>',
  circle: '<circle cx="12" cy="12" r="3"/>',
  download: '<path d="M12 3v12"/><path d="m7 10 5 5 5-5"/><path d="M5 21h14"/>',
};
const icon = (name: string) => `<svg class="i" viewBox="0 0 24 24">${ICONS[name] ?? ""}</svg>`;
function hydrateIcons(root: ParentNode = document) {
  root.querySelectorAll<HTMLElement>("[data-icon]").forEach((el) => {
    const svg = icon(el.dataset.icon!);
    if (el.tagName === "I") el.outerHTML = svg.replace('class="i"', `class="i ${el.className}"`);
    else el.insertAdjacentHTML("afterbegin", svg);
    el.removeAttribute("data-icon");
  });
}

// ───────────────────────── helpers ─────────────────────────
const $ = <T extends HTMLElement = HTMLElement>(sel: string) => document.querySelector(sel) as T;
const esc = (s: string) => s.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);

function fmtBytes(n: number): [string, string] {
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return [n >= 100 || i === 0 ? n.toFixed(0) : n.toFixed(1), u[i]];
}
const bytes = (n: number) => fmtBytes(n).join(" ");
const clock = (ts: number) => new Date(ts).toLocaleTimeString("tr-TR", { hour12: false });
function ago(ts: number | null): string {
  if (!ts) return "—";
  const s = Math.max(0, Math.round((Date.now() - ts) / 1000));
  if (s < 10) return "az önce";
  if (s < 60) return `${s} sn önce`;
  if (s < 3600) return `${Math.floor(s / 60)} dk önce`;
  if (s < 86400) return `${Math.floor(s / 3600)} sa önce`;
  return new Date(ts).toLocaleDateString("tr-TR");
}

function toast(msg: string, kind: "ok" | "error" | "info" = "info") {
  const el = document.createElement("div");
  el.className = `toast ${kind}`;
  el.innerHTML = icon(kind === "ok" ? "check" : kind === "error" ? "alert" : "circle") + `<span>${esc(msg)}</span>`;
  $("#toasts").append(el);
  setTimeout(() => { el.classList.add("leave"); setTimeout(() => el.remove(), 300); }, kind === "error" ? 6000 : 3500);
}

// ───────────────────────── state ─────────────────────────
let snap: Snapshot | null = null;
let strategies: Strategy[] = [];
let logs: LogLine[] = [];
let logFilter: "all" | "warn" = "all";
let connecting = false;
let launching = false;
const scan = { active: false, done: 0, total: 0, diag: "", directOk: null as boolean | null, live: {} as Record<string, ProbeResult | "testing"> };

async function refresh() {
  try {
    snap = await invoke<Snapshot>("get_snapshot");
    // A scan the app started by itself (first run) before we were listening.
    if (snap.probing && !scan.active) Object.assign(scan, { active: true, total: strategies.length });
    render();
  } catch (e) {
    toast(String(e), "error");
  }
}

// ───────────────────────── render ─────────────────────────
function render() {
  if (!snap) return;
  renderStatus();
  renderStats(snap.stats);
  renderHealth();
  renderStrategies();
  renderSettings();
}

function renderStatus() {
  const s = snap!;
  const state =
    connecting ? "connecting"
    : !s.running ? (scan.active ? "scanning" : "off")
    : s.health.ok === null ? "checking" : s.health.ok ? "on" : "warn";
  document.body.dataset.state = state === "scanning" ? "connecting" : state;
  const onSub =
    s.discord_state === "direct" ? "Hat açık ama Discord korumasız çalışıyor — yeniden başlat."
    : s.discord_state === "proxied" ? `Discord korumalı çalışıyor · ${s.strategy.name}`
    : `Hat açık · ${s.strategy.name} · Discord'u başlatabilirsin`;
  const [title, sub, tb] = {
    off: ["Bağlantı kapalı", "Başlatmak için güç düğmesine bas.", "Kapalı"],
    connecting: ["Bağlanıyor…", "Yerel proxy hazırlanıyor.", "Bağlanıyor"],
    scanning: [
      "Yöntem aranıyor…",
      `${s.config.first_run ? "İlk kurulum · " : ""}${scan.done}/${scan.total || strategies.length} yöntem denendi · ~20 sn, sonra otomatik bağlanır`,
      "Taranıyor",
    ],
    checking: ["Kontrol ediliyor…", "Discord sunucularına erişim test ediliyor.", "Kontrol"],
    on: ["Hat açık", onSub, "Açık"],
    warn: ["Erişim sorunu", s.health.detail || "Discord'a ulaşılamıyor", "Sorun var"],
  }[state];
  $("#status-title").textContent = title;
  $("#status-sub").textContent = sub;
  $("#tb-text").textContent = tb;
  $("#strategy-chip").textContent = s.strategy.name;
  $("#ver").textContent = `v${s.version}`;
  const cb = $("#conflict-banner");
  cb.classList.toggle("hidden", !s.conflict);
  if (s.conflict) {
    $("#conflict-title").textContent = `${s.conflict} açık`;
    $("#conflict-sub").textContent = `${s.conflict} ile Kulvar aynı anda çalışınca Discord bağlantısı bozulabilir. ${s.conflict} programını (veya servisini) kapatman önerilir.`;
  }
  // Only after a first-run scan came back empty (it retries by itself).
  $("#onboard").classList.toggle("hidden", !s.config.first_run || scan.active || !s.config.last_probe_at);

  const d = $<HTMLButtonElement>("#btn-discord");
  d.disabled = !s.discord || launching || s.discord_state === "proxied";
  d.querySelector("span")!.textContent =
    !s.discord ? "Discord bulunamadı"
    : launching ? "Başlatılıyor…"
    : s.discord_state === "proxied" ? "Discord korumalı açık"
    : s.discord_state === "direct" ? "Korumalı yeniden aç"
    : "Discord'u başlat";
  document.querySelectorAll<HTMLButtonElement>('[data-action="scan"]').forEach((b) => {
    b.disabled = scan.active;
    const label = b.querySelector("span");
    if (label) label.textContent = scan.active ? "Taranıyor…" : b.closest(".banner") ? "Şimdi tara" : "Otomatik tara";
  });
}

function renderStats(st: Stats) {
  $("#v-active").textContent = String(st.active);
  $("#f-total").textContent = `toplam ${st.total}${st.failed ? ` · ${st.failed} hata` : ""}`;
  $("#v-desync").textContent = String(st.desynced);
  const [v, u] = fmtBytes(st.up + st.down);
  $("#v-traffic").textContent = v;
  $("#u-traffic").textContent = u;
  $("#f-traffic").textContent = `↑ ${bytes(st.up)} · ↓ ${bytes(st.down)}`;
}

function renderHealth() {
  const s = snap!;
  const tile = $("#t-health");
  tile.classList.remove("good", "bad", "slow");
  if (!s.running || s.health.ok === null) {
    $("#v-health").textContent = "—";
    $("#u-health").textContent = "";
    $("#f-health").textContent = s.running ? "Ölçülüyor…" : "Bağlanınca ölçülür";
  } else if (s.health.ok) {
    const ms = s.health.latency_ms ?? 0;
    tile.classList.add(ms > 800 ? "slow" : "good");
    $("#v-health").textContent = String(ms);
    $("#u-health").textContent = "ms";
    const n = s.health.samples > 1 ? `son ${s.health.samples} ölçümün ortası · ` : "";
    $("#f-health").textContent = `${n}${ago(s.health.checked_at)} · oyun pingi değildir`;
    $("#f-health").title = ms > 800 ? "Yavaş: sürekli böyleyse Strateji sayfasından yeniden tara" : "";
  } else {
    tile.classList.add("bad");
    $("#v-health").textContent = "Yok";
    $("#u-health").textContent = "";
    $("#f-health").textContent = s.health.detail;
  }
}

function resultFor(id: string): ProbeResult | "testing" | undefined {
  if (scan.active || Object.keys(scan.live).length) return scan.live[id];
  return snap?.config.last_probe.find((r) => r.id === id);
}

function renderStrategies() {
  if (!snap) return;
  const cfg = snap.config;
  // diagnosis bar
  const diag = $("#diag");
  if (scan.active) {
    const pct = scan.total ? Math.round((scan.done / scan.total) * 100) : 0;
    diag.innerHTML = `${icon("radar")}<div class="progress"><i style="width:${pct}%"></i></div>
      <span><b>${scan.done}/${scan.total || "…"}</b> strateji · ${esc(scan.diag || "Doğrudan erişim test ediliyor…")}</span>`;
  } else if (cfg.last_probe_at) {
    const ok = cfg.last_probe.filter((r) => r.ok).length;
    diag.innerHTML = `${icon(ok ? "check" : "alert")}<span>Son tarama <b>${ago(cfg.last_probe_at)}</b> ·
      <span class="${ok ? "good" : "bad"}">${ok}/${cfg.last_probe.length} yöntem çalışıyor</span>${scan.diag ? ` · ${esc(scan.diag)}` : ""}</span>`;
  } else {
    diag.innerHTML = `${icon("radar")}<span>Henüz tarama yapılmadı. <b>Otomatik tara</b> ile hattına en uygun yöntemi bul.</span>`;
  }

  $("#probe-tests").textContent = String(snap.probe_tests);
  renderBest();
  const results = strategies.map((s) => resultFor(s.id));
  const lats = results.flatMap((r) => (r && r !== "testing" && r.ok && r.latency_ms ? [r.latency_ms] : []));
  const minLat = lats.length ? Math.min(...lats) : 1;
  $("#adv-count").textContent = `${strategies.length} yöntem${lats.length ? ` · ${lats.length} çalışıyor` : ""}`;
  $("#strat-list").innerHTML = strategies
    .map((s, i) => {
      const r = results[i];
      const active = s.id === snap!.strategy.id;
      const cls = r === "testing" ? "testing" : r ? (r.ok ? "ok" : "fail") : "";
      const st = r === "testing" ? icon("loader") : r ? icon(r.ok ? "check" : "x") : icon("circle");
      let metric = `<span class="muted">${scan.active ? "Sırada" : "Test edilmedi"}</span>`;
      if (r === "testing") metric = `<span>Test ediliyor…</span><div class="bar"><i style="width:30%;opacity:.4"></i></div>`;
      else if (r && r.ok) metric = `<span><b style="color:var(--text)">${r.latency_ms} ms</b> · ${r.passed}/${r.total} başarılı</span><div class="bar" title="Daha dolu = daha hızlı"><i style="width:${Math.max(8, (minLat / (r.latency_ms || minLat)) * 100)}%"></i></div>`;
      else if (r) metric = `<span class="fail-text" title="${esc(r.detail)}">Bu hatta çalışmıyor</span><span title="${esc(r.detail)}">${r.passed}/${r.total} · ${esc(r.detail || "başarısız")}</span>`;
      const rec = cfg.ranked[0] === s.id ? '<span class="badge">ÖNERİLEN</span>' : "";
      const act = active ? '<span class="on">AKTİF</span>' : `<button class="btn ghost sm" data-pick="${s.id}" ${scan.active ? "disabled" : ""}>Seç</button>`;
      return `<div class="srow ${cls} ${active ? "active" : ""}">
        <div class="s-status">${st}</div>
        <div class="s-main"><div class="s-title">${esc(s.name)} <span class="tag tag-${s.tag.toLowerCase()}">${esc(s.tag)}</span>${rec}</div>
        <div class="s-desc">${esc(s.desc)}</div></div>
        <div class="s-metric">${metric}</div>
        <div class="s-act">${act}</div></div>`;
    })
    .join("");
}

function renderBest() {
  const s = snap!;
  const el = $("#best");
  el.classList.remove("none");
  const cfg = s.config;
  if (scan.active || !cfg.last_probe_at) { el.innerHTML = ""; return; }
  const best = cfg.ranked[0];
  if (!best) {
    el.classList.add("none");
    el.innerHTML = `<div class="b-icon">${icon("alert")}</div><div class="b-main"><b>Çalışan yöntem bulunamadı</b>
      <span>İnternet bağlantını kontrol edip yeniden tara. Ayrıntılar Kayıtlar sayfasında.</span></div>`;
    return;
  }
  const r = cfg.last_probe.find((x) => x.id === best);
  const name = strategies.find((x) => x.id === best)?.name ?? best;
  const using = s.strategy.id === best;
  const ds = s.discord_state;
  const launchBtn = s.discord && ds !== "proxied"
    ? `<button class="btn primary sm" data-action="launch"${launching ? " disabled" : ""}>${icon("play")}<span>${ds === "direct" ? "Korumalı yeniden aç" : "Discord'u başlat"}</span></button>`
    : "";
  el.innerHTML = `<div class="b-icon">${icon("check")}</div><div class="b-main">
      <b>En uygun yöntem: ${esc(name)}</b>
      <span>${r ? `${r.passed}/${r.total} test geçti · ${r.latency_ms} ms yanıt · ` : ""}${using ? "şu an kullanılıyor" : "seçili değil"}</span></div>
    <div class="b-act">${using ? "" : `<button class="btn ghost sm" data-pick="${best}">Bunu kullan</button>`}${launchBtn}</div>`;
}

let settingsDirty = false;
function renderSettings() {
  if (!snap || settingsDirty) return;
  const c = snap.config as unknown as Record<string, unknown>;
  document.querySelectorAll<HTMLInputElement>("[data-setting]").forEach((el) => (el.checked = Boolean(c[el.dataset.setting!])));
  const port = $<HTMLInputElement>("#s-port");
  if (document.activeElement !== port) port.value = String(snap.config.port);
  const dsText = { closed: "", proxied: " · korumalı açık", direct: " · korumasız açık" }[snap.discord_state];
  $("#kv-discord").textContent = snap.discord ? `${snap.discord.flavor} v${snap.discord.version}${dsText}` : "Bulunamadı";
  $("#kv-discord").title = snap.discord?.exe ?? "";
  $("#kv-doh").textContent = `DNS-over-HTTPS · ${snap.doh}`;
  $("#kv-ver").textContent = `v${snap.version}`;
}

// ───────────────────────── logs ─────────────────────────
function logRow(l: LogLine, withLevel: boolean) {
  const lvl = { info: "BİLGİ", ok: "TAMAM", warn: "UYARI", error: "HATA" }[l.level];
  return withLevel
    ? `<div><time>${clock(l.ts)}</time><span class="lvl lv-${l.level}">${lvl}</span><span>${esc(l.msg)}</span></div>`
    : `<li><time>${clock(l.ts)}</time><span class="lv-${l.level}">${esc(l.msg)}</span></li>`;
}
const visible = (l: LogLine) => logFilter === "all" || l.level === "warn" || l.level === "error";

function renderLogs() {
  const el = $("#log-full");
  const rows = logs.filter(visible);
  el.innerHTML = rows.length ? rows.map((l) => logRow(l, true)).join("") : '<div class="empty">Kayıt yok.</div>';
  el.scrollTop = el.scrollHeight;
  renderFeed();
}
function renderFeed() {
  $("#feed").innerHTML = logs.slice(-9).reverse().map((l) => logRow(l, false)).join("");
}
function pushLog(l: LogLine) {
  logs.push(l);
  if (logs.length > 600) logs.shift();
  renderFeed();
  const el = $("#log-full");
  if (!visible(l)) return;
  el.querySelector(".empty")?.remove();
  const stick = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
  el.insertAdjacentHTML("beforeend", logRow(l, true));
  if (stick) el.scrollTop = el.scrollHeight;
}

// ───────────────────────── actions ─────────────────────────
function goto(page: string) {
  document.querySelectorAll(".nav").forEach((n) => n.classList.toggle("active", (n as HTMLElement).dataset.page === page));
  document.querySelectorAll(".page").forEach((p) => p.classList.toggle("active", p.id === `page-${page}`));
  if (page === "logs") renderLogs();
}

async function togglePower() {
  if (!snap || connecting) return;
  try {
    if (snap.running) {
      if (snap.discord_state === "proxied" || snap.stats.active > 0) {
        const ok = await ask({
          title: "Bağlantı kesilsin mi?",
          text: "Discord'un mesaj ve sesli sohbet bağlantıları bu hattan geçiyor; kapatırsan kopar ve Discord yeniden bağlanamaz.",
          ok: "Kapat",
        });
        if (!ok) return;
      }
      snap = await invoke<Snapshot>("disconnect");
    } else {
      connecting = true;
      renderStatus();
      snap = await invoke<Snapshot>("connect");
    }
  } catch (e) {
    toast(String(e), "error");
  } finally {
    connecting = false;
    render();
  }
}

async function launchDiscord(force = false): Promise<void> {
  if (launching) return;
  launching = true;
  render();
  let again = false;
  try {
    const r = await invoke<string>("launch_discord", { force });
    if (r === "needs_restart") again = true;
    else if (r === "already") toast("Discord zaten korumalı olarak açık", "info");
    else toast("Discord korumalı olarak başlatıldı", "ok");
  } catch (e) {
    toast(String(e), "error");
  } finally {
    launching = false;
  }
  await refresh();
  if (again && (await askRestart())) return launchDiscord(true);
}

const askRestart = () =>
  ask({
    title: "Discord yeniden başlatılsın mı?",
    text: "Discord şu an açık ama bu hattı kullanmıyor. Kulvar onu kapatıp korumalı olarak yeniden açacak; açık bir sesli sohbet varsa kısa süre kopar.",
    ok: "Yeniden başlat",
  });

// ───────────────────────── modal ─────────────────────────
type Ask = { title: string; text: string; ok: string; cancel?: string; info?: boolean };
let modalDone: ((v: boolean) => void) | null = null;
let modalReturn: HTMLElement | null = null;
function ask(o: Ask): Promise<boolean> {
  modalDone?.(false);
  $("#m-title").textContent = o.title;
  $("#m-text").textContent = o.text;
  $("#m-ok").textContent = o.ok;
  $("#m-cancel").textContent = o.cancel ?? "Vazgeç";
  $(".modal-card").classList.toggle("info", !!o.info);
  modalReturn = document.activeElement as HTMLElement | null;
  $("#modal").classList.remove("hidden");
  $<HTMLButtonElement>("#m-ok").focus();
  return new Promise((res) => (modalDone = res));
}
function closeModal(v: boolean) {
  $("#modal").classList.add("hidden");
  const done = modalDone;
  modalDone = null;
  modalReturn?.focus?.();
  done?.(v);
}

async function hideToTray() {
  if (!localStorage.getItem("trayNoticeSeen")) {
    localStorage.setItem("trayNoticeSeen", "1");
    const hide = await ask({
      title: "Kulvar tepside çalışmaya devam eder",
      text: "Pencereyi kapatınca Discord korunmaya devam eder; Kulvar'a saatin yanındaki simgeden ulaşabilirsin. Tamamen çıkmak için Ayarlar'daki Çık düğmesini kullan.",
      ok: "Tamam, gizle",
      cancel: "Tamamen çık",
      info: true,
    });
    if (!hide) return quitApp();
  }
  getCurrentWindow().hide();
}

async function quitApp() {
  if (snap?.running && (snap.discord_state === "proxied" || snap.stats.active > 0)) {
    const ok = await ask({
      title: "Kulvar kapatılsın mı?",
      text: "Koruma kapanır; Discord'un açık bağlantıları (sesli sohbet dahil) kopar.",
      ok: "Çık",
    });
    if (!ok) return;
  }
  invoke("quit_app");
}

async function runScan() {
  if (scan.active) return;
  goto("strategies");
  Object.assign(scan, { active: true, done: 0, total: strategies.length, diag: "", directOk: null, live: {} });
  render();
  try {
    const results = await invoke<ProbeResult[]>("run_probe");
    const ok = results.filter((r) => r.ok).length;
    await refresh();
    if (ok) toast(`${ok} yöntem çalışıyor · "${snap?.strategy.name}" seçildi`, "ok");
    else toast("Hiçbir strateji Discord'a ulaşamadı. Kayıtlara göz at.", "error");
  } catch (e) {
    toast(String(e), "error");
  } finally {
    scan.active = false;
    scan.live = {};
    render();
  }
}

async function pickStrategy(id: string) {
  try {
    snap = await invoke<Snapshot>("set_strategy", { id });
    render();
    toast(`Strateji: ${snap.strategy.name}`, "ok");
  } catch (e) {
    toast(String(e), "error");
  }
}

async function saveSettings() {
  if (!snap) return;
  const port = Math.trunc(Number($<HTMLInputElement>("#s-port").value));
  if (!(port >= 1024 && port <= 65535)) {
    settingsDirty = false;
    toast("Port 1024 ile 65535 arasında olmalı", "error");
    $<HTMLInputElement>("#s-port").value = String(snap.config.port);
    return;
  }
  const settings: Record<string, unknown> = { port };
  document.querySelectorAll<HTMLInputElement>("[data-setting]").forEach((el) => (settings[el.dataset.setting!] = el.checked));
  try {
    snap = await invoke<Snapshot>("save_settings", { settings });
    settingsDirty = false;
    render();
  } catch (e) {
    settingsDirty = false;
    toast(String(e), "error");
    refresh();
  }
}

// ───────────────────────── updates ─────────────────────────
type UpdateInfo = { version: string; notes: string | null };
let updating = false;

function showUpdate(u: UpdateInfo) {
  $("#update-title").textContent = `Yeni sürüm hazır: v${u.version}`;
  $("#update-banner").classList.remove("hidden");
}

async function checkUpdate() {
  try {
    const u = await invoke<UpdateInfo | null>("check_update");
    if (u) { showUpdate(u); goto("home"); }
    else toast("Kulvar güncel", "ok");
  } catch (e) {
    toast(`Güncelleme denetlenemedi: ${e}`, "error");
  }
}

async function installUpdate() {
  if (updating) return;
  const ok = await ask({
    title: "Kulvar güncellensin mi?",
    text: "Yeni sürüm indirilip kurulacak ve Kulvar kendini yeniden açacak. Bu birkaç saniye sürer; Discord'un bağlantısı (sesli sohbet dahil) bu arada kısa süre kopar ve sonra kendiliğinden geri gelir.",
    ok: "Güncelle",
  });
  if (!ok) return;
  updating = true;
  const btn = $<HTMLButtonElement>("#btn-update");
  btn.disabled = true;
  btn.querySelector("span")!.textContent = "İndiriliyor…";
  try {
    await invoke("install_update");
  } catch (e) {
    toast(`Güncelleme kurulamadı: ${e}`, "error");
    btn.disabled = false;
    btn.querySelector("span")!.textContent = "Güncelle";
    updating = false;
  }
}

// ───────────────────────── wiring ─────────────────────────
function wire() {
  const win = getCurrentWindow();
  $("#btn-min").onclick = () => win.minimize();
  $("#btn-close").onclick = hideToTray;
  $("#btn-quit").onclick = quitApp;
  $("#btn-update").onclick = installUpdate;
  $("#btn-check-update").onclick = checkUpdate;

  document.querySelectorAll<HTMLElement>(".nav").forEach((n) => (n.onclick = () => goto(n.dataset.page!)));
  document.addEventListener("click", (e) => {
    const t = e.target as HTMLElement;
    const go = t.closest<HTMLElement>("[data-goto]");
    if (go) goto(go.dataset.goto!);
    if (t.closest('[data-action="scan"]')) runScan();
    if (t.closest('[data-action="launch"]')) launchDiscord(false);
    const pick = t.closest<HTMLElement>("[data-pick]");
    if (pick) pickStrategy(pick.dataset.pick!);
  });

  $("#power").onclick = togglePower;
  $("#btn-discord").onclick = () => launchDiscord(false);
  $("#m-cancel").onclick = () => closeModal(false);
  $("#m-ok").onclick = () => closeModal(true);
  $("#modal").onclick = (e) => { if (e.target === $("#modal")) closeModal(false); };
  document.addEventListener("keydown", (e) => {
    if ($("#modal").classList.contains("hidden")) return;
    if (e.key === "Escape") closeModal(false);
    if (e.key === "Tab") {
      // two buttons: keep focus inside the dialog
      e.preventDefault();
      (document.activeElement === $("#m-ok") ? $("#m-cancel") : $("#m-ok")).focus();
    }
  });

  document.querySelectorAll<HTMLInputElement>("[data-setting]").forEach((el) => (el.onchange = () => { settingsDirty = true; saveSettings(); }));
  $("#s-port").onchange = () => { settingsDirty = true; saveSettings(); };

  document.querySelectorAll<HTMLButtonElement>("#log-filter button").forEach((b) => {
    b.onclick = () => {
      logFilter = b.dataset.f as "all" | "warn";
      document.querySelectorAll("#log-filter button").forEach((x) => x.classList.toggle("active", x === b));
      renderLogs();
    };
  });
  $("#btn-copy").onclick = async () => {
    const text = logs.map((l) => `${clock(l.ts)} [${l.level}] ${l.msg}`).join("\n");
    await navigator.clipboard.writeText(text);
    toast("Kayıtlar panoya kopyalandı", "ok");
  };

  document.addEventListener("contextmenu", (e) => {
    if (!(e.target as HTMLElement).closest(".console")) e.preventDefault();
  });
}

async function main() {
  hydrateIcons();
  wire();

  await listen<{ running: boolean; stats: Stats }>("stats", (e) => {
    renderStats(e.payload.stats);
    if (snap && snap.running !== e.payload.running) refresh();
  });
  await listen<Health>("health", (e) => {
    if (!snap) return;
    snap.health = e.payload;
    renderStatus();
    renderHealth();
  });
  await listen<LogLine>("log", (e) => pushLog(e.payload));
  await listen<UpdateInfo>("update-available", (e) => showUpdate(e.payload));
  await listen<number>("update-progress", (e) => {
    const s = $("#btn-update").querySelector("span");
    if (s) s.textContent = `İndiriliyor… %${e.payload}`;
  });
  await listen("state-changed", () => refresh());
  await listen("ask-restart-discord", async () => { if (await askRestart()) launchDiscord(true); });
  await listen<ProbeEvent>("probe", (e) => {
    const p = e.payload;
    if (p.phase === "start") Object.assign(scan, { active: true, total: p.total, done: 0, live: {} });
    else if (p.phase === "diagnose") {
      scan.directOk = p.direct_ok;
      scan.diag = p.direct_ok ? "Engel tespit edilmedi" : `Engel tespit edildi (${p.detail.replace("Doğrudan erişim başarısız: ", "")})`;
    } else if (p.phase === "testing") scan.live[p.id] = "testing";
    else if (p.phase === "result") { scan.live[p.result.id] = p.result; scan.done++; }
    else if (p.phase === "done") {
      scan.active = false;
      scan.live = {};
      refresh();
      return;
    }
    renderStrategies();
    if (snap) renderStatus();
  });

  [strategies, logs] = await Promise.all([invoke<Strategy[]>("list_strategies"), invoke<LogLine[]>("get_logs")]);
  renderFeed();
  await refresh();
  // Also picks up Discord being opened/closed outside the app.
  setInterval(() => { if (document.visibilityState === "visible" && !launching && !scan.active) refresh(); }, 5_000);
}

main();
