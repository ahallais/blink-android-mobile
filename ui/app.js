"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);

const state = {
  base: "",
  account: "",
  devices: [],
  clips: [],
  next: null,
  clipsLoaded: false,
  loadingClips: false,
  filter: "",
  selected: new Set(),
  playing: null, // clip id shown in the player
  live: null, // { device, sid, player }
};

// ---------------------------------------------------------------- helpers

function h(tag, props = {}, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (v === false || v == null) continue;
    if (k === "class") el.className = v;
    else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k in el && k !== "list") el[k] = v;
    else el.setAttribute(k, v);
  }
  for (const c of children.flat()) {
    if (c != null && c !== false) el.append(c);
  }
  return el;
}

// `keep` marks media that never changes: "t" for a thumbnail, "c" for a recorded clip.
// The app stores those on the phone and does not download them again.
const mediaUrl = (path, keep) =>
  `${state.base}/media?p=${encodeURIComponent(path)}${keep ? `&k=${keep}` : ""}`;

// The camera and clip lists of the last run, shown at once while Blink is asked again.
const storeKey = (name) => `blink:${name}:${state.account}`;
function stored(name) {
  try {
    return JSON.parse(localStorage.getItem(storeKey(name)));
  } catch {
    return null;
  }
}
function store(name, value) {
  try {
    localStorage.setItem(storeKey(name), JSON.stringify(value));
  } catch {
    localStorage.removeItem(storeKey(name)); // over the storage quota: go without
  }
}
const saveClips = () => store("clips", { clips: state.clips, next: state.next });
const pad = (n) => String(n).padStart(2, "0");
const plural = (n, word) => `${n} ${word}${n === 1 ? "" : "s"}`;
function size(bytes) {
  const mb = bytes / (1024 * 1024);
  return mb >= 1024 ? `${(mb / 1024).toFixed(1)} GB` : mb >= 10 ? `${Math.round(mb)} MB` : `${mb.toFixed(1)} MB`;
}

async function call(cmd, args) {
  try {
    return await invoke(cmd, args);
  } catch (e) {
    const msg = String(e);
    if (msg.includes("NOT_LOGGED_IN")) {
      showLogin();
      throw new Error("Your session expired, please sign in again.");
    }
    throw new Error(msg);
  }
}

let toastTimer;
function toast(message, { error = false, sticky = false } = {}) {
  const el = $("toast");
  el.replaceChildren(h("span", {}, message));
  el.className = error ? "error" : "";
  el.hidden = false;
  clearTimeout(toastTimer);
  if (!sticky) toastTimer = setTimeout(() => (el.hidden = true), error ? 8000 : 5000);
}
$("toast").onclick = () => ($("toast").hidden = true);

async function busy(button, fn) {
  button.disabled = true;
  button.classList.add("spin");
  try {
    return await fn();
  } catch (e) {
    toast(e.message, { error: true });
  } finally {
    button.disabled = false;
    button.classList.remove("spin");
  }
}

// ------------------------------------------------- overlays and the back button
//
// Android's back button walks the page history. While an overlay (player, live view,
// dialog) is open there is one extra history entry, so "back" closes the top overlay
// instead of leaving the app.

const layers = []; // close functions of the open overlays, top one last
let armed = false; // the extra history entry exists
let ownBack = 0; // history.back() calls of ours that have not come back as popstate yet

function arm() {
  if (!armed) {
    history.pushState({ overlay: true }, "");
    armed = true;
  }
}
function layerOpened(close) {
  layers.push(close);
  arm();
}
// The app closed an overlay by itself (✕, Cancel, ...).
function layerClosed(close) {
  const i = layers.lastIndexOf(close);
  if (i < 0) return;
  layers.splice(i, 1);
  if (!layers.length && armed && !ownBack) {
    ownBack++;
    history.back();
  }
}
window.addEventListener("popstate", () => {
  armed = false;
  if (ownBack) ownBack--;
  else if (layers.length) layers.pop()(); // back button
  if (layers.length) arm();
});

function confirmDelete(text) {
  return new Promise((resolve) => {
    $("confirm-text").textContent = text;
    $("confirm").hidden = false;
    const done = (v) => {
      $("confirm").hidden = true;
      $("confirm-yes").onclick = $("confirm-no").onclick = null;
      layerClosed(cancel);
      resolve(v);
    };
    const cancel = () => done(false);
    $("confirm-yes").onclick = () => done(true);
    $("confirm-no").onclick = cancel;
    layerOpened(cancel);
  });
}

