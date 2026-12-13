"use strict";

const $ = (id) => document.getElementById(id);

const VERDICT = {
  ok: "Everything is answering normally.",
  degraded: "The connection works, but slowly.",
  dns_down: "Websites will not load: name lookups are failing.",
  isp_down: "Your router is fine, but the internet beyond it is not answering.",
  lan_down: "This computer cannot reach your router.",
};

const INCIDENT_TITLE = {
  degraded: "Slow connection",
  dns_down: "DNS failing",
  isp_down: "Internet down past the router",
  lan_down: "Router unreachable",
};

// Generous ceilings for the hops the server has no threshold for.
const DNS_SLOW_MS = 300;
const HTTPS_SLOW_MS = 1500;

let minutes = 60;
let status = null;

/* ---------- formatting ---------- */

const ms = (v) => (v == null ? "" : v < 10 ? `${v.toFixed(1)} ms` : `${Math.round(v)} ms`);
const mbps = (v) => `${v < 10 ? v.toFixed(1) : Math.round(v)} Mbps`;
const time = (ts) => new Date(ts).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

function when(ts) {
  const d = new Date(ts);
  const daysAgo = (n) => {
    const day = new Date();
    day.setDate(day.getDate() - n);
    return day.toDateString();
  };
  if (d.toDateString() === daysAgo(0)) return `Today ${time(ts)}`;
  if (d.toDateString() === daysAgo(1)) return `Yesterday ${time(ts)}`;
  return d.toLocaleString([], { weekday: "short", day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
}

// when() inside a sentence: "today at 02:29 PM".
const whenInline = (ts) => when(ts).replace(/^(Today|Yesterday) /, (_, day) => `${day.toLowerCase()} at `);

function duration(msecs) {
  const s = Math.max(0, Math.round(msecs / 1000));
  if (s < 60) return `${s} s`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60);
  return `${h} h ${m % 60} min`;
}

function ago(ts) {
  const s = Math.max(0, Math.round((Date.now() - ts) / 1000));
  return s < 2 ? "just now" : `${s} s ago`;
}

/** Background refreshes pass priority "low" so they never hold up the live status. */
async function getJSON(url, priority = "auto") {
  const r = await fetch(url, { cache: "no-store", priority });
  if (!r.ok) throw new Error(`${url}: HTTP ${r.status}`);
  return r.json();
}

/* ---------- live status and path ---------- */

function hop(samples, probe) {
  if (probe === "wan") {
    const wan = samples.filter((s) => s.probe.startsWith("wan:"));
    if (!wan.length) return null;
    const ok = wan.filter((s) => s.ok).map((s) => s.rtt_ms);
    return ok.length ? { ok: true, rtt: Math.min(...ok) } : { ok: false, error: "no answer" };
  }
  const s = samples.find((x) => x.probe === probe);
  return s ? { ok: s.ok, rtt: s.rtt_ms, error: s.error } : null;
}

function renderStatus() {
  if (!status) return;
  const { lan, last_samples: samples, thresholds: t } = status;

  $("where").textContent = lan
    ? `${lan.ifname} at ${lan.address}/${lan.prefix_len}, router ${lan.gateway}`
    : "No default route found";
  $("self-ip").textContent = lan ? lan.address : "";
  $("gw-ip").textContent = lan ? lan.gateway : "";

  if (!status.last_round) setVerdict("Waiting for the first measurement", "unknown");
  else setVerdict(VERDICT[status.status], status.status);
  const checked = status.last_round
    ? `Checked ${ago(status.last_round)}, every ${status.interval_secs} s.`
    : "";
  $("since").textContent =
    status.status !== "ok" && status.since ? `Since ${time(status.since)}. ${checked}` : checked;

  const gatewayHop = hop(samples, "gateway");
  const wanHop = hop(samples, "wan");
  const slowAt = { gateway: t.lan_degraded_ms, wan: t.wan_degraded_ms, "dns:system": DNS_SLOW_MS, https: HTTPS_SLOW_MS };

  for (const el of document.querySelectorAll("#path [data-probe]")) {
    const probe = el.dataset.probe;
    if (probe === "self") {
      el.dataset.state = status.last_round ? "ok" : "";
      continue;
    }
    const h = hop(samples, probe);
    let state = "";
    let label = "";
    if (h && h.ok) {
      state = h.rtt > slowAt[probe] ? "slow" : "ok";
      label = ms(h.rtt);
    } else if (h) {
      // Routers often ignore pings to themselves; if traffic gets past it, it works.
      if (probe === "gateway" && wanHop && wanHop.ok) {
        state = "ok";
        label = "ignores ping";
      } else {
        state = "down";
        label = "no answer";
      }
    }
    el.dataset.state = state;
    const rtt = el.querySelector(".rtt");
    if (rtt) {
      rtt.textContent = label;
      rtt.title = h && h.error ? h.error : "";
    }
  }
  document.title = status.status === "ok" || !status.last_round ? "lanqoryx" : `${INCIDENT_TITLE[status.status]} - lanqoryx`;
}

/** The verdict is a live region: write it only when it changes, so it is announced once. */
function setVerdict(text, state) {
  const v = $("verdict");
  if (v.textContent !== text) v.textContent = text;
  v.dataset.status = state;
}

async function refreshStatus() {
  try {
    status = await getJSON("/api/status");
  } catch (e) {
    setVerdict("lanqoryx is not responding. Check that the daemon is running.", "unknown");
    $("since").textContent = "";
    return;
  }
  renderStatus();
}

/* ---------- charts ---------- */

// Tokens are light-dark() pairs, which a canvas cannot read: resolve them through a probe element.
const probe = document.createElement("span");
probe.hidden = true;
document.body.append(probe);
function css(name, alpha = 1) {
  probe.style.color = alpha < 1 ? `color-mix(in srgb, var(${name}) ${alpha * 100}%, transparent)` : `var(${name})`;
  return getComputedStyle(probe).color;
}
let latencyPlot = null;
let lossPlot = null;
let lastSeries = null;

function buildSeries(points) {
  const buckets = [...new Set(points.map((p) => p.bucket))].sort((a, b) => a - b);
  const index = new Map(buckets.map((b, i) => [b, i]));
  const col = () => new Array(buckets.length).fill(null);
  const lat = { gateway: col(), wan: col(), dns: col(), https: col() };
  const loss = { gateway: col(), wan: col() };
  const wanLossParts = buckets.map(() => []);

  for (const p of points) {
    const i = index.get(p.bucket);
    if (p.probe === "gateway") {
      lat.gateway[i] = p.avg_rtt_ms;
      loss.gateway[i] = p.loss * 100;
    } else if (p.probe.startsWith("wan:")) {
      if (p.avg_rtt_ms != null) lat.wan[i] = lat.wan[i] == null ? p.avg_rtt_ms : Math.min(lat.wan[i], p.avg_rtt_ms);
      wanLossParts[i].push(p.loss);
    } else if (p.probe === "dns:system") {
      lat.dns[i] = p.avg_rtt_ms;
    } else if (p.probe === "https") {
      lat.https[i] = p.avg_rtt_ms;
    }
  }
  // The internet is lost only when every target is lost, so take the minimum.
  wanLossParts.forEach((parts, i) => {
    if (parts.length) loss.wan[i] = Math.min(...parts) * 100;
  });
  const xs = buckets.map((b) => b / 1000);
  return {
    latency: [xs, lat.gateway, lat.wan, lat.dns, lat.https],
    loss: [xs, loss.gateway, loss.wan],
  };
}

function plotWidth(el) {
  return Math.max(280, el.clientWidth);
}

function makePlots() {
  const latEl = $("latency-chart");
  const lossEl = $("loss-chart");
  const axis = { stroke: css("--muted"), grid: { stroke: css("--rule"), width: 1 }, ticks: { stroke: css("--rule") } };
  const line = (label, color) => ({ label, stroke: color, width: 2, spanGaps: false, value: (u, v) => (v == null ? "-" : ms(v)) });
  const bars = uPlot.paths.bars({ size: [0.9, 12] });
  const lossSeries = (label, color) => ({
    label,
    stroke: css(color),
    fill: css(color, 0.33),
    width: 1,
    paths: bars,
    points: { show: false },
    value: (u, v) => (v == null ? "-" : `${Math.round(v)}%`),
  });

  latencyPlot = new uPlot(
    {
      width: plotWidth(latEl),
      height: 260,
      scales: { x: { time: true }, y: { range: (u, min, max) => [0, Math.max(10, max * 1.1)] } },
      axes: [axis, { ...axis, size: 60, values: (u, vals) => vals.map((v) => `${v} ms`) }],
      series: [
        {},
        line("Router", css("--pair-orange")),
        line("Internet", css("--pair-green")),
        line("DNS", css("--pair-blue")),
        line("Web", css("--pair-brown")),
      ],
      cursor: { sync: { key: "lanqoryx" } },
    },
    [[], [], [], [], []],
    latEl,
  );
  lossPlot = new uPlot(
    {
      width: plotWidth(lossEl),
      height: 130,
      scales: { x: { time: true }, y: { range: [0, 100] } },
      axes: [axis, { ...axis, size: 60, values: (u, vals) => vals.map((v) => `${v}%`), splits: () => [0, 50, 100] }],
      series: [{}, lossSeries("Router", "--pair-orange"), lossSeries("Internet", "--pair-green")],
      cursor: { sync: { key: "lanqoryx" } },
    },
    [[], [], []],
    lossEl,
  );

  if (lastSeries) showSeries(lastSeries);
}

new ResizeObserver(() => {
  latencyPlot.setSize({ width: plotWidth($("latency-chart")), height: 260 });
  lossPlot.setSize({ width: plotWidth($("loss-chart")), height: 130 });
}).observe($("latency-chart"));

// Canvas colors do not follow the color scheme by themselves: redraw when it changes,
// from the system or from the toggle (theme.js sends this event for both).
document.addEventListener("colorschemechange", () => {
  latencyPlot.destroy();
  lossPlot.destroy();
  makePlots();
});

function showSeries(s) {
  latencyPlot.setData(s.latency);
  lossPlot.setData(s.loss);
  // Always show the whole selected range, even before it fills up.
  const now = Date.now() / 1000;
  latencyPlot.setScale("x", { min: now - minutes * 60, max: now });
  lossPlot.setScale("x", { min: now - minutes * 60, max: now });
}

const RANGE_NAME = { 60: "the last hour", 360: "the last 6 hours", 1440: "the last 24 hours", 10080: "the last 7 days" };

function mean(values) {
  const v = values.filter((x) => x != null);
  return v.length ? v.reduce((a, b) => a + b, 0) / v.length : null;
}

/** A sentence per chart, so the numbers are there without reading the canvas. */
function summarize(s) {
  const [, gateway, wan, dns, https] = s.latency;
  const parts = [["router", gateway], ["internet", wan], ["DNS", dns], ["web", https]]
    .map(([name, col]) => [name, mean(col)])
    .filter(([, v]) => v != null)
    .map(([name, v]) => `${name} ${ms(v)}`);
  const range = RANGE_NAME[minutes];
  $("latency-summary").textContent = parts.length ? `Average over ${range}: ${parts.join(", ")}.` : "";
  const worst = Math.max(0, ...s.loss.slice(1).flat().filter((v) => v != null));
  $("loss-summary").textContent = parts.length
    ? worst > 0 ? `Worst loss over ${range}: ${Math.round(worst)}%.` : `No packets lost over ${range}.`
    : "";
}

async function refreshSeries() {
  let data;
  try {
    data = await getJSON(`/api/series?minutes=${minutes}`, "low");
  } catch {
    return;
  }
  lastSeries = buildSeries(data.points);
  $("chart-empty").hidden = data.points.length > 0;
  showSeries(lastSeries);
  summarize(lastSeries);
}

$("range").addEventListener("change", (ev) => {
  minutes = Number(ev.target.value);
  refreshSeries();
});

/* ---------- devices ---------- */

let editing = null; // id of the device being renamed

function seenCell(d) {
  if (d.this_computer) return el("td", "seen", "This computer");
  if (d.online) return el("td", "seen", "Online now");
  const td = el("td", "seen", "Away");
  td.append(el("span", "seen-since", `since ${whenInline(d.last_seen)}`));
  return td;
}

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
}

