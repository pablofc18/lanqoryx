"use strict";

const $ = (id) => document.getElementById(id);
const PING_COUNT = 30;
const LOAD_SECONDS = 6;
/** Bytes counted during the first second are ignored while TCP ramps up. */
const WARMUP_SECONDS = 1;
const STREAMS = 4;
const DOWNLOAD_BYTES = 64 * 1024 * 1024;
const UPLOAD_BLOB_BYTES = 2 * 1024 * 1024;

const ms = (v) => (v < 10 ? `${v.toFixed(1)} ms` : `${Math.round(v)} ms`);
const mbps = (v) => `${v < 10 ? v.toFixed(1) : Math.round(v)} Mbps`;
const sleep = (t) => new Promise((r) => setTimeout(r, t));

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
}

/* ---------- measurements ---------- */

async function latency() {
  const ws = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/api/wifi/ws`);
  await new Promise((resolve, reject) => {
    ws.onopen = resolve;
    ws.onerror = () => reject(new Error("could not open the latency channel"));
  });
  const rtts = [];
  for (let i = 0; i < PING_COUNT; i++) {
    const t0 = performance.now();
    const back = new Promise((resolve) => (ws.onmessage = resolve));
    ws.send(String(i));
    const timedOut = await Promise.race([back.then(() => false), sleep(2000).then(() => true)]);
    if (!timedOut) rtts.push(performance.now() - t0);
    await sleep(40);
  }
  ws.close();
  if (rtts.length === 0) throw new Error("no answer from this computer");
  const sorted = [...rtts].sort((a, b) => a - b);
  const pick = (q) => sorted[Math.min(sorted.length - 1, Math.floor(q * sorted.length))];
  let jitter = 0;
  for (let i = 1; i < rtts.length; i++) jitter += Math.abs(rtts[i] - rtts[i - 1]);
  return { median: pick(0.5), p95: pick(0.95), jitter: rtts.length > 1 ? jitter / (rtts.length - 1) : 0 };
}

/** Runs `worker(count, deadline)` on parallel streams and returns Mbps after warm-up. */
async function throughput(worker) {
  let bytes = 0;
  let atWarmup = null;
  const count = (n) => {
    bytes += n;
  };
  const start = performance.now();
  const deadline = start + LOAD_SECONDS * 1000;
  const warmupTimer = setTimeout(() => (atWarmup = bytes), WARMUP_SECONDS * 1000);
  await Promise.all(Array.from({ length: STREAMS }, () => worker(count, deadline)));
  clearTimeout(warmupTimer);
  const seconds = (Math.min(performance.now(), deadline) - start) / 1000 - WARMUP_SECONDS;
  return seconds > 0 ? ((bytes - (atWarmup ?? 0)) * 8) / seconds / 1e6 : 0;
}

async function downloadWorker(count, deadline) {
  while (performance.now() < deadline) {
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), Math.max(0, deadline - performance.now()));
    try {
      const r = await fetch(`/api/wifi/download?bytes=${DOWNLOAD_BYTES}`, { cache: "no-store", signal: ctl.signal });
      const reader = r.body.getReader();
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        count(value.length);
      }
    } catch (e) {
      if (e.name !== "AbortError") throw e;
    } finally {
      clearTimeout(timer);
    }
  }
}

let uploadBlob = null;
function blob() {
  if (!uploadBlob) {
    // Random bytes, so nothing on the way can compress them.
    const data = new Uint8Array(UPLOAD_BLOB_BYTES);
    for (let i = 0; i < data.length; i += 65536) crypto.getRandomValues(data.subarray(i, i + 65536));
    uploadBlob = new Blob([data]);
  }
  return uploadBlob;
}

function uploadWorker(count, deadline) {
  return new Promise((resolve, reject) => {
    const next = () => {
      if (performance.now() >= deadline) return resolve();
      const xhr = new XMLHttpRequest();
      let sent = 0;
      const timer = setTimeout(() => xhr.abort(), Math.max(0, deadline - performance.now()));
      xhr.upload.onprogress = (e) => {
        count(e.loaded - sent);
        sent = e.loaded;
      };
      xhr.onload = () => {
        clearTimeout(timer);
        count(UPLOAD_BLOB_BYTES - sent);
        next();
      };
      xhr.onabort = () => resolve();
      xhr.onerror = () => {
        clearTimeout(timer);
        reject(new Error("upload failed"));
      };
      xhr.open("POST", "/api/wifi/upload");
      xhr.send(blob());
    };
    next();
  });
}

/* ---------- verdicts ---------- */

function verdict(r) {
  if (r.p95_ms > 150) return "Unstable here: latency jumps around, so calls and games will stutter.";
  if (r.download_mbps >= 200) return "Excellent here. Anything you do will be limited by your internet plan, not the WiFi.";
  if (r.download_mbps >= 50) return "Good here: video calls and 4K streaming work well.";
  if (r.download_mbps >= 15) return "Usable here, but large downloads and HD video can struggle.";
  return "Weak here. Moving the router or adding an access point would help this room.";
}

/* ---------- UI ---------- */

async function getJSON(url) {
  const r = await fetch(url, { cache: "no-store" });
  if (!r.ok) throw new Error(`HTTP ${r.status}`);
  return r.json();
}

async function loadRooms() {
  let tests;
  try {
    tests = await getJSON("/api/wifi/results");
  } catch {
    return;
  }
  const latest = new Map();
  for (const t of tests) if (!latest.has(t.room)) latest.set(t.room, t);
  const rows = [...latest.values()].sort((a, b) => b.download_mbps - a.download_mbps);
  const best = rows.length ? rows[0].download_mbps : 1;

  $("rooms").replaceChildren(...rows.map((t) => Object.assign(el("option"), { value: t.room })));
  $("rooms-table").hidden = rows.length === 0;
  $("rooms-empty").hidden = rows.length > 0;
  $("room-rows").replaceChildren(
    ...rows.map((t) => {
      const tr = el("tr");
      const name = el("td");
      name.append(el("div", "device-name room-name", t.room));
      const runs = tests.filter((x) => x.room === t.room).length;
      name.append(el("div", "device-sub", runs > 1 ? `Latest of ${runs} tests` : "1 test"));
      const down = el("td", "addr");
      down.append(el("div", null, mbps(t.download_mbps)));
      const bar = el("div", "bar");
      bar.style.setProperty("--w", `${Math.max(2, (t.download_mbps / best) * 100)}%`);
      bar.setAttribute("aria-hidden", "true");
      down.append(bar);
      tr.append(name, down, el("td", "addr", mbps(t.upload_mbps)), el("td", "addr", ms(t.latency_ms)));
      return tr;
    }),
  );
}

$("wifi-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const room = $("room").value.trim();
  if (!room) return;
  const run = $("run");
  const progress = $("progress");
  run.disabled = true;
  $("result").hidden = true;
  try {
    progress.textContent = "Measuring latency...";
    const lat = await latency();
    progress.textContent = "Measuring download speed...";
    const down = await throughput(downloadWorker);
    progress.textContent = "Measuring upload speed...";
    const up = await throughput(uploadWorker);

    const result = {
      room,
      latency_ms: lat.median,
      p95_ms: lat.p95,
      jitter_ms: lat.jitter,
      download_mbps: down,
      upload_mbps: up,
    };
    const r = await fetch("/api/wifi/results", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(result),
    });
    if (!r.ok) throw new Error(`saving the result failed with HTTP ${r.status}`);

    $("result-verdict").textContent = verdict(result);
    $("r-down").textContent = mbps(down);
    $("r-up").textContent = mbps(up);
    $("r-lat").textContent = `${ms(lat.median)}, jitter ${ms(lat.jitter)}`;
    $("result").hidden = false;
    progress.textContent = `Saved as ${room}.`;
    loadRooms();
  } catch (e) {
    progress.textContent = `The test failed: ${e.message}. Check that this device is on the same network and try again.`;
  } finally {
    run.disabled = false;
  }
});

loadRooms();