// ------------------------------------------------------------------ login

function showLogin() {
  closePlayer();
  closeLive();
  $("app").hidden = true;
  $("login").hidden = false;
  $("login-form").hidden = false;
  $("otp-form").hidden = true;
  $("login-error").hidden = true;
  $("password").value = "";
}

$("login-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const btn = ev.target.querySelector("button");
  $("login-error").hidden = true;
  btn.disabled = true;
  btn.classList.add("spin");
  try {
    const r = await invoke("login", { email: $("email").value, password: $("password").value });
    $("password").value = "";
    if (r.otp) {
      $("otp-hint").textContent = r.phone
        ? `Blink sent a code by ${r.method || "sms"} to ${r.phone}.`
        : "Blink sent you a verification code.";
      $("login-form").hidden = true;
      $("otp-form").hidden = false;
      $("otp-error").hidden = true;
      $("otp").value = "";
      $("otp").focus();
    } else {
      await enterApp();
    }
  } catch (e) {
    $("login-error").textContent = String(e);
    $("login-error").hidden = false;
  } finally {
    btn.disabled = false;
    btn.classList.remove("spin");
  }
});

$("otp-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const btn = ev.target.querySelector("button.primary");
  $("otp-error").hidden = true;
  btn.disabled = true;
  btn.classList.add("spin");
  try {
    await invoke("verify_otp", { code: $("otp").value });
    await enterApp();
  } catch (e) {
    $("otp-error").textContent = String(e);
    $("otp-error").hidden = false;
  } finally {
    btn.disabled = false;
    btn.classList.remove("spin");
  }
});

$("otp-back").onclick = showLogin;

// Ask for a passphrase; resolves to the string, or null when cancelled.
function askPassphrase({ title, text, action, confirm, error }) {
  return new Promise((resolve) => {
    $("pass-title").textContent = title;
    $("pass-text").textContent = text;
    $("pass-ok").textContent = action;
    $("pass-2-row").hidden = !confirm;
    $("pass-1").value = $("pass-2").value = "";
    $("pass-error").textContent = error || "";
    $("pass-error").hidden = !error;
    $("pass").hidden = false;
    $("pass-1").focus();
    const done = (v) => {
      $("pass").hidden = true;
      $("pass-1").value = $("pass-2").value = "";
      $("pass-form").onsubmit = $("pass-cancel").onclick = null;
      layerClosed(cancel);
      resolve(v);
    };
    const cancel = () => done(null);
    const fail = (msg) => {
      $("pass-error").textContent = msg;
      $("pass-error").hidden = false;
    };
    $("pass-cancel").onclick = cancel;
    $("pass-form").onsubmit = (ev) => {
      ev.preventDefault();
      const p = $("pass-1").value;
      if (confirm && p.length < 8) return fail("Use at least 8 characters.");
      if (confirm && p !== $("pass-2").value) return fail("The two passphrases differ.");
      done(p);
    };
    layerOpened(cancel);
  });
}

$("export-session").onclick = async () => {
  const passphrase = await askPassphrase({
    title: "Export session",
    text:
      "Saves an encrypted file in the Download folder. It signs in another device as this same one, " +
      "with no SMS code. Anyone with the file and the passphrase gets full access to your Blink account.",
    action: "Export",
    confirm: true,
  });
  if (passphrase == null) return;
  try {
    const r = await call("export_session", { passphrase });
    toast(`Session exported to ${r.path}`);
  } catch (e) {
    toast(e.message, { error: true });
  }
};

// The system file picker; resolves to the chosen File, or null.
function pickFile() {
  return new Promise((resolve) => {
    const input = $("session-file");
    input.value = "";
    input.onchange = () => resolve(input.files[0] || null);
    input.oncancel = () => resolve(null);
    input.click();
  });
}

$("import-session").onclick = async () => {
  $("login-error").hidden = true;
  const file = await pickFile();
  if (!file) return;
  let error = "";
  try {
    if (file.size > 1024 * 1024) throw "This is not a Blink Viewer session file";
    const content = await file.text();
    // A wrong passphrase asks again; anything else ends the import.
    for (;;) {
      const passphrase = await askPassphrase({
        title: "Import session",
        text: `Enter the passphrase chosen when "${file.name}" was exported.`,
        action: "Import",
        confirm: false,
        error,
      });
      if (passphrase == null) return;
      try {
        await invoke("import_session", { content, passphrase });
        break;
      } catch (e) {
        error = String(e);
        if (!error.includes("passphrase")) throw e;
      }
    }
    await enterApp();
  } catch (e) {
    $("login-error").textContent = String(e);
    $("login-error").hidden = false;
  }
};