async function patchDevice(id, body) {
  const r = await fetch(`/api/devices/${id}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  if (!r.ok) throw new Error(`HTTP ${r.status}`);
}

function deviceRow(d) {
  const tr = el("tr");
  tr.dataset.online = String(d.online);

  const who = el("td");
  const name = el("div", "device-name");
  if (editing === d.id) {
    const form = el("form", "rename");
    const input = el("input");
    input.value = d.label || d.display_name;
    input.maxLength = 80;
    input.autocomplete = "off";
    input.spellcheck = false;
    input.enterKeyHint = "done";
    input.setAttribute("aria-label", `New name for ${d.display_name}`);
    // A failed save marks the field invalid; typing again clears it so the form can submit.
    input.addEventListener("input", () => input.setCustomValidity(""));
    input.addEventListener("keydown", (ev) => {
      if (ev.key === "Escape") { editing = null; refreshDevices(); }
    });
    const save = el("button", "link-button", "Save");
    save.type = "submit";
    const cancel = el("button", "link-button", "Cancel");
    cancel.type = "button";
    cancel.addEventListener("click", () => { editing = null; refreshDevices(); });
    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      try {
        await patchDevice(d.id, { label: input.value });
        editing = null;
      } catch (e) {
        input.setCustomValidity(`Could not save the name: ${e.message}`);
        input.reportValidity();
        return;
      }
      refreshDevices();
    });
    form.append(input, save, cancel);
    name.append(form);
    queueMicrotask(() => input.focus());
  } else {
    name.append(d.display_name);
    if (!d.known && !d.this_computer && !d.router) name.append(el("span", "tag tag-new", "New"));
  }
  who.append(name);

  const facts = [];
  if (d.router) facts.push("Your router");
  if (d.vendor && d.display_name.indexOf(d.vendor) !== 0) facts.push(d.vendor);
  if (!d.vendor && d.random_mac) facts.push("Private address, maker hidden");
  if (d.services) {
    const kinds = serviceKinds(d.services);
    if (kinds.length) facts.push(kinds.join(", "));
  }
  if (d.friendly_hostname && d.display_name !== d.friendly_hostname) facts.push(d.friendly_hostname);
  // "Apple, Inc." already ends a sentence: no second period after it.
  const sentences = facts.map((f, i) => (i < facts.length - 1 && !f.endsWith(".") ? `${f}.` : f));
  if (facts.length) who.append(el("div", "device-sub", sentences.join(" ")));

  const addr = el("td", "addr");
  addr.append(el("div", null, d.ip || "No IPv4 address yet"));
  addr.append(el("div", "addr-mac", d.macs.join(", ")));
  if (d.macs.length > 1) addr.lastChild.title = "This device changed its private address; lanqoryx matched them by name.";

  const when_ = seenCell(d);

  const actions = el("td");
  if (editing !== d.id) {
    // Every row has these buttons: the hidden device name tells them apart for screen readers.
    const rename = el("button", "link-button", "Rename");
    rename.append(el("span", "visually-hidden", ` ${d.display_name}`));
    rename.type = "button";
    rename.addEventListener("click", () => { editing = d.id; refreshDevices(); });
    actions.append(rename);
    if (!d.known && !d.this_computer && !d.router) {
      const ok = el("button", "link-button", "Mark as known");
      ok.prepend(el("span", "visually-hidden", `${d.display_name}: `));
      ok.type = "button";
      ok.addEventListener("click", async () => {
        ok.disabled = true;
        try { await patchDevice(d.id, { known: true }); } catch { ok.disabled = false; return; }
        refreshDevices();
      });
      actions.append(ok);
    }
  }

  tr.append(who, addr, when_, actions);
  return tr;
}

const SERVICE_KIND = {
  _googlecast: "Chromecast",
  _airplay: "AirPlay",
  _raop: "AirPlay speaker",
  "_spotify-connect": "Spotify Connect",
  _androidtvremote2: "Android TV",
  "_amzn-wplay": "Fire TV",
  _sonos: "Sonos",
  _hap: "HomeKit",
  _matter: "Matter",
  _ipp: "Printer",
  _printer: "Printer",
  _scanner: "Scanner",
  _smb: "File sharing",
  _ssh: "SSH",
  "_companion-link": "Apple device",
};

function serviceKinds(services) {
  const out = [];
  for (const svc of services.split(",")) {
    const kind = SERVICE_KIND[svc.split(".")[0]];
    if (kind && !out.includes(kind)) out.push(kind);
  }
  return out;
}

async function refreshDevices() {
  // Do not redraw under someone typing a name.
  if (editing !== null && document.activeElement && document.activeElement.closest(".rename")) return;
  let data;
  try {
    data = await getJSON("/api/devices", "low");
  } catch {
    return;
  }
  const list = data.devices.slice().sort((a, b) => {
    const rank = (d) => (d.this_computer ? 0 : d.router ? 1 : !d.known ? 2 : d.online ? 3 : 4);
    return rank(a) - rank(b);
  });
  const online = list.filter((d) => d.online).length;
  const fresh = list.filter((d) => !d.known && !d.this_computer && !d.router).length;
  $("devices-count").textContent = list.length
    ? `${online} online, ${list.length - online} away${fresh ? `, ${fresh} new` : ""}`
    : "";
  $("capture-note").hidden = data.capture !== "limited";
  $("device-table").hidden = list.length === 0;
  $("devices-empty").hidden = list.length > 0;
  $("devices-empty").textContent =
    data.capture === "disabled"
      ? "Device discovery is turned off in the configuration."
      : "Looking for devices. The first ones show up within a few seconds.";
  $("device-rows").replaceChildren(...list.map(deviceRow));
}

/* ---------- exposure ---------- */

function fact(id, main, sub) {
  const dd = $(id);
  const m = el("span", "fact-main", main);
  dd.replaceChildren(m);
  if (sub) dd.append(el("span", "fact-sub", sub));
}

async function refreshExposure() {
  let x;
  try {
    x = await getJSON("/api/exposure", "low");
  } catch {
    return;
  }
  if (!x.enabled) {
    fact("ex-ip", "Off", "Exposure checks are turned off in the configuration.");
    fact("ex-cgnat", "Off");
    fact("ex-upnp", "Off");
    return;
  }
  if (!x.checked_at) {
    fact("ex-ip", "Checking...");
    return;
  }
  const since = x.public_ip_history[0];
  const changes = Math.max(0, x.public_ip_history.length - 1);
  fact(
    "ex-ip",
    x.public_ip || "Unknown",
    x.public_ip
      ? `Since ${whenInline(since ? since.first_seen : x.checked_at)}${changes ? `, ${changes} earlier address${changes > 1 ? "es" : ""} recorded` : ""}.`
      : x.public_ip_error,
  );
  fact(
    "ex-cgnat",
    x.cgnat === true ? "Yes" : x.cgnat === false ? "No" : "Unknown",
    x.cgnat === true
      ? "Your ISP shares one public IP among customers, so nothing on the internet can connect in to you."
      : x.cgnat === false
        ? `Your router holds the public IP${x.router_wan_ip ? ` ${x.router_wan_ip}` : ""}.`
        : "The router has to answer UPnP to tell.",
  );
  const upnp = {
    available: ["On", `${x.gateway_name || "The router"} lets devices open ports by themselves. lanqoryx watches what they open.`],
    unavailable: ["Off or blocked", "The router does not answer UPnP, so devices cannot open ports on it by themselves. That is the safer setting."],
    error: ["Error", x.upnp_error],
    not_checked: ["Checking...", ""],
  }[x.upnp];
  fact("ex-upnp", upnp[0], upnp[1]);

  const show = x.upnp === "available";
  $("ports-table").hidden = !show;
  if (show) {
    const rows = x.mappings.map((m) => {
      const tr = el("tr");
      const cells = [
        el("td", "addr", `${m.external_port}/${m.protocol}${m.enabled ? "" : " (disabled)"}`),
        el("td", "addr", `${m.internal_client}:${m.internal_port}`),
        el("td", null, m.device_name ? `${m.device_name}${m.description ? `, "${m.description}"` : ""}` : m.description || "Unknown"),
        el("td", "seen", when(m.first_seen)),
      ];
      // Column names shown next to each value when the rows stack on narrow screens.
      const heads = [...$("ports-table").tHead.rows[0].cells];
      cells.forEach((td, i) => (td.dataset.label = heads[i].textContent));
      tr.append(...cells);
      return tr;
    });
    if (!rows.length) {
      const tr = el("tr");
      const td = el("td", "empty", "No ports are open. Nothing on your network has asked the router to accept connections from the internet.");
      td.colSpan = 4;
      tr.append(td);
      rows.push(tr);
    }
    $("port-rows").replaceChildren(...rows);
  }
}

/* ---------- WiFi by room ---------- */

async function refreshWifi() {
  let tests, info;
  try {
    [tests, info] = await Promise.all([getJSON("/api/wifi/results", "low"), getJSON("/api/wifi", "low")]);
  } catch {
    return;
  }
  const latest = new Map();
  for (const t of tests) if (!latest.has(t.room)) latest.set(t.room, t);
  const rows = [...latest.values()].sort((a, b) => b.download_mbps - a.download_mbps);
  const best = rows.length ? rows[0].download_mbps : 1;
  $("wifi-table").hidden = rows.length === 0;
  $("wifi-empty").hidden = rows.length > 0;
  $("wifi-rows").replaceChildren(
    ...rows.map((t) => {
      const tr = el("tr");
      const room = el("td");
      room.append(el("div", "device-name room-name", t.room));
      room.append(el("div", "device-sub", `Tested ${whenInline(t.ts)}`));
      const down = el("td", "addr", mbps(t.download_mbps));
      const bar = el("div", "bar");
      bar.style.setProperty("--w", `${Math.max(2, (t.download_mbps / best) * 100)}%`);
      bar.setAttribute("aria-hidden", "true");
      down.append(bar);
      tr.append(room, down, el("td", "addr", mbps(t.upload_mbps)), el("td", "addr", ms(t.latency_ms)));
      return tr;
    }),
  );

  const open = $("wifi-open");
  if (open.dataset.url === String(info.url)) return;
  open.dataset.url = String(info.url);
  if (info.url) {
    const img = el("img");
    img.src = "/api/wifi/qr.svg";
    img.alt = `QR code for ${info.url}`;
    const p = el("p", null, "Scan with your phone, or open ");
    const a = el("a", null, info.url);
    a.href = info.url;
    p.append(a, ".");
    open.replaceChildren(img, p);
  } else {
    const p = el("p", null, "To test from your phone, let lanqoryx listen on your network by setting this in its config, and allow the port in your firewall:");
    open.replaceChildren(p, el("code", null, 'listen = "0.0.0.0:7878"'));
  }
}

/* ---------- incidents ---------- */

async function refreshIncidents() {
  let list;
  try {
    list = await getJSON("/api/incidents", "low");
  } catch {
    return;
  }
  const ul = $("incidents");
  ul.replaceChildren(
    ...list.map((inc) => {
      const li = document.createElement("li");
      li.className = "incident";
      li.dataset.kind = inc.kind;

      const title = document.createElement("p");
      title.className = "incident-title";
      title.textContent = INCIDENT_TITLE[inc.kind] || inc.kind;

      const w = document.createElement("p");
      w.className = "incident-when";
      if (inc.ended_at == null) {
        const on = document.createElement("span");
        on.className = "incident-ongoing";
        on.textContent = "Ongoing";
        w.append(on, `, started ${when(inc.started_at)} (${duration(Date.now() - inc.started_at)})`);
      } else {
        w.textContent = `${when(inc.started_at)}, lasted ${duration(inc.ended_at - inc.started_at)}`;
      }
      li.append(title, w);

      if (inc.detail) {
        const d = document.createElement("details");
        const s = document.createElement("summary");
        s.textContent = "What was measured";
        const p = document.createElement("p");
        p.textContent = inc.detail;
        d.append(s, p);
        li.append(d);
      }
      return li;
    }),
  );
  $("incidents-empty").hidden = list.length > 0;
}

/* ---------- bufferbloat ---------- */

const PHASE = {
  idle: "Measuring latency while the connection is quiet...",
  download: "Downloading as fast as possible and measuring latency...",
  upload: "Uploading as fast as possible and measuring latency...",
};
let bloatTimer = null;

const added = (r) => Math.max(0, Math.max(r.download_ms, r.upload_ms) - r.idle_ms);

async function refreshBloat() {
  let b;
  try {
    b = await getJSON("/api/bufferbloat");
  } catch {
    return;
  }
  const running = b.running != null;
  $("bloat-run").disabled = running;
  $("bloat-progress").textContent = running ? PHASE[b.running] : b.error ? `The test failed: ${b.error}` : "";

  const [latest, ...older] = b.runs;
  $("bloat-latest").hidden = !latest;
  if (latest) {
    const g = $("bloat-grade");
    g.textContent = latest.grade;
    g.dataset.grade = latest.grade;
    g.setAttribute("aria-label", `Grade ${latest.grade}, ${ms(added(latest))} added under load`);
    $("bloat-idle").textContent = ms(latest.idle_ms);
    $("bloat-down").textContent = `${ms(latest.download_ms)} at ${mbps(latest.download_mbps)}`;
    $("bloat-up").textContent = `${ms(latest.upload_ms)} at ${mbps(latest.upload_mbps)}`;
  }

  const table = $("bloat-history");
  table.hidden = older.length === 0;
  table.tBodies[0].replaceChildren(
    ...older.map((r) => {
      const tr = document.createElement("tr");
      for (const v of [when(r.ts), r.grade, `+${ms(added(r))}`, mbps(r.download_mbps), mbps(r.upload_mbps)]) {
        const td = document.createElement("td");
        td.textContent = v;
        tr.append(td);
      }
      return tr;
    }),
  );

  clearTimeout(bloatTimer);
  if (running) bloatTimer = setTimeout(refreshBloat, 1000);
}

$("bloat-run").addEventListener("click", async () => {
  $("bloat-run").disabled = true;
  try {
    const r = await fetch("/api/bufferbloat", { method: "POST" });
    if (!r.ok && r.status !== 409) $("bloat-progress").textContent = `Could not start the test: HTTP ${r.status}`;
  } catch (e) {
    $("bloat-progress").textContent = `Could not start the test: ${e.message}`;
  }
  refreshBloat();
});

/* ---------- boot ---------- */

// Polls stop while the tab is hidden and catch up at once when it is shown again.
const polls = [];
function poll(fn, ms, runNow = true) {
  polls.push({ fn, ms, timer: null });
  if (runNow) fn();
}
function startPolls() {
  for (const p of polls) p.timer ??= setInterval(p.fn, p.ms);
}
function stopPolls() {
  for (const p of polls) {
    clearInterval(p.timer);
    p.timer = null;
  }
}
document.addEventListener("visibilitychange", () => {
  if (document.hidden) {
    stopPolls();
  } else {
    for (const p of polls) p.fn();
    startPolls();
  }
});

makePlots();
refreshBloat();
poll(refreshDevices, 10_000);
poll(refreshWifi, 30_000);
poll(refreshExposure, 30_000);
poll(refreshSeries, 30_000);
poll(refreshIncidents, 15_000);
refreshStatus().then(() => {
  poll(refreshStatus, (status && status.interval_secs ? status.interval_secs : 5) * 1000, false);
  // Keep "Checked N s ago" honest between polls.
  poll(renderStatus, 1000, false);
  if (!document.hidden) startPolls();
});