function forgetLists() {
  localStorage.removeItem(storeKey("clips"));
  localStorage.removeItem(storeKey("devices"));
}

async function showCacheUsage() {
  try {
    const u = await invoke("cache_usage");
    $("cache-usage").textContent =
      `${size(u.thumbs)} of thumbnails and ${size(u.clips)} of clips kept on this phone.`;
  } catch (_) {
    /* cosmetic */
  }
}

$("clear-cache").onclick = (ev) =>
  busy(ev.target, async () => {
    const bytes = await call("clear_cache");
    forgetLists();
    toast(`Cache cleared (${size(bytes)} freed).`);
    showCacheUsage();
  });

$("logout").onclick = async () => {
  await invoke("logout");
  forgetLists();
  state.clips = [];
  state.devices = [];
  state.next = null;
  state.filter = "";
  state.clipsLoaded = false;
  state.selected.clear();
  showLogin();
};

async function enterApp() {
  const s = await invoke("session_status");
  state.base = s.media_base;
  if (!s.logged_in) return showLogin();
  state.account = s.email || "";
  $("account").textContent = state.account || "Blink account";
  $("login").hidden = true;
  $("app").hidden = false;
  const devices = stored("devices");
  if (Array.isArray(devices)) {
    state.devices = devices;
    renderCameras();
    renderFilter();
  }
  showView("cameras");
  loadCameras();
}

// ------------------------------------------------------------------ views

function showView(name) {
  for (const t of document.querySelectorAll(".tab")) {
    t.classList.toggle("active", t.dataset.view === name);
  }
  $("view-cameras").hidden = name !== "cameras";
  $("view-clips").hidden = name !== "clips";
  $("view-account").hidden = name !== "account";
  if (name === "clips" && !state.clipsLoaded) openClips();
  if (name === "account") showCacheUsage();
}
for (const t of document.querySelectorAll(".tab")) t.onclick = () => showView(t.dataset.view);

// ---------------------------------------------------------------- cameras

const KIND_LABEL = { camera: "Camera", owl: "Mini", doorbell: "Doorbell" };

async function loadCameras() {
  try {
    const home = await call("get_home");
    state.devices = home.devices;
    store("devices", state.devices);
    renderCameras();
    renderFilter();
  } catch (e) {
    toast(e.message, { error: true });
  }
}

function renderCameras() {
  const root = $("cameras");
  if (!state.devices.length) {
    root.replaceChildren(h("div", { class: "empty" }, "No cameras on this account."));
    return;
  }
  root.replaceChildren(
    ...state.devices.map((d) => {
      const online = !["offline", ""].includes(d.status);
      const meta = [h("span", {}, `${KIND_LABEL[d.kind] || d.kind} · ${d.network_name}`)];
      if (d.battery) {
        meta.push(h("span", { class: d.battery === "ok" ? "" : "warn" }, `Battery ${d.battery}`));
      }
      if (d.temperature_f != null) {
        meta.push(h("span", {}, `${Math.round(((d.temperature_f - 32) * 5) / 9)} °C`));
      }
      meta.push(h("span", {}, d.armed ? "Motion on" : "Motion off"));
      const snap = h("button", { onclick: () => snapshot(d, snap) }, "Snapshot");
      return h(
        "div",
        { class: "card" },
        h(
          "div",
          { class: "thumb", onclick: () => openLive(d) },
          // A new snapshot gets a new address, so each preview can be kept for good.
          d.thumbnail
            ? h("img", { src: mediaUrl(d.thumbnail, "t"), alt: `${d.name} preview`, loading: "lazy", decoding: "async" })
            : null,
          h("div", { class: "play" }, "▶"),
        ),
        h(
          "div",
          { class: "card-body" },
          h(
            "div",
            { class: "card-title" },
            h("span", { class: `dot ${online ? "ok" : "bad"}` }),
            h("span", { class: "name" }, d.name),
          ),
          h("div", { class: "meta" }, meta),
          h(
            "div",
            { class: "actions" },
            h("button", { class: "primary", onclick: () => openLive(d) }, "Live"),
            h("button", { onclick: () => showClipsFor(d) }, "Clips"),
            snap,
          ),
        ),
      );
    }),
  );
}

function snapshot(device, button) {
  return busy(button, async () => {
    await call("refresh_snapshot", { kind: device.kind, network: device.network_id, id: device.id });
    await loadCameras();
  });
}

$("cameras-refresh").onclick = (ev) => busy(ev.target, loadCameras);

function showClipsFor(device) {
  state.filter = String(device.id);
  $("clip-filter").value = state.filter;
  state.selected.clear();
  showView("clips");
  if (state.clipsLoaded) {
    renderClips();
    fillFiltered();
  }
}

// ------------------------------------------------------------------ clips

function renderFilter() {
  const sel = $("clip-filter");
  sel.replaceChildren(
    h("option", { value: "" }, "All cameras"),
    ...state.devices.map((d) => h("option", { value: String(d.id) }, d.name)),
  );
  sel.value = state.filter;
}

$("clip-filter").onchange = (ev) => {
  state.filter = ev.target.value;
  state.selected.clear();
  renderClips();
  $("clips-scroll").scrollTop = 0;
  fillFiltered();
};

const visibleClips = () =>
  state.filter ? state.clips.filter((c) => String(c.device_id) === state.filter) : state.clips;
const clipById = (id) => state.clips.find((c) => c.id === id);

function clipDate(c) {
  return new Date(c.created_at);
}
function clipName(c) {
  const d = clipDate(c);
  return (
    `${c.device_name || "clip"} ${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ` +
    `${pad(d.getHours())}.${pad(d.getMinutes())}.${pad(d.getSeconds())}`
  );
}
const timeFmt = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit" });
const dayFmt = new Intl.DateTimeFormat(undefined, { weekday: "long", day: "numeric", month: "long", year: "numeric" });

// First visit of the clips tab: show the list saved by the last run, then ask
// Blink only for what changed since.
async function openClips() {
  const saved = stored("clips");
  if (!saved || !Array.isArray(saved.clips) || !saved.clips.length) return reloadClips();
  state.clips = saved.clips;
  state.next = saved.next || null;
  state.clipsLoaded = true;
  renderClips();
  await refreshRecentClips();
  fillFiltered();
}

// Recorded clips never change, so only the top of the list can differ from the saved
// one: read pages from the newest clip down until a page holds nothing new, and keep
// the saved list for everything older than that.
async function refreshRecentClips() {
  if (state.loadingClips) return;
  state.loadingClips = true;
  renderMore();
  try {
    const known = new Set(state.clips.map((c) => c.id));
    const fresh = [];
    let key = null;
    let caughtUp = false;
    for (let page = 0; page < 20; page++) {
      const r = await call("list_clips", { paginationKey: key });
      fresh.push(...r.clips.filter((c) => c.id));
      key = r.next && r.clips.length ? r.next : null;
      caughtUp = r.clips.length > 0 && r.clips.every((c) => known.has(c.id));
      if (caughtUp || !key) break;
    }
    if (caughtUp) {
      // Inside the period just read, Blink's answer wins: a saved clip that is
      // missing from it was deleted elsewhere.
      const ids = new Set(fresh.map((c) => c.id));
      const oldest = Math.min(...fresh.map((c) => clipDate(c).getTime()));
      const older = state.clips.filter((c) => !ids.has(c.id) && clipDate(c).getTime() < oldest);
      state.clips = [...fresh, ...older];
    } else {
      state.clips = fresh;
      state.next = key;
    }
    const seen = new Set();
    state.clips = state.clips.filter((c) => !seen.has(c.id) && seen.add(c.id));
    for (const id of [...state.selected]) if (!seen.has(id)) state.selected.delete(id);
    saveClips();
    if (state.playing && !seen.has(state.playing)) closePlayer();
  } catch (e) {
    toast(`Showing the saved clip list. ${e.message}`, { error: true });
  } finally {
    state.loadingClips = false;
    renderClips();
    renderMore();
  }
}

async function reloadClips() {
  state.clips = [];
  state.next = null;
  state.selected.clear();
  state.clipsLoaded = true;
  renderClips();
  await loadMoreClips();
  fillFiltered();
}

async function loadMoreClips() {
  if (state.loadingClips) return;
  state.loadingClips = true;
  renderMore();
  try {
    const r = await call("list_clips", { paginationKey: state.next });
    const known = new Set(state.clips.map((c) => c.id));
    const added = r.clips.filter((c) => c.id && !known.has(c.id));
    state.clips.push(...added);
    state.next = r.next && r.clips.length ? r.next : null;
    saveClips();
    appendClips(added);
  } catch (e) {
    toast(e.message, { error: true });
    state.next = null;
  } finally {
    state.loadingClips = false;
    renderMore();
  }
}

// With a camera filter, keep fetching pages until there is something to show.
async function fillFiltered() {
  let guard = 0;
  while (state.filter && state.next && visibleClips().length < 24 && guard++ < 8) {
    await loadMoreClips();
  }
}

function renderMore() {
  const el = $("clips-more");
  if (state.loadingClips) {
    el.replaceChildren(h("span", { class: "spin" }, "Loading clips…"));
  } else if (state.next) {
    el.replaceChildren(h("button", { onclick: loadMoreClips }, "Load older clips"));
  } else {
    el.replaceChildren();
  }
}

function dayGroup(day) {
  return [h("div", { class: "day" }, day), h("div", { class: "grid clips", "data-day": day })];
}

function renderClips() {
  const root = $("clips");
  const clips = visibleClips();
  const nodes = [];
  let grid = null;
  for (const c of clips) {
    const day = dayFmt.format(clipDate(c));
    if (!grid || grid.dataset.day !== day) {
      const group = dayGroup(day);
      nodes.push(...group);
      grid = group[1];
    }
    grid.append(clipCard(c));
  }
  if (!clips.length && !state.loadingClips) {
    nodes.push(h("div", { class: "empty" }, "No clips."));
  }
  root.replaceChildren(...nodes);
  updateSelectionUi();
}

// Older clips only ever come after the ones on screen: add their cards at the end
// instead of rebuilding a list that can hold thousands of them.
function appendClips(added) {
  const root = $("clips");
  const shown = state.filter ? added.filter((c) => String(c.device_id) === state.filter) : added;
  if (root.querySelector(".empty")) return renderClips();
  let grid = root.lastElementChild;
  for (const c of shown) {
    const day = dayFmt.format(clipDate(c));
    if (!grid || grid.dataset.day !== day) {
      const group = dayGroup(day);
      root.append(...group);
      grid = group[1];
    }
    grid.append(clipCard(c));
  }
  if (!root.childElementCount) return renderClips();
  updateSelectionUi();
}

function clipCard(c) {
  const setSelected = (on) => {
    if (on) state.selected.add(c.id);
    else state.selected.delete(c.id);
    check.checked = on;
    card.classList.toggle("selected", on);
    updateSelectionUi();
  };
  const check = h("input", { type: "checkbox", class: "check", checked: state.selected.has(c.id) });
  const card = h(
    "div",
    {
      class: `card clip${state.selected.has(c.id) ? " selected" : ""}${c.watched ? "" : " unwatched"}`,
      // While clips are ticked, a tap ticks more of them; otherwise it plays the clip.
      onclick: () => (state.selected.size ? setSelected(!state.selected.has(c.id)) : openPlayer(c.id)),
      // Long press.
      oncontextmenu: (ev) => {
        ev.preventDefault();
        setSelected(!state.selected.has(c.id));
      },
    },
    h(
      "div",
      { class: "thumb" },
      c.thumbnail
        ? h("img", { src: mediaUrl(c.thumbnail, "t"), alt: "", loading: "lazy", decoding: "async" })
        : null,
      // The label makes the touch target larger than the box itself.
      h(
        "label",
        {
          class: "pick",
          onclick: (ev) => ev.stopPropagation(),
          onchange: () => setSelected(check.checked),
        },
        check,
      ),
      c.seconds ? h("span", { class: "badge" }, `${c.seconds}s`) : null,
    ),
    h(
      "div",
      { class: "card-body" },
      h("span", { class: "when" }, timeFmt.format(clipDate(c))),
      h("span", { class: "muted small" }, c.device_name || ""),
    ),
  );
  return card;
}

function updateSelectionUi() {
  const n = state.selected.size;
  const shown = visibleClips().length;
  $("selection").hidden = n === 0;
  $("sel-count").textContent = `${n} selected`;
  $("clips-select-all").textContent = n && n >= shown ? "Select none" : "Select all";
  $("clip-count").textContent = `${shown}${state.next ? "+" : ""}`;
}

function clearSelection() {
  state.selected.clear();
  renderClips();
}

$("clips-select-all").onclick = () => {
  const shown = visibleClips();
  if (state.selected.size >= shown.length && shown.length) state.selected.clear();
  else for (const c of shown) state.selected.add(c.id);
  renderClips();
};
$("sel-clear").onclick = clearSelection;
$("clips-refresh").onclick = (ev) => busy(ev.target, reloadClips);
$("clips-download").onclick = (ev) =>
  busy(ev.target, async () => {
    if (await downloadClips([...state.selected].map(clipById).filter(Boolean))) clearSelection();
  });
$("clips-delete").onclick = () => deleteClips([...state.selected].map(clipById).filter(Boolean));

// Auto-load older clips when scrolling near the end.
$("clips-scroll").addEventListener(
  "scroll",
  (ev) => {
    const el = ev.target;
    if (state.next && !state.loadingClips && el.scrollTop + el.clientHeight > el.scrollHeight - 900) {
      loadMoreClips();
    }
  },
  { passive: true },
);

// Returns true when every clip was saved.
async function downloadClips(clips) {
  if (!clips.length) return false;
  toast(`Downloading ${plural(clips.length, "clip")}…`, { sticky: true });
  const r = await call("download_clips", {
    items: clips.map((c) => ({ media: c.media, name: clipName(c) })),
  });
  if (r.failed.length) {
    toast(`Saved ${r.saved}, failed ${r.failed.length}: ${r.failed[0]}`, { error: true });
    return false;
  }
  toast(`Saved ${plural(r.saved, "clip")} to ${r.dir}`);
  return true;
}

listen("download-progress", (ev) => {
  const { done, total } = ev.payload;
  if (total > 1 && done < total) toast(`Downloading ${done} / ${total}…`, { sticky: true });
});

async function deleteClips(clips) {
  if (!clips.length) return false;
  const ok = await confirmDelete(
    clips.length === 1
      ? `Delete this clip (${clipName(clips[0])}) from your Blink account? This cannot be undone.`
      : `Delete ${clips.length} clips from your Blink account? This cannot be undone.`,
  );
  if (!ok) return false;
  try {
    await call("delete_clips", {
      items: clips.map((c) => ({ id: c.id, media: c.media, thumbnail: c.thumbnail })),
    });
  } catch (e) {
    toast(e.message, { error: true });
    return false;
  }
  const gone = new Set(clips.map((c) => c.id));
  state.clips = state.clips.filter((c) => !gone.has(c.id));
  for (const id of gone) state.selected.delete(id);
  saveClips();
  renderClips();
  toast(`Deleted ${plural(clips.length, "clip")}.`);
  return true;
}

// ----------------------------------------------------------------- player

function openPlayer(id) {
  const c = clipById(id);
  if (!c) return;
  const wasOpen = state.playing != null;
  state.playing = id;
  $("player-title").textContent = c.device_name || "";
  $("player-sub").textContent = `${dayFmt.format(clipDate(c))} · ${timeFmt.format(clipDate(c))}`;
  const list = visibleClips();
  const i = list.findIndex((x) => x.id === id);
  $("player-prev").disabled = i <= 0;
  $("player-next").disabled = i < 0 || i >= list.length - 1;
  const v = $("player-video");
  v.src = mediaUrl(c.media, "c");
  $("player").hidden = false;
  if (!wasOpen) layerOpened(closePlayer);
  v.play().catch(() => {});
}

function stepPlayer(delta) {
  const list = visibleClips();
  const i = list.findIndex((x) => x.id === state.playing);
  const target = list[i + delta];
  if (target) openPlayer(target.id);
}

function closePlayer() {
  if (state.playing == null) return;
  const v = $("player-video");
  v.pause();
  v.removeAttribute("src");
  v.load();
  $("player").hidden = true;
  state.playing = null;
  layerClosed(closePlayer);
}

$("player-video").addEventListener("error", () => {
  if (state.playing) toast("This clip could not be played.", { error: true });
});
$("player-prev").onclick = () => stepPlayer(-1);
$("player-next").onclick = () => stepPlayer(1);
$("player-close").onclick = closePlayer;
$("player-download").onclick = (ev) =>
  busy(ev.target, () => downloadClips([clipById(state.playing)].filter(Boolean)));
$("player-delete").onclick = async () => {
  const list = visibleClips();
  const i = list.findIndex((x) => x.id === state.playing);
  const neighbour = list[i + 1] || list[i - 1];
  const c = clipById(state.playing);
  if (c && (await deleteClips([c]))) {
    if (neighbour) openPlayer(neighbour.id);
    else closePlayer();
  }
};

// Swipe the video sideways for the next / previous clip.
{
  let x0 = null;
  let y0 = 0;
  const wrap = $("player-video").parentElement;
  wrap.addEventListener("touchstart", (ev) => {
    x0 = ev.touches.length === 1 ? ev.touches[0].clientX : null;
    y0 = ev.touches[0].clientY;
    // The bottom strip belongs to the video controls (dragging the seek bar).
    if (y0 > wrap.getBoundingClientRect().bottom - 72) x0 = null;
  }, { passive: true });
  wrap.addEventListener("touchend", (ev) => {
    if (x0 == null) return;
    const dx = ev.changedTouches[0].clientX - x0;
    const dy = ev.changedTouches[0].clientY - y0;
    x0 = null;
    if (Math.abs(dx) > 70 && Math.abs(dx) > 2 * Math.abs(dy)) stepPlayer(dx < 0 ? 1 : -1);
  }, { passive: true });
}

// ------------------------------------------------------------------- live

async function openLive(device) {
  await closeLive();
  $("live-title").textContent = device.name;
  $("live-status").textContent = "Connecting to the camera…";
  $("live-restart").hidden = true;
  $("live").hidden = false;
  const session = { device, sid: null, player: null };
  state.live = session;
  layerOpened(closeLive);
  try {
    const sid = await call("start_live", {
      kind: device.kind,
      network: device.network_id,
      id: device.id,
      serial: device.serial,
    });
    if (state.live !== session) return; // closed meanwhile
    session.sid = sid;
    $("live-status").textContent = "Waiting for video…";
    const video = $("live-video");
    const player = mpegts.createPlayer(
      { type: "mpegts", isLive: true, url: `${state.base}/live/${sid}` },
      {
        enableWorker: false,
        enableStashBuffer: false,
        liveBufferLatencyChasing: true,
        liveBufferLatencyMaxLatency: 3,
        liveBufferLatencyMinRemain: 0.8,
      },
    );
    session.player = player;
    player.on(mpegts.Events.ERROR, (type, detail) => {
      if (state.live === session && !$("live-status").textContent) {
        liveEnded(`Playback error (${detail || type})`);
      }
    });
    player.attachMediaElement(video);
    player.load();
    player.play().catch(() => {});
  } catch (e) {
    if (state.live === session) liveEnded(e.message);
  }
}

$("live-video").addEventListener("playing", () => {
  if (state.live) $("live-status").textContent = "";
});

function liveEnded(reason) {
  $("live-status").textContent = reason || "The live session ended.";
  $("live-restart").hidden = false;
  destroyLivePlayer();
}

function destroyLivePlayer() {
  const p = state.live && state.live.player;
  if (p) {
    try {
      p.pause();
      p.unload();
      p.detachMediaElement();
      p.destroy();
    } catch (_) {
      /* already gone */
    }
    state.live.player = null;
  }
}

async function closeLive() {
  if (!state.live) return;
  destroyLivePlayer();
  state.live = null;
  $("live").hidden = true;
  layerClosed(closeLive);
  try {
    await invoke("stop_live");
  } catch (_) {
    /* nothing to stop */
  }
}

listen("live-ended", (ev) => {
  if (state.live && state.live.sid === ev.payload.sid) {
    liveEnded(ev.payload.reason || "The live session ended.");
  }
});

$("live-close").onclick = closeLive;
$("live-restart").onclick = () => state.live && openLive(state.live.device);

// App sent to the background: a live view would keep the camera awake (battery) and a
// clip would keep playing unseen. Coming back, the camera list is brought up to date.
document.addEventListener("visibilitychange", () => {
  if (document.hidden) {
    if (state.live && state.live.sid) {
      invoke("stop_live").catch(() => {});
      liveEnded("Live view was stopped while the app was in the background.");
    }
    $("player-video").pause();
  } else if (!$("app").hidden && !$("view-cameras").hidden && !state.live) {
    loadCameras();
  }
});

enterApp().catch((e) => {
  showLogin();
  toast(String(e), { error: true });
});
