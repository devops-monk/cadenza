// Cadenza UI. No framework, no build step: talks to the Rust side through
// window.__TAURI__ (withGlobalTauri).

const T = window.__TAURI__;
const invoke = (cmd, args) => T.core.invoke(cmd, args);
const listen = (event, fn) => T.event.listen(event, (e) => fn(e.payload));
const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

const dialog = {
  save: (options) => (T.dialog ? T.dialog.save(options) : invoke("plugin:dialog|save", { options })),
  open: (options) => (T.dialog ? T.dialog.open(options) : invoke("plugin:dialog|open", { options })),
};
const reveal = (path) => (T.opener ? T.opener.revealItemInDir(path) : invoke("plugin:opener|reveal_item_in_dir", { paths: [path] }));

const openUrl = (url) => (T.opener ? T.opener.openUrl(url) : invoke("plugin:opener|open_url", { url }));

const state = {
  place: "",
  songEngine: "auto",
  coverArt: new Map(), // track id -> object URL of its embedded image
  view: "create",
  tab: "song",
  coverPath: null,
  coverInfo: null,
  remake: "cover",
  settings: null,
  system: null,
  catalog: null,
  engine: null,
  jobs: [],
  tracks: [],
  sessionStart: Date.now(),
  filter: "all",
  search: "",
  queue: [],
  current: null,
  drawerTrack: null,
  drawerTab: "lyrics",
};

// ------------------------------------------------------------------ helpers

function esc(text) {
  return String(text ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

function fmtTime(seconds) {
  if (!isFinite(seconds) || seconds < 0) seconds = 0;
  const m = Math.floor(seconds / 60);
  const s = Math.floor(seconds % 60);
  return `${m}:${String(s).padStart(2, "0")}`;
}

function fmtBytes(bytes) {
  if (!bytes) return "—";
  const gb = bytes / 1024 ** 3;
  return gb >= 1 ? `${gb.toFixed(2)} GB` : `${(bytes / 1024 ** 2).toFixed(0)} MB`;
}

function toast(message, bad = false) {
  const el = document.createElement("div");
  el.className = "toast" + (bad ? " bad" : "");
  el.textContent = message;
  $("#toasts").append(el);
  setTimeout(() => el.remove(), bad ? 7000 : 3500);
}

function hash(text) {
  let h = 2166136261;
  for (const ch of String(text)) h = Math.imul(h ^ ch.charCodeAt(0), 16777619);
  return h >>> 0;
}

/** Deterministic cover art: two-hue gradient with soft rings and a wave. */
// A track's embedded cover when it has one, else its generated art.
function artOf(track) {
  const url = state.coverArt.get(track.id);
  return url ? `<img src="${url}" alt="" />` : artSvg(track.id);
}

function artSvg(seed) {
  const h = hash(seed);
  const a = h % 360;
  const b = (a + 40 + ((h >> 9) % 120)) % 360;
  const cx = 20 + ((h >> 3) % 60);
  const cy = 20 + ((h >> 7) % 60);
  const amp = 6 + ((h >> 11) % 10);
  const id = "g" + h.toString(36);
  let wave = "M0 70";
  for (let x = 0; x <= 100; x += 10) wave += ` Q${x + 5} ${70 + (x % 20 ? amp : -amp)} ${x + 10} 70`;
  return `<svg viewBox="0 0 100 100" preserveAspectRatio="xMidYMid slice"><defs>
    <linearGradient id="${id}" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="hsl(${a} 85% 62%)"/><stop offset="1" stop-color="hsl(${b} 70% 32%)"/></linearGradient>
    <radialGradient id="${id}r" cx="${cx}%" cy="${cy}%" r="60%"><stop offset="0" stop-color="#fff" stop-opacity=".55"/><stop offset="1" stop-color="#fff" stop-opacity="0"/></radialGradient></defs>
    <rect width="100" height="100" fill="url(#${id})"/><rect width="100" height="100" fill="url(#${id}r)"/>
    <circle cx="${cx}" cy="${cy}" r="${18 + (h % 14)}" fill="none" stroke="#fff" stroke-opacity=".25" stroke-width="1.5"/>
    <circle cx="${cx}" cy="${cy}" r="${30 + (h % 18)}" fill="none" stroke="#fff" stroke-opacity=".14" stroke-width="1"/>
    <path d="${wave}" fill="none" stroke="#fff" stroke-opacity=".5" stroke-width="2"/></svg>`;
}

function kindLabel(kind) {
  return { song: "Song", cover: "Cover", remix: "Remix", variation: "Variation" }[kind] || "Song";
}

// --------------------------------------------------------------- navigation

function show(view) {
  state.view = view;
  $$(".nav button").forEach((b) => b.classList.toggle("active", b.dataset.view === view));
  $$(".view").forEach((v) => v.classList.toggle("active", v.id === `view-${view}`));
  if (view === "models") refreshCatalog();
  if (view === "settings") fillSettings();
  if (view === "library") renderLibrary();
  if (view === "home") renderHome();
}

$$(".nav button").forEach((b) => b.addEventListener("click", () => show(b.dataset.view)));
$$("[data-goto]").forEach((b) => b.addEventListener("click", () => show(b.dataset.goto)));

document.addEventListener("click", (e) => {
  const link = e.target.closest("[data-url]");
  if (link) openUrl(link.dataset.url).catch((error) => toast(String(error), true));
});

// ------------------------------------------------------------------- theme

function applyTheme(choice) {
  if (choice === "auto") document.documentElement.removeAttribute("data-theme");
  else document.documentElement.setAttribute("data-theme", choice);
  $$("[data-theme-choice]").forEach((b) => b.classList.toggle("active", b.dataset.themeChoice === choice));
  try { localStorage.setItem("cadenza-theme", choice); } catch {}
  drawWave();
}
$$("[data-theme-choice]").forEach((b) => b.addEventListener("click", () => applyTheme(b.dataset.themeChoice)));
let savedTheme = "auto";
try { savedTheme = localStorage.getItem("cadenza-theme") || "auto"; } catch {}

// ------------------------------------------------------------------ create

const IDEAS = [
  "compose a hindi song for my 3 years old son. his name is babu singh and he loves music and he goes to nursery and likes painting",
  "an upbeat 80s synth-pop anthem about driving through a neon city at midnight, female vocals",
  "a Bollywood romantic song about meeting again in the monsoon rain, soft male vocals, strings and tabla",
  "a warm acoustic folk ballad about my grandmother's kitchen on Sunday mornings",
  "a Sufi song about finding peace at a dargah at dawn, harmonium and hand claps, powerful male vocals",
  "lo-fi hip hop study beat with soft piano and vinyl crackle, instrumental",
  "a Hindi lori for my baby daughter Anaya, about the moon and the stars watching over her",
  "epic orchestral rock song for a marathon finish line, male vocals, huge choir",
  "a cheerful birthday song for my best friend Maya who loves cats and coffee",
  "a Spanish reggaeton summer track about dancing on the beach until sunrise",
  "a sad indie piano song about moving away from your hometown",
  "a Punjabi bhangra party song with dhol, for a wedding sangeet",
];

const form = {
  description: $("#description"),
  lyrics: $("#lyrics"),
  title: $("#title"),
  style: $("#style"),
  instrumental: $("#instrumental"),
  language: $("#language"),
  duration: $("#duration"),
  cot: $("#cot"),
  variations: $("#variations"),
  steps: $("#steps"),
  temperature: $("#temperature"),
  preset: $("#preset"),
  cfgScale: $("#cfgScale"),
  guideScore: $("#guideScore"),
  lmSeed: $("#lmSeed"),
  seed: $("#seed"),
};

function updateCounters() {
  $("#descCount").textContent = `${form.description.value.length}/500`;
  $("#durationValue").textContent = fmtTime(+form.duration.value);
  $("#stepsValue").textContent = form.steps.value;
  $("#temperatureValue").textContent = (+form.temperature.value).toFixed(2);
  form.lyrics.disabled = form.instrumental.checked;
  $("#writeLyrics").disabled = form.instrumental.checked;
}
["input", "change"].forEach((ev) => Object.values(form).forEach((el) => el.addEventListener(ev, updateCounters)));

// ------------------------------------------------------------ music model

const isCommercial = () => !!state.settings?.commercial;

function renderUse() {
  const commercial = isCommercial();
  $$("#useSeg button").forEach((b) => b.classList.toggle("active", (b.dataset.use === "commercial") === commercial));
  const yue = $('#engineSeg [data-engine="yue2"]');
  yue.disabled = commercial;
  yue.title = commercial ? "YuE2 is for personal use only" : "";
  $("#useHint").innerHTML = commercial
    ? `Only uses models that let you sell or monetise songs. ACE-Step always allows this; ACE Music while you earn under $500,000 a year. <button class="link" data-url="https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE">Read ACE Music's terms</button>`
    : "All models. Songs made with YuE2 can't be sold or monetised.";
  if (commercial && state.songEngine === "yue2") setSongEngine("auto");
  else refreshChoice();
}
$$("#useSeg button").forEach((b) =>
  b.addEventListener("click", async () => {
    try {
      state.settings = await invoke("save_settings", { settings: { ...state.settings, commercial: b.dataset.use === "commercial" } });
    } catch (e) {
      toast(String(e), true);
    }
    renderUse();
  }),
);

function setSongEngine(engine) {
  state.songEngine = engine;
  $$("#engineSeg button").forEach((b) => b.classList.toggle("active", b.dataset.engine === engine));
  $$(".yue-only").forEach((el) => (el.hidden = engine === "ace" || engine === "step"));
  const melody = $('#cot option[value="melody"]');
  melody.hidden = melody.disabled = engine === "ace" || engine === "step";
  if (melody.disabled && form.cot.value === "melody") form.cot.value = "full";
  // YuE2 stops at 6 minutes, the others at 10.
  form.duration.max = engine === "yue2" || !(aceInstalled() || stepInstalled() || goesRemote()) ? 360 : 600;
  updateCounters();
  refreshChoice();
}
$$("#engineSeg button").forEach((b) => b.addEventListener("click", () => setSongEngine(b.dataset.engine)));

const goesRemote = () => !!state.settings?.remote_code && state.tab !== "cover" && state.place === "remote";

function setPlace(place) {
  const paired = !!state.settings?.remote_code;
  state.place = paired ? place : "";
  $("#placeSeg").hidden = !paired || state.tab === "cover";
  $("#placeRemote").textContent = state.settings?.remote_name || "Other computer";
  $$("#placeSeg button").forEach((b) => b.classList.toggle("active", b.dataset.place === state.place));
  setSongEngine(state.songEngine);
  renderUse();
}
$$("#placeSeg button").forEach((b) => b.addEventListener("click", () => setPlace(b.dataset.place)));

const aceInstalled = () => !!state.engine?.ace && state.engine.ace.state !== "no_models";
const stepInstalled = () => !!state.engine?.step && state.engine.step.state !== "no_models";
const ENGINE_NAMES = { ace: "ACE Music", step: "ACE-Step", yue2: "YuE2" };

// Says which model the song would use, and why, as the form changes.
let choiceTimer = null;
let choiceTurn = 0;
function refreshChoice() {
  clearTimeout(choiceTimer);
  const turn = ++choiceTurn;
  choiceTimer = setTimeout(async () => {
    const hint = $("#engineHint");
    if (state.songEngine === "ace" && state.engine && !aceInstalled() && !goesRemote()) {
      hint.innerHTML = state.engine.ace.supported ? `Not downloaded yet. <button class="link" data-goto-models>Get it in Models →</button>` : "ACE Music does not run on this kind of computer.";
      return;
    }
    if (state.songEngine === "step" && state.engine && !stepInstalled() && !goesRemote()) {
      hint.innerHTML = state.engine.step.supported ? `Not downloaded yet. <button class="link" data-goto-models>Get it in Models →</button>` : "ACE-Step cannot be downloaded for this computer yet.";
      return;
    }
    try {
      const choice = await invoke("engine_choice", { request: readRequest() });
      // The other computer can answer late, after the form has moved on.
      if (turn !== choiceTurn) return;
      const name = ENGINE_NAMES[choice.engine];
      hint.textContent = [state.songEngine === "auto" ? `Will use ${name}: ${choice.reason}.` : "", choice.warning].filter(Boolean).join(" ");
    } catch (error) {
      if (turn === choiceTurn) hint.textContent = String(error);
    }
  }, goesRemote() ? 600 : 250);
}
$("#engineHint").addEventListener("click", (e) => e.target.closest("[data-goto-models]") && show("models"));
["input", "change"].forEach((ev) => $(".create-form").addEventListener(ev, refreshChoice));

$("#shuffleIdea").addEventListener("click", () => {
  const options = IDEAS.filter((idea) => idea !== form.description.value);
  form.description.value = options[Math.floor(Math.random() * options.length)];
  updateCounters();
  refreshChoice();
});

$$(".tabs .tab[data-tab]").forEach((tab) =>
  tab.addEventListener("click", () => {
    state.tab = tab.dataset.tab;
    $$(".tabs .tab[data-tab]").forEach((t) => t.classList.toggle("active", t === tab));
    $(".create").dataset.tab = state.tab;
    const cover = state.tab === "cover";
    $("#tabHint").textContent = cover
      ? "Pick a song you have. Get a new version of it in the style you describe."
      : "Write a prompt, and lyrics if you like. Get a song of your own.";
    $("#descLabel").textContent = cover ? "Style of the new version" : "Description";
    if (cover) renderRemakeNeed();
    setPlace(state.place);
    form.description.placeholder = cover ? "jazz funk with a female singer and a horn section" : IDEAS[0];
  })
);

// ------------------------------------------------------------------ genres

const STYLE_PLACEHOLDER = form.style.placeholder;

async function loadPresets() {
  state.presets = await invoke("style_presets");
  const groups = new Map();
  for (const p of state.presets) {
    if (!groups.has(p.group)) groups.set(p.group, []);
    groups.get(p.group).push(`<option value="${esc(p.id)}">${esc(p.label)}</option>`);
  }
  form.preset.insertAdjacentHTML("beforeend", [...groups].map(([group, options]) => `<optgroup label="${esc(group)}">${options.join("")}</optgroup>`).join(""));
}

form.preset.addEventListener("change", () => {
  const preset = (state.presets || []).find((p) => p.id === form.preset.value);
  const hint = $("#presetHint");
  hint.hidden = !preset;
  hint.textContent = preset ? `Sounds like: ${preset.tags}. Sung in ${preset.language} (change it under Advanced).` : "";
  form.style.placeholder = preset ? `From the genre: ${preset.tags}` : STYLE_PLACEHOLDER;
});

// ------------------------------------------------------------------ remake

const AUDIO_EXTENSIONS = ["mp3", "wav", "flac", "m4a", "aac", "mp4", "ogg", "oga", "aif", "aiff"];

async function chooseRecording(path) {
  const name = path.split(/[\\/]/).pop();
  const ext = name.includes(".") ? name.split(".").pop().toLowerCase() : "";
  if (!AUDIO_EXTENSIONS.includes(ext)) return toast(`${name} is not an audio file Cadenza can read.`, true);
  $("#coverName").textContent = name;
  $("#coverMeta").textContent = "Reading…";
  $("#coverPick").classList.add("has");
  formError("");
  try {
    const info = await invoke("audio_info", { path });
    state.coverPath = path;
    state.coverInfo = info;
    $("#coverMeta").textContent = `${fmtTime(info.duration)} long`;
    const max = Math.max(1, Math.floor(info.duration));
    for (const el of [$("#sourceStart"), $("#sourceEnd")]) el.max = max;
    $("#sourceStart").value = 0;
    $("#sourceEnd").value = Math.min(30, max);
    updateSection();
    // Rounded up to the slider's step, so the end of the song is not cut off.
    const step = Number(form.duration.step);
    form.duration.value = Math.min(Number(form.duration.max), Math.ceil(info.duration / step) * step);
    updateCounters();
  } catch (error) {
    state.coverPath = null;
    state.coverInfo = null;
    $("#coverPick").classList.remove("has");
    $("#coverName").textContent = name;
    $("#coverMeta").textContent = String(error);
  }
  renderRemakeNeed();
}

$("#coverPick").addEventListener("click", async () => {
  const path = await dialog.open({ multiple: false, directory: false, filters: [{ name: "Audio", extensions: AUDIO_EXTENSIONS }] });
  if (path) chooseRecording(typeof path === "string" ? path : path.path);
});

$$("#remakeSeg [data-remake]").forEach((b) =>
  b.addEventListener("click", () => {
    state.remake = b.dataset.remake;
    $$("#remakeSeg [data-remake]").forEach((x) => x.classList.toggle("active", x === b));
    $(".remake-cover").hidden = state.remake !== "cover";
    $(".remake-continue").hidden = state.remake !== "continue";
    renderRemakeNeed();
  })
);

// A song is at most 6:00 and at least 20 s of it must be new.
const MAX_SECTION_SECONDS = 340;

function updateSection(changed) {
  const start = $("#sourceStart");
  const end = $("#sourceEnd");
  if (Number(end.value) <= Number(start.value)) {
    if (changed === start) end.value = Math.min(Number(end.max), Number(start.value) + 1);
    else start.value = Math.max(0, Number(end.value) - 1);
  }
  if (Number(end.value) - Number(start.value) > MAX_SECTION_SECONDS) {
    if (changed === start) end.value = Number(start.value) + MAX_SECTION_SECONDS;
    else start.value = Number(end.value) - MAX_SECTION_SECONDS;
  }
  $("#sourceStartValue").textContent = fmtTime(Number(start.value));
  $("#sourceEndValue").textContent = fmtTime(Number(end.value));
}
$("#sourceStart").addEventListener("input", (e) => updateSection(e.target));
$("#sourceEnd").addEventListener("input", (e) => updateSection(e.target));

// Remakes need one more model each; say which, and fetch it in one click.
function renderRemakeNeed() {
  const c = state.catalog;
  const box = $("#remakeNeed");
  if (!c || state.tab !== "cover") return (box.hidden = true);
  const pairs = state.remake === "continue" ? [["tokenizer-q8", "mert-q8"], ["tokenizer-f32", "mert-f32"]] : [["sheetsage-q8", "mert-q8"], ["sheetsage-f32", "mert-f32"]];
  const entry = (id) => c.entries.find((e) => e.id === id) || {};
  if (pairs.some((pair) => pair.every((id) => entry(id).installed))) return (box.hidden = true);
  const missing = pairs[0].map(entry).filter((e) => !e.installed);
  const busy = missing.every((e) => e.downloading || (progress[e.id] && BUSY.includes(progress[e.id].state)));
  const bytes = missing.reduce((n, e) => n + Math.max(0, (e.bytes || 0) - (e.partial || 0)), 0);
  box.hidden = false;
  $("#remakeNeedText").textContent = busy
    ? `Downloading ${missing.map((e) => e.label).join(" and ")}…`
    : `This kind of remake needs ${missing.map((e) => e.label).join(" and ")} (${fmtBytes(bytes)}), once.`;
  $("#remakeDownload").hidden = busy;
}

$("#remakeDownload").addEventListener("click", async () => {
  try {
    const started = await invoke("download_required", { remake: state.remake });
    for (const id of started) {
      const e = state.catalog.entries.find((x) => x.id === id);
      if (e) progress[id] = { id, state: "running", downloaded: e.partial, total: e.bytes, bytes_per_sec: 0 };
    }
  } catch (error) {
    toast(String(error), true);
  }
  refreshCatalog();
});

// Drag a song from Finder or Explorer onto the window.
if (T.event) {
  const pick = () => $("#coverPick");
  T.event.listen("tauri://drag-enter", () => state.view === "create" && pick().classList.add("drop"));
  T.event.listen("tauri://drag-leave", () => pick().classList.remove("drop"));
  T.event.listen("tauri://drag-drop", (event) => {
    pick().classList.remove("drop");
    const path = (event.payload && event.payload.paths || [])[0];
    if (!path) return;
    if (state.tab !== "cover") $('.tabs .tab[data-tab="cover"]').click();
    show("create");
    chooseRecording(path);
  });
}

function readRequest() {
  const number = (el) => (el.value.trim() === "" ? null : Number(el.value));
  return {
    description: form.description.value.trim(),
    lyrics: form.instrumental.checked ? "" : form.lyrics.value,
    title: form.title.value.trim(),
    style: form.style.value.trim(),
    instrumental: form.instrumental.checked,
    language: form.language.value,
    duration: Number(form.duration.value),
    cot: form.cot.value,
    steps: Number(form.steps.value),
    variations: Number(form.variations.value),
    temperature: Number(form.temperature.value) === 1 ? null : Number(form.temperature.value),
    preset: form.preset.value,
    cfg_scale: form.cfgScale.value ? Number(form.cfgScale.value) : null,
    guide_score: form.guideScore.checked,
    lm_seed: number(form.lmSeed),
    seed: number(form.seed),
    cover_audio: state.tab === "cover" ? state.coverPath : null,
    melody_only: $("#melodyOnly").checked,
    remake: state.remake,
    source_start: Number($("#sourceStart").value),
    source_end: Number($("#sourceEnd").value),
    engine: state.songEngine,
    commercial: isCommercial(),
    place: state.place,
  };
}

function formError(message) {
  const el = $("#formError");
  el.hidden = !message;
  el.textContent = message || "";
  if (message && /Open Models/.test(message)) {
    const go = document.createElement("button");
    go.className = "btn ghost small";
    go.textContent = "Open Models →";
    go.addEventListener("click", () => show("models"));
    el.append(go);
  }
}

async function createSong(request) {
  formError("");
  if (state.tab === "cover" && !request.cover_audio) return formError("Choose the song to remake.");
  if (state.tab === "cover" && !request.description && !request.style) return formError("Describe the style of the new version, e.g. “acoustic folk with a male singer”.");
  if (!request.description && !request.lyrics.trim()) return formError("Describe the song you want.");
  try {
    const job = await invoke("create_song", { request });
    addJob(job);
    show("create");
  } catch (error) {
    formError(String(error));
  }
}

$("#createBtn").addEventListener("click", () => createSong(readRequest()));
form.description.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) createSong(readRequest());
});

// While writing, the same button cancels; the writer holds the song queue.
let writing = false;
let stopWriting = false;
$("#writeLyrics").addEventListener("click", async () => {
  const button = $("#writeLyrics");
  if (writing) {
    stopWriting = true;
    invoke("cancel_job", { id: "write-lyrics" }).catch((error) => toast(`Could not cancel: ${error}`, true));
    return;
  }
  const request = readRequest();
  if (!request.description) return formError("Describe the song first, then let the model write the lyrics.");
  formError("");
  writing = true;
  stopWriting = false;
  const label = button.innerHTML;
  const title = button.title;
  button.innerHTML = `<span class="spark">✦</span> Writing… cancel`;
  button.title = "Stop writing lyrics";
  try {
    const written = await invoke("write_lyrics", { request });
    form.lyrics.value = written.lyrics;
    if (!form.title.value.trim()) form.title.value = written.title;
    if (!form.style.value.trim()) form.style.value = written.style;
    $("#advanced").open = true;
    toast("Lyrics written — edit anything you like, then Create.");
  } catch (error) {
    if (stopWriting) toast("Stopped writing lyrics");
    else formError(String(error));
  } finally {
    writing = false;
    button.innerHTML = label;
    button.title = title;
    updateCounters();
  }
});

// -------------------------------------------------------------------- jobs

// The job event for a new job can arrive before create_song returns; keep the
// newer state rather than overwriting it with the "queued" snapshot.
function addJob(job) {
  if (!state.jobs.some((j) => j.id === job.id)) upsertJob(job);
}

function upsertJob(job) {
  const index = state.jobs.findIndex((j) => j.id === job.id);
  if (index >= 0) state.jobs[index] = job;
  else state.jobs.unshift(job);
  renderSession();
}

function jobRow(job) {
  const active = job.state === "running" || job.state === "queued";
  const elapsed = active && job.state === "running" ? ` · ${fmtTime((Date.now() - job.started_at) / 1000)}` : "";
  const sub = job.state === "error" ? "Failed" : job.state === "cancelled" ? "Cancelled" : `${job.place ? job.place + " · " : job.remote ? "For another computer · " : ""}${job.engine ? job.engine + " · " : ""}${job.stage}${job.detail ? " — " + job.detail : ""}${elapsed}`;
  return `<div class="track job ${job.state}" data-job="${job.id}">
    <div class="job-art"><div class="bars"><i></i><i></i><i></i><i></i><i></i></div></div>
    <div class="track-text"><strong>${esc(job.title)}</strong><span>${esc(sub)}</span>
      ${active ? '<div class="progress-line"></div>' : ""}
      ${job.error ? `<div class="job-error">${esc(job.error)}</div>` : ""}</div>
    <div class="track-actions">
      ${active ? `<button class="btn ghost small" data-cancel="${job.id}">Cancel</button>` : `<button class="icon-btn" data-dismiss="${job.id}" title="Dismiss"><svg viewBox="0 0 24 24"><path d="M6 6l12 12M18 6 6 18"/></svg></button>`}
    </div></div>`;
}

function trackRow(track) {
  const playing = state.current && state.current.id === track.id;
  const meta = [kindLabel(track.kind), track.duration ? fmtTime(track.duration) : null, new Date(track.created_at).toLocaleDateString()].filter(Boolean).join(" · ");
  return `<div class="track ${playing ? "playing" : ""}" data-track="${track.id}">
    <div class="art">${artOf(track)}</div>
    <div class="track-text" data-open="${track.id}"><strong>${esc(track.title)}</strong><span>${esc(meta)}</span></div>
    <div class="track-actions">
      <button class="icon-btn ${track.favorite ? "on" : ""}" data-fav="${track.id}" title="Favourite"><svg viewBox="0 0 24 24"><path d="M12 21s-7.5-4.6-9.6-9.2C.9 8.4 3 4.5 6.6 4.5c2.1 0 3.6 1.2 4.4 2.6.8-1.4 2.3-2.6 4.4-2.6 3.6 0 5.7 3.9 4.2 7.3C19.5 16.4 12 21 12 21z"/></svg></button>
      <button class="icon-btn" data-save="${track.id}" title="Save as…"><svg viewBox="0 0 24 24"><path d="M12 4v11M7 10l5 5 5-5M5 20h14"/></svg></button>
      <button class="icon-btn" data-delete="${track.id}" title="Delete"><svg viewBox="0 0 24 24"><path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13"/></svg></button>
      <button class="play" data-play="${track.id}" title="Play"><svg viewBox="0 0 24 24" class="fill"><path d="${playing && !audio.paused ? "M7 5h4v14H7zM13 5h4v14h-4z" : "M8 5v14l11-7z"}"/></svg></button>
    </div></div>`;
}

function sessionTracks() {
  return state.tracks.filter((t) => new Date(t.created_at).getTime() >= state.sessionStart - 1000);
}

function renderSession() {
  const jobs = state.jobs.filter((j) => j.state !== "done");
  const tracks = sessionTracks();
  $("#sessionList").innerHTML = jobs.map(jobRow).join("") + tracks.map(trackRow).join("");
  $("#sessionEmpty").hidden = jobs.length + tracks.length > 0;
}

// Elapsed time on running jobs.
setInterval(() => {
  if (state.jobs.some((j) => j.state === "running")) renderSession();
}, 1000);

// ----------------------------------------------------------------- library

async function loadTracks() {
  state.tracks = await invoke("list_tracks");
  await Promise.all(state.tracks.filter((t) => t.cover && !state.coverArt.has(t.id)).map(loadCover));
  renderSession();
  if (state.view === "library") renderLibrary();
  if (state.view === "home") renderHome();
}

async function loadCover(track) {
  try {
    const bytes = new Uint8Array(await invoke("track_cover", { id: track.id }));
    const type = bytes[0] === 0x89 ? "image/png" : "image/jpeg";
    if (state.coverArt.has(track.id)) URL.revokeObjectURL(state.coverArt.get(track.id));
    state.coverArt.set(track.id, URL.createObjectURL(new Blob([bytes], { type })));
  } catch {
    // The generated art stands in.
  }
}

const COVER_IMAGE_FILTER = [{ name: "Image", extensions: ["jpg", "jpeg", "png"] }];
const pickedPath = (picked) => (typeof picked === "string" ? picked : picked?.path);
const chooseCoverImage = async () => pickedPath(await dialog.open({ multiple: false, directory: false, filters: COVER_IMAGE_FILTER }));

async function setTrackCover(track) {
  const image = await chooseCoverImage();
  if (!image) return;
  try {
    Object.assign(track, await invoke("set_track_cover", { id: track.id, image }));
    await loadCover(track);
    if (state.drawerTrack === track) paintDrawerCover(track);
    refreshTrackViews();
    toast("Cover added. Save as… to get the MP3 with it.");
  } catch (e) {
    toast(String(e), true);
  }
}

function paintDrawerCover(track) {
  $("#drawerArt").innerHTML = artOf(track);
  $("#drawerCover").textContent = track.cover ? "Change cover…" : "Add cover…";
  $("#drawerCover").hidden = !!track.format?.startsWith("wav");
}

// Any MP3 from disk: the original stays as it is, the result is a new file.
$("#coverFile").addEventListener("click", async () => {
  const source = pickedPath(await dialog.open({ multiple: false, directory: false, filters: [{ name: "MP3", extensions: ["mp3"] }] }));
  if (!source) return;
  const image = await chooseCoverImage();
  if (!image) return;
  const destination = await dialog.save({ defaultPath: source.replace(/\.mp3$/i, "") + " (with cover).mp3", filters: [{ name: "MP3", extensions: ["mp3"] }] });
  if (!destination) return;
  try {
    await invoke("add_cover_to_file", { source, image, destination });
    toast("Saved the MP3 with its cover");
  } catch (e) {
    toast(String(e), true);
  }
});

function filteredTracks() {
  const q = state.search.toLowerCase();
  return state.tracks.filter((t) => {
    if (state.filter === "fav" && !t.favorite) return false;
    const remake = t.kind === "cover" || t.kind === "remix";
    if (state.filter === "song" && remake) return false;
    if (state.filter === "cover" && !remake) return false;
    if (!q) return true;
    return [t.title, t.lyrics, t.style, t.description].some((field) => (field || "").toLowerCase().includes(q));
  });
}

function renderLibrary() {
  const tracks = filteredTracks();
  $("#libraryList").innerHTML = tracks.map(trackRow).join("");
  $("#libraryEmpty").hidden = tracks.length > 0;
}

$("#librarySearch").addEventListener("input", (e) => {
  state.search = e.target.value;
  renderLibrary();
});
$$("#libraryFilter button").forEach((b) =>
  b.addEventListener("click", () => {
    state.filter = b.dataset.filter;
    $$("#libraryFilter button").forEach((x) => x.classList.toggle("active", x === b));
    renderLibrary();
  })
);
$("#openLibraryDir").addEventListener("click", async () => {
  try { await reveal(await invoke("library_dir")); } catch (e) { toast(String(e), true); }
});

async function saveTrack(id) {
  const name = await invoke("track_file_name", { id });
  const ext = name.split(".").pop();
  const destination = await dialog.save({ defaultPath: name, filters: [{ name: ext.toUpperCase(), extensions: [ext] }] });
  if (!destination) return;
  try {
    await invoke("export_track", { id, destination });
    toast("Saved");
  } catch (e) {
    toast(String(e), true);
  }
}

async function toggleFavorite(id) {
  const track = state.tracks.find((t) => t.id === id);
  if (!track) return;
  const updated = await invoke("update_track", { id, favorite: !track.favorite });
  Object.assign(track, updated);
  refreshTrackViews();
}

async function deleteTrack(id) {
  const track = state.tracks.find((t) => t.id === id);
  if (!track) return;
  const ok = T.dialog ? await T.dialog.ask(`Delete “${track.title}”? This removes the audio file.`, { title: "Delete track", kind: "warning" }) : confirm(`Delete “${track.title}”?`);
  if (!ok) return;
  if (state.current && state.current.id === id) stopPlayback();
  await invoke("delete_track", { id });
  state.tracks = state.tracks.filter((t) => t.id !== id);
  closeDrawer();
  refreshTrackViews();
}

function refreshTrackViews() {
  renderSession();
  if (state.view === "library") renderLibrary();
  if (state.view === "home") renderHome();
  updatePlayerMeta();
}

// One delegated handler for every track list.
document.addEventListener("click", (e) => {
  const target = e.target.closest("[data-play],[data-fav],[data-save],[data-delete],[data-open],[data-cancel],[data-dismiss]");
  if (!target) return;
  const d = target.dataset;
  const list = target.closest(".track-list");
  if (d.play) {
    if (state.current && state.current.id === d.play) togglePlay();
    else playTrack(d.play, queueFor(list));
  } else if (d.fav) toggleFavorite(d.fav);
  else if (d.save) saveTrack(d.save);
  else if (d.delete) deleteTrack(d.delete);
  else if (d.open) openDrawer(d.open);
  else if (d.cancel) invoke("cancel_job", { id: d.cancel }).then((job) => {
    if (job) upsertJob(job);
    else { state.jobs = state.jobs.filter((j) => j.id !== d.cancel); renderSession(); }
  }).catch((error) => toast(`Could not cancel: ${error}`, true));
  else if (d.dismiss) {
    invoke("dismiss_job", { id: d.dismiss });
    state.jobs = state.jobs.filter((j) => j.id !== d.dismiss);
    renderSession();
  }
});

function queueFor(list) {
  if (!list) return state.tracks.map((t) => t.id);
  return $$("[data-track]", list).map((el) => el.dataset.track);
}

// ------------------------------------------------------------------ drawer

function openDrawer(id) {
  const track = state.tracks.find((t) => t.id === id);
  if (!track) return;
  state.drawerTrack = track;
  paintDrawerCover(track);
  $("#drawerTitle").value = track.title;
  const meta = [kindLabel(track.kind), track.duration ? fmtTime(track.duration) : null, new Date(track.created_at).toLocaleString(), engineOf(track), useOf(track)].filter(Boolean);
  $("#drawerMeta").textContent = meta.join(" · ");
  $("#drawer").hidden = false;
  renderDrawerTab();
}

function engineOf(track) {
  const [family, size] = (track.backbone || "").split("-");
  if (track.engine === "step") return `ACE-Step 1.5 ${(track.backbone || "").replace("step-", "").replace("xl", "XL").replace("-", " ")}`.trim();
  const name = track.engine === "ace" ? "ACE Music" : family ? "YuE2" : "";
  return name && size ? `${name} ${track.engine === "ace" ? size : size.toUpperCase()}` : name;
}

/** What the licence of the model lets people do with the song. */
const useOf = (track) => (track.engine === "step" ? "Commercial use allowed" : track.engine === "ace" ? "Commercial use allowed (under $500,000 a year)" : engineOf(track) ? "Personal use only" : "");

function renderDrawerTab() {
  const t = state.drawerTrack;
  if (!t) return;
  $$("[data-dtab]").forEach((b) => b.classList.toggle("active", b.dataset.dtab === state.drawerTab));
  const body = $("#drawerBody");
  const seeds = `\n\nComposition seed: ${t.lm_seed ?? "—"}\nSound seed: ${t.seed ?? "—"}`;
  const content = {
    lyrics: t.instrumental ? "Instrumental" : t.lyrics,
    style: t.style,
    score: t.abc || "No score: this song was made with the score turned off.",
    prompt: (t.description || "—") + seeds,
  }[state.drawerTab];
  body.classList.toggle("mono", state.drawerTab === "score");
  body.textContent = content || "—";
}

function closeDrawer() {
  $("#drawer").hidden = true;
  state.drawerTrack = null;
}

$$("[data-dtab]").forEach((b) => b.addEventListener("click", () => { state.drawerTab = b.dataset.dtab; renderDrawerTab(); }));
$$("#drawer [data-close]").forEach((el) => el.addEventListener("click", closeDrawer));
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !$("#drawer").hidden) closeDrawer();
  if (e.code === "Space" && !/INPUT|TEXTAREA|SELECT/.test(document.activeElement.tagName) && state.current) {
    e.preventDefault();
    togglePlay();
  }
});
$("#drawerTitle").addEventListener("change", async (e) => {
  const t = state.drawerTrack;
  if (!t) return;
  Object.assign(t, await invoke("update_track", { id: t.id, title: e.target.value }));
  refreshTrackViews();
});
$("#drawerPlay").addEventListener("click", () => state.drawerTrack && playTrack(state.drawerTrack.id, state.tracks.map((t) => t.id)));
$("#drawerCover").addEventListener("click", () => state.drawerTrack && setTrackCover(state.drawerTrack));
$("#drawerSave").addEventListener("click", () => state.drawerTrack && saveTrack(state.drawerTrack.id));
$("#drawerDelete").addEventListener("click", () => state.drawerTrack && deleteTrack(state.drawerTrack.id));
$("#drawerVariation").addEventListener("click", async () => {
  const t = state.drawerTrack;
  if (!t) return;
  try {
    const job = await invoke("create_song", { request: { description: t.description, parent_id: t.id, title: t.title, steps: Number(form.steps.value) } });
    addJob(job);
    closeDrawer();
    show("create");
    toast("Re-rendering with a new sound seed");
  } catch (e) {
    toast(String(e), true);
  }
});
$("#drawerReuse").addEventListener("click", () => {
  const t = state.drawerTrack;
  if (!t) return;
  form.description.value = t.description || "";
  form.lyrics.value = t.instrumental ? "" : t.lyrics;
  form.style.value = t.style;
  form.instrumental.checked = t.instrumental;
  form.title.value = "";
  $("#advanced").open = true;
  updateCounters();
  closeDrawer();
  show("create");
});

// ------------------------------------------------------------------ player

const audio = $("#audio");
const wave = $("#wave");
const player = { url: null, peaks: [], loop: false, muted: false };
audio.volume = 0.9;

async function playTrack(id, queue) {
  const track = state.tracks.find((t) => t.id === id);
  if (!track) return;
  state.queue = queue && queue.length ? queue : state.tracks.map((t) => t.id);
  state.current = track;
  updatePlayerMeta();
  try {
    const buffer = await invoke("track_audio", { id });
    if (player.url) URL.revokeObjectURL(player.url);
    const type = track.format === "wav" ? "audio/wav" : "audio/mpeg";
    const blob = new Blob([buffer], { type });
    player.url = URL.createObjectURL(blob);
    audio.src = player.url;
    await audio.play();
    computePeaks(buffer.slice ? buffer.slice(0) : buffer);
  } catch (e) {
    toast(`Could not play: ${e}`, true);
  }
}

function stopPlayback() {
  audio.pause();
  audio.removeAttribute("src");
  state.current = null;
  player.peaks = [];
  updatePlayerMeta();
  drawWave();
}

function togglePlay() {
  if (!state.current) {
    const first = sessionTracks()[0] || state.tracks[0];
    if (first) playTrack(first.id);
    return;
  }
  if (audio.paused) audio.play();
  else audio.pause();
}

function step(delta) {
  if (!state.current) return;
  const index = state.queue.indexOf(state.current.id);
  const next = state.queue[index + delta];
  if (next) playTrack(next, state.queue);
  else if (delta < 0) audio.currentTime = 0;
}

async function computePeaks(arrayBuffer) {
  player.peaks = [];
  drawWave();
  try {
    const context = new (window.AudioContext || window.webkitAudioContext)();
    const decoded = await context.decodeAudioData(arrayBuffer);
    const data = decoded.getChannelData(0);
    const count = 220;
    const size = Math.floor(data.length / count);
    const peaks = [];
    for (let i = 0; i < count; i++) {
      let max = 0;
      for (let j = i * size; j < (i + 1) * size; j += 16) max = Math.max(max, Math.abs(data[j]));
      peaks.push(max);
    }
    const top = Math.max(...peaks, 0.01);
    player.peaks = peaks.map((p) => p / top);
    context.close();
  } catch {
    player.peaks = [];
  }
  drawWave();
}

function drawWave() {
  if (!wave) return;
  const ratio = window.devicePixelRatio || 1;
  const width = wave.clientWidth;
  const height = wave.clientHeight;
  if (!width) return;
  wave.width = width * ratio;
  wave.height = height * ratio;
  const ctx = wave.getContext("2d");
  ctx.scale(ratio, ratio);
  ctx.clearRect(0, 0, width, height);
  const styles = getComputedStyle(document.documentElement);
  const base = styles.getPropertyValue("--line").trim() || "#ddd";
  const played = ctx.createLinearGradient(0, 0, width, 0);
  played.addColorStop(0, "#ffb048");
  played.addColorStop(0.45, "#ff4d8d");
  played.addColorStop(1, "#7c5cff");
  const bars = Math.max(20, Math.floor(width / 4));
  const progress = audio.duration ? audio.currentTime / audio.duration : 0;
  for (let i = 0; i < bars; i++) {
    const p = player.peaks.length ? player.peaks[Math.floor((i / bars) * player.peaks.length)] : 0.12 + 0.08 * Math.sin(i * 0.7);
    const h = Math.max(2, p * (height - 4));
    const x = i * 4;
    ctx.fillStyle = i / bars < progress ? played : base;
    ctx.fillRect(x, (height - h) / 2, 2, h);
  }
}

wave.addEventListener("click", (e) => {
  if (!audio.duration) return;
  const rect = wave.getBoundingClientRect();
  audio.currentTime = ((e.clientX - rect.left) / rect.width) * audio.duration;
});
window.addEventListener("resize", drawWave);

function updatePlayerMeta() {
  const t = state.current;
  $("#playerTitle").textContent = t ? t.title : "Nothing playing";
  $("#playerKind").textContent = t ? kindLabel(t.kind) : "—";
  $("#playerArt").innerHTML = t ? artOf(t) : "";
  $("#favBtn").classList.toggle("on", !!(t && t.favorite));
  $("#playIcon").setAttribute("d", audio.paused ? "M8 5v14l11-7z" : "M7 5h4v14H7zM13 5h4v14h-4z");
  $("#player").classList.toggle("playing", !audio.paused);
  $$(".track[data-track]").forEach((row) => {
    const playing = t && row.dataset.track === t.id;
    row.classList.toggle("playing", !!playing);
    const icon = $(".play path", row);
    if (icon) icon.setAttribute("d", playing && !audio.paused ? "M7 5h4v14H7zM13 5h4v14h-4z" : "M8 5v14l11-7z");
  });
}

audio.addEventListener("timeupdate", () => {
  $("#curTime").textContent = fmtTime(audio.currentTime);
  drawWave();
});
audio.addEventListener("loadedmetadata", () => ($("#durTime").textContent = fmtTime(audio.duration)));
audio.addEventListener("play", updatePlayerMeta);
audio.addEventListener("pause", updatePlayerMeta);
audio.addEventListener("ended", () => {
  if (player.loop) {
    audio.currentTime = 0;
    audio.play();
  } else step(1);
});

$("#playBtn").addEventListener("click", togglePlay);
$("#prevBtn").addEventListener("click", () => step(-1));
$("#nextBtn").addEventListener("click", () => step(1));
$("#favBtn").addEventListener("click", () => state.current && toggleFavorite(state.current.id));
$("#dlBtn").addEventListener("click", () => state.current && saveTrack(state.current.id));
$("#lyricsBtn").addEventListener("click", () => state.current && openDrawer(state.current.id));
$("#loopBtn").addEventListener("click", () => {
  player.loop = !player.loop;
  $("#loopBtn").classList.toggle("on", player.loop);
});
$("#volume").addEventListener("input", (e) => {
  audio.volume = Number(e.target.value);
  audio.muted = false;
  $("#volWaves").style.opacity = 1;
});
$("#muteBtn").addEventListener("click", () => {
  audio.muted = !audio.muted;
  $("#volWaves").style.opacity = audio.muted ? 0.15 : 1;
});

// -------------------------------------------------------------------- home

function renderHome() {
  const chips = IDEAS.slice(1, 7).map((idea) => `<button class="chip" data-idea="${esc(idea)}">${esc(idea.length > 46 ? idea.slice(0, 44) + "…" : idea)}</button>`);
  $("#heroChips").innerHTML = chips.join("");
  $("#homeRecent").innerHTML = state.tracks.slice(0, 5).map(trackRow).join("") || `<p class="muted small">Nothing yet.</p>`;
  renderChecklist();
}

$("#heroChips").addEventListener("click", (e) => {
  const chip = e.target.closest("[data-idea]");
  if (chip) $("#heroPrompt").value = chip.dataset.idea;
});
$("#heroGo").addEventListener("click", () => {
  const text = $("#heroPrompt").value.trim();
  if (!text) return $("#heroPrompt").focus();
  form.description.value = text;
  updateCounters();
  show("create");
  createSong(readRequest());
});

function renderChecklist() {
  const c = state.catalog;
  const s = state.settings;
  const e = state.engine;
  if (!c || !s || !e) return;
  const installed = (id) => c.entries.some((x) => x.id === id && x.installed);
  const llm = state.llm || {};
  const llmReady = !!llm.ready;
  const llmText = llm.ready ? `Language model: ${llm.provider === "builtin" ? "built-in" : llm.provider === "ollama" ? "Ollama" : "OpenAI-compatible"}${llm.model ? ` (${llm.model})` : ""}` : "Language model ready (writes lyrics)";
  const items = [
    s.remote_code && s.use_remote
      ? { done: true, text: `Music made on ${s.remote_name}` }
      : aceInstalled()
      ? { done: true, text: "Music model: ACE Music" }
      : stepInstalled()
      ? { done: true, text: "Music model: ACE-Step" }
      : { done: !!e.executable && installed(s.backbone) && installed("yue-vae") && (!s.use_companion || installed("yue-companion")), text: "A music model downloaded (ACE Music or YuE2)", hint: e.executable ? "" : "The YuE2 engine is not built: run scripts/build-engine.sh, or use ACE Music", goto: "models" },
    { done: llmReady, text: llmText, goto: "models" },
  ];
  if (s.remote_code && s.use_remote && !llmReady) items.pop();
  const allDone = items.every((i) => i.done);
  $("#setupCard").hidden = allDone;
  $("#checklist").innerHTML = items
    .map((i) => `<li class="${i.done ? "done" : ""}"><span class="tick">${i.done ? "✓" : ""}</span>${esc(i.text)}${i.hint ? ` <span class="muted small">— ${esc(i.hint)}</span>` : ""}<span class="spacer"></span>${i.done ? "" : `<button class="btn ghost small" data-goto-btn="${i.goto}">Set up</button>`}</li>`)
    .join("");
  $$("[data-goto-btn]").forEach((b) => b.addEventListener("click", () => show(b.dataset.gotoBtn)));
}

// ------------------------------------------------------------------ engine

const canSing = () => !!(state.settings?.remote_code && state.settings.use_remote) || !!state.engine && (["running", "starting", "stopped"].includes(state.engine.state) || aceInstalled() || stepInstalled());

const ENGINE_LABELS = {
  running: "Engine ready",
  starting: "Engine starting…",
  stopped: "Engine idle",
  no_models: "Models needed",
  no_engine: "Engine not built",
};

async function refreshEngine() {
  state.engine = await invoke("engine_status");
  const pill = $("#enginePill");
  const { state: yue, ace, step } = state.engine;
  // The one that is busy speaks for all; else any that could start.
  const order = ["running", "starting", "stopped"];
  const best = order.find((s) => s === yue || s === ace.state || s === step.state) || yue;
  const who = best === "stopped" || !order.includes(best) ? "" : ace.state === best ? "ACE Music" : step.state === best ? "ACE-Step" : "YuE2";
  pill.dataset.state = best;
  $(".label", pill).textContent = (ENGINE_LABELS[best] || best).replace("Engine", who || "Engine");
  const notice = $("#engineNotice");
  if (state.engine.state === "no_engine" && ace.state === "no_models" && step.state === "no_models") {
    notice.hidden = false;
    notice.textContent = "The yue-server engine is not built yet. In the project folder run:\n  ./scripts/build-engine.sh\nor point Settings → yue-server path at an existing build.";
  } else if (state.engine.message || ace.message || step.message) {
    notice.hidden = false;
    notice.textContent = [["YuE2", state.engine.message], ["ACE Music", ace.message], ["ACE-Step", step.message]].filter(([, m]) => m).map(([n, m]) => `${n} stopped:\n${m}`).join("\n\n");
  } else notice.hidden = true;
  renderChecklist();
  setSongEngine(state.songEngine);
}
$("#enginePill").addEventListener("click", () => show(canSing() ? "settings" : "models"));

// ------------------------------------------------------------------ models

const progress = {};
const BUSY = ["running", "verifying", "preparing"];

async function refreshCatalog() {
  [state.catalog, state.llm] = await Promise.all([invoke("catalog"), invoke("llm_status").catch(() => null)]);
  for (const p of state.catalog.progress) if (BUSY.includes(p.state)) progress[p.id] = p;
  renderModels();
  renderChecklist();
}

function modelRow(entry, { selectable, selected, recommended, largest }) {
  const p = progress[entry.id];
  let side;
  if (entry.downloading || (p && BUSY.includes(p.state))) {
    const pct = p && p.total ? Math.round((p.downloaded / p.total) * 100) : 0;
    const text = p && p.state === "verifying" ? "Verifying…" : p && p.state === "preparing" ? "Setting up, up to 20 minutes…" : p ? `${pct}% · ${fmtBytes(p.downloaded)} · ${(p.bytes_per_sec / 1024 ** 2).toFixed(1)} MB/s` : "Starting…";
    side = `<div class="bar"><div class="track-bar"><div class="fill-bar" style="width:${pct}%"></div></div><div class="bar-text">${text}</div></div>
      <button class="btn ghost small" data-dl-cancel="${entry.id}">Cancel</button>`;
  } else if (entry.installed) {
    side = `<span class="badge ok">Downloaded</span><button class="icon-btn" data-dl-delete="${entry.id}" title="Delete"><svg viewBox="0 0 24 24"><path d="M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13"/></svg></button>`;
  } else if (entry.local) {
    side = `<span class="small" style="color:var(--bad)">File not found</span><button class="icon-btn" data-dl-delete="${entry.id}" title="Remove from the list"><svg viewBox="0 0 24 24"><path d="M6 6l12 12M18 6 6 18"/></svg></button>`;
  } else {
    // ACE sizes share files: what is here already is not a broken download.
    const more = ["ace", "step"].includes(entry.kind) && entry.partial > 0;
    const resume = more ? `Get (${fmtBytes(Math.max(entry.bytes - entry.partial, 1))} more)` : entry.partial > 0 ? "Resume" : "Download";
    side = `${p && p.state === "error" ? `<span class="small" style="color:var(--bad)" title="${esc(p.error)}">Failed</span>` : ""}<button class="btn primary small" data-dl-start="${entry.id}" ${entry.blocked ? "disabled" : ""}>${resume}</button>${entry.custom ? `<button class="icon-btn" data-dl-delete="${entry.id}" title="Remove from the list"><svg viewBox="0 0 24 24"><path d="M6 6l12 12M18 6 6 18"/></svg></button>` : ""}`;
  }
  const radio = selectable ? `<button class="radio ${selected ? "on" : ""}" data-select="${entry.id}" title="Use this one" ${entry.blocked ? "disabled" : ""}></button>` : `<span class="radio fixed"></span>`;
  const meta = [
    entry.bytes ? `<span>${fmtBytes(entry.bytes)}</span>` : "",
    entry.ram_gb ? `<span>· ${entry.ram_gb} GB+ memory</span>` : "",
    recommended ? `<span class="badge rec">Best for this computer</span>` : "",
    largest ? `<span class="badge max">Largest it can run</span>` : "",
    entry.problem ? `<span class="model-warn">${esc(entry.problem)}</span>` : "",
    selected ? `<span class="badge">In use</span>` : "",
  ].join("");
  return `<div class="model ${selected ? "selected" : ""} ${entry.blocked ? "blocked" : ""}">${radio}
    <div><div class="model-name">${esc(entry.label)}</div><div class="model-note">${esc(entry.note)}</div><div class="model-meta">${meta}</div></div>
    <div class="model-side">${side}</div></div>`;
}

function renderModels() {
  const c = state.catalog;
  const s = state.settings;
  if (!c || !s) return;
  const sys = state.system || {};
  const by = (kinds) => c.entries.filter((e) => kinds.includes(e.kind));
  renderMachine();
  $("#modelsAce").innerHTML = by(["ace"]).map((e) => modelRow(e, { selectable: true, selected: e.id === s.ace_model, recommended: e.id === sys.recommended_ace, largest: e.id === sys.largest_ace })).join("");
  const stepReady = !!state.engine?.step?.supported;
  $("#stepSoon").hidden = stepReady || !state.engine;
  $("#modelsStep").innerHTML = by(["step"]).map((e) => modelRow({ ...e, blocked: e.blocked || (!stepReady && !e.installed) }, { selectable: true, selected: e.id === s.step_model, recommended: e.id === sys.recommended_step })).join("");
  $("#modelsMusic").innerHTML = [
    ...by(["backbone"]).map((e) => modelRow(e, { selectable: true, selected: e.id === s.backbone, recommended: e.id === sys.recommended_backbone, largest: e.id === sys.largest_backbone })),
    ...by(["vae", "companion"]).map((e) => modelRow(e, { selectable: false })),
  ].join("");
  $("#modelsLlm").innerHTML = [
    ...by(["llm_runtime"]).map((e) => modelRow(e, { selectable: false })),
    ...by(["llm"]).map((e) => modelRow(e, { selectable: true, selected: s.llm_provider === "builtin" && e.id === s.llm_model, recommended: e.id === sys.recommended_llm, largest: e.id === sys.largest_llm })),
  ].join("");
  $("#modelsCovers").innerHTML = by(["transcriber", "tokenizer", "transcriber_base"]).map((e) => modelRow(e, { selectable: false })).join("");
  const free = c.free_bytes != null ? ` · ${fmtBytes(c.free_bytes)} free` : "";
  $("#modelsMeta").textContent = `${c.models_dir}${free}`;
  renderNeeded();
  renderRemakeNeed();
}

// What this computer is, and what suits it, at the top of the page.
function renderMachine() {
  const sys = state.system;
  const box = $("#machine");
  box.hidden = !sys;
  if (!sys) return;
  const label = (id) => state.catalog.entries.find((e) => e.id === id)?.label;
  const row = (name, best, largest) =>
    `<tr><th>${name}</th><td>${esc(label(best) || "Nothing fits")}</td><td>${esc(label(largest) || "Nothing fits")}</td></tr>`;
  const gpu = sys.gpu.vendor === "apple" ? "" : sys.gpu.vendor ? ` · ${sys.gpu.name}, ${Math.round(sys.gpu.vram_gb)} GB` : " · no NVIDIA or AMD graphics card found";
  const picks = [["ace_model", sys.recommended_ace], ["backbone", sys.recommended_backbone], ["llm_model", sys.recommended_llm]].filter(([key, id]) => id && state.settings[key] !== id);
  box.innerHTML = `<div class="machine-head"><div><h3>This computer</h3><p class="muted small">${esc(sys.cpu)} · ${Math.round(sys.ram_gb)} GB memory${esc(gpu)}</p></div>
    ${picks.length ? `<button class="btn ghost small" id="usePicks">Use the best picks</button>` : ""}</div>
    <table><thead><tr><th></th><th>Best for it</th><th>Largest it can run</th></tr></thead><tbody>
    ${row("ACE Music", sys.recommended_ace, sys.largest_ace)}${row("YuE2", sys.recommended_backbone, sys.largest_backbone)}${row("Lyrics", sys.recommended_llm, sys.largest_llm)}</tbody></table>
    <p class="hint">Estimates from the memory each model needs. You can pick any size below; one that is too big runs slowly or stops.</p>`;
  $("#usePicks")?.addEventListener("click", async () => {
    try {
      state.settings = await invoke("save_settings", { settings: { ...state.settings, ...Object.fromEntries(picks) } });
      toast("Using the best picks. Download any that are missing.");
    } catch (error) {
      toast(String(error), true);
    }
    refreshCatalog();
    refreshEngine();
  });
}

async function addOwnModel(source) {
  const button = $("#ownModelAdd");
  const error = $("#ownModelError");
  error.hidden = true;
  if (!source) return $("#ownModel").focus();
  button.disabled = true;
  button.textContent = "Checking…";
  try {
    const item = await invoke("model_add", { source });
    $("#ownModel").value = "";
    if (item.local) {
      state.settings = await invoke("save_settings", { settings: { ...state.settings, llm_model: item.id, llm_provider: "builtin" } });
      toast(`Using ${item.label}`);
    } else toast(`${item.label} added. Download it, then select it.`);
    await refreshCatalog();
  } catch (e) {
    error.textContent = String(e);
    error.hidden = false;
  } finally {
    button.disabled = false;
    button.textContent = "Add";
  }
}
$("#ownModelAdd").addEventListener("click", () => addOwnModel($("#ownModel").value.trim()));
$("#ownModel").addEventListener("keydown", (e) => e.key === "Enter" && addOwnModel(e.target.value.trim()));
$("#ownModelFile").addEventListener("click", async () => {
  const path = pickedPath(await dialog.open({ multiple: false, directory: false, filters: [{ name: "GGUF model", extensions: ["gguf"] }] }));
  if (path) addOwnModel(path);
});
$("#ownServer").addEventListener("click", () => {
  show("settings");
  setProvider("ollama");
});

// Everything a first song needs, in one button.
function renderNeeded() {
  const c = state.catalog;
  const s = state.settings;
  const llm = state.llm || {};
  const yueReady = state.engine && ["running", "starting", "stopped"].includes(state.engine.state);
  const ids = s.engine === "ace" ? [s.ace_model] : s.engine === "step" ? [s.step_model] : s.engine === "auto" && (aceInstalled() || stepInstalled()) && !yueReady ? [] : [s.backbone, "yue-vae", "yue-companion"];
  if (!llm.ready) ids.push("llama-runtime", s.llm_model);
  if (s.remote_code && s.use_remote) ids.length = 0;
  const missing = ids.map((id) => c.entries.find((e) => e.id === id)).filter((e) => e && !e.installed);
  const busy = missing.filter((e) => e.downloading || (progress[e.id] && BUSY.includes(progress[e.id].state)));
  const banner = $("#needBanner");
  banner.hidden = missing.length === 0;
  if (!missing.length) return;
  const bytes = missing.reduce((n, e) => n + Math.max(0, e.bytes - (e.partial || 0)), 0);
  $("#needTitle").textContent = busy.length === missing.length ? "Downloading what's needed…" : "A few downloads before your first song";
  const via = llm.ready && llm.provider !== "builtin" ? ` Lyrics will come from ${llm.provider === "ollama" ? "Ollama" : "your server"}${llm.model ? ` (${llm.model})` : ""}.` : "";
  $("#needText").textContent = `Missing: ${missing.map((e) => e.label).join(", ")}.${via}`;
  const button = $("#downloadRequired");
  button.disabled = busy.length === missing.length;
  button.textContent = bytes ? `Download what's needed (${fmtBytes(bytes)})` : "Download what's needed";
}

$("#downloadRequired").addEventListener("click", async () => {
  try {
    const started = await invoke("download_required");
    for (const id of started) {
      const entry = state.catalog.entries.find((x) => x.id === id);
      if (entry) progress[id] = { id, state: "running", downloaded: entry.partial, total: entry.bytes, bytes_per_sec: 0 };
    }
    toast(started.length ? `Downloading ${started.length} file${started.length > 1 ? "s" : ""}` : "Everything is already downloading");
  } catch (err) {
    toast(String(err), true);
  }
  refreshCatalog();
});

$("#view-models").addEventListener("click", async (e) => {
  const t = e.target.closest("[data-dl-start],[data-dl-cancel],[data-dl-delete],[data-select]");
  if (!t) return;
  const d = t.dataset;
  try {
    if (d.dlStart) {
      const entry = state.catalog.entries.find((x) => x.id === d.dlStart);
      if (state.catalog.free_bytes != null && entry.bytes - (entry.partial || 0) > state.catalog.free_bytes) {
        toast(`Not enough disk space for ${entry.label} (${fmtBytes(entry.bytes)}).`, true);
        return;
      }
      if (entry.problem && T.dialog && !(await T.dialog.ask(`${entry.label}: ${entry.problem}. Download it anyway?`, { title: "Large model", kind: "warning" }))) return;
      const started = await invoke("download_start", { id: d.dlStart });
      for (const id of started) {
        const e = state.catalog.entries.find((x) => x.id === id);
        if (e) progress[id] = { id, state: "running", downloaded: e.partial, total: e.bytes, bytes_per_sec: 0 };
      }
      if (started.length > 1) toast(`Also downloading what ${entry.label} needs to work`);
    } else if (d.dlCancel) {
      await invoke("download_cancel", { id: d.dlCancel });
    } else if (d.dlDelete) {
      const entry = state.catalog.entries.find((x) => x.id === d.dlDelete);
      const ok = T.dialog ? await T.dialog.ask(entry.local ? `Remove ${entry.label} from the list? Your file stays where it is.` : entry.custom ? `Delete ${entry.label} and take it off the list?` : `Delete ${entry.label}? You can download it again later.`, { title: "Delete model", kind: "warning" }) : confirm("Delete?");
      if (!ok) return;
      await invoke("model_delete", { id: d.dlDelete });
      state.settings = await invoke("get_settings");
    } else if (d.select) {
      const entry = state.catalog.entries.find((x) => x.id === d.select);
      const next = { ...state.settings };
      if (entry.kind === "backbone") next.backbone = entry.id;
      else if (entry.kind === "ace") next.ace_model = entry.id;
      else if (entry.kind === "step") next.step_model = entry.id;
      else {
        next.llm_model = entry.id;
        next.llm_provider = "builtin";
      }
      state.settings = await invoke("save_settings", { settings: next });
      toast(`Using ${entry.label}`);
    }
  } catch (err) {
    toast(String(err), true);
  }
  refreshCatalog();
  refreshEngine();
});

// ---------------------------------------------------------------- settings

function fillSettings() {
  const s = state.settings;
  const c = state.catalog;
  if (!s) return;
  const options = (kind, selected) =>
    (c ? c.entries.filter((e) => e.kind === kind) : []).map((e) => `<option value="${e.id}" ${e.id === selected ? "selected" : ""}>${esc(e.label)}${e.installed ? "" : " (not downloaded)"}</option>`).join("");
  $("#llmModel").innerHTML = options("llm", s.llm_model);
  $("#backbone").innerHTML = options("backbone", s.backbone);
  $("#aceModel").innerHTML = options("ace", s.ace_model);
  $("#stepModel").innerHTML = options("step", s.step_model);
  $("#engineDefault").value = s.engine;
  $("#ollamaUrl").value = s.ollama_url;
  $("#ollamaModel").value = s.ollama_model;
  $("#openaiUrl").value = s.openai_url;
  $("#openaiModel").value = s.openai_model;
  $("#openaiKey").value = s.openai_key;
  $("#unloadLlm").checked = s.unload_llm_before_music;
  $("#keepLoaded").checked = s.keep_loaded;
  $("#useCompanion").checked = s.use_companion;
  $("#maxSeq").value = s.max_seq ?? "";
  $("#outputFormat").value = s.output_format;
  $("#mp3Bitrate").value = String(s.mp3_bitrate);
  $("#enginePath").value = s.engine_path;
  $("#modelsDir").value = s.models_dir;
  setProvider(s.llm_provider);
  refreshComputers();
  refreshStorage();
  const sys = state.system;
  if (sys) $("#systemInfo").textContent = `${sys.cpu} · ${sys.cores} cores · ${sys.ram_gb} GB memory · ${sys.os} (${sys.arch}). ${sys.gpu.name && sys.gpu.vendor !== "apple" ? `Graphics: ${sys.gpu.name}, ${Math.round(sys.gpu.vram_gb)} GB. ` : ""}The music engines and llama.cpp run on the graphics processor.`;
}

let storage = null;

async function refreshStorage() {
  try {
    storage = await invoke("storage_info");
  } catch {
    return;
  }
  if (!storage) return;
  const total = storage.models_bytes + storage.runtime_bytes + storage.library_bytes;
  const pct = (bytes) => (total ? `${(bytes / total) * 100}%` : "0");
  $("#storageBar .seg-models").style.width = pct(storage.models_bytes);
  $("#storageBar .seg-runtime").style.width = pct(storage.runtime_bytes);
  $("#storageBar .seg-songs").style.width = pct(storage.library_bytes);
  $("#storageModels").textContent = storage.models_bytes ? fmtBytes(storage.models_bytes) : "None";
  $("#storageModelsMeta").textContent = storage.models_count ? `${storage.models_count} file${storage.models_count === 1 ? "" : "s"} · ${storage.models_dir}` : storage.models_dir;
  $("#storageRuntime").textContent = storage.runtime_bytes ? fmtBytes(storage.runtime_bytes) : "None";
  $("#storageSongs").textContent = storage.library_bytes ? fmtBytes(storage.library_bytes) : "None";
  $("#storageSongsMeta").textContent = `${storage.library_count} track${storage.library_count === 1 ? "" : "s"}`;
  $("#storageFree").textContent = `Using ${fmtBytes(total)} in all${storage.free_bytes != null ? ` · ${fmtBytes(storage.free_bytes)} free on this disk` : ""}.`;
  $("#removeAllModels").disabled = !(storage.models_bytes + storage.runtime_bytes);
}

$$("[data-reveal]").forEach((b) =>
  b.addEventListener("click", async () => {
    const path = storage && storage[b.dataset.reveal];
    if (!path) return;
    try { await reveal(path); } catch (e) { toast(String(e), true); }
  })
);

$("#removeAllModels").addEventListener("click", async () => {
  if (!storage) return;
  const size = fmtBytes(storage.models_bytes + storage.runtime_bytes);
  const message = `Remove all downloaded models, the llama.cpp runtime and the ACE tools (${size})?\n\nYour songs are kept. You can download models again from the Models page.`;
  const ok = T.dialog ? await T.dialog.ask(message, { title: "Remove all models", kind: "warning" }) : confirm(message);
  if (!ok) return;
  try {
    const freed = await invoke("remove_all_models");
    toast(`Removed. ${fmtBytes(freed)} freed.`);
  } catch (e) {
    toast(String(e), true);
  }
  refreshStorage();
  refreshCatalog();
  refreshEngine();
});

let provider = "builtin";
function setProvider(value) {
  provider = value;
  $$("#providerSeg button").forEach((b) => b.classList.toggle("active", b.dataset.provider === value));
  $$(".provider-pane").forEach((p) => p.classList.toggle("active", p.dataset.pane === value));
}
$$("#providerSeg button").forEach((b) => b.addEventListener("click", () => setProvider(b.dataset.provider)));

function readSettings() {
  return {
    ...state.settings,
    llm_provider: provider,
    llm_model: $("#llmModel").value || state.settings.llm_model,
    engine: $("#engineDefault").value || state.settings.engine,
    ace_model: $("#aceModel").value || state.settings.ace_model,
    step_model: $("#stepModel").value || state.settings.step_model,
    backbone: $("#backbone").value || state.settings.backbone,
    ollama_url: $("#ollamaUrl").value.trim(),
    ollama_model: $("#ollamaModel").value.trim(),
    openai_url: $("#openaiUrl").value.trim(),
    openai_model: $("#openaiModel").value.trim(),
    openai_key: $("#openaiKey").value,
    unload_llm_before_music: $("#unloadLlm").checked,
    keep_loaded: $("#keepLoaded").checked,
    use_companion: $("#useCompanion").checked,
    max_seq: $("#maxSeq").value ? Number($("#maxSeq").value) : null,
    output_format: $("#outputFormat").value,
    mp3_bitrate: Number($("#mp3Bitrate").value),
    engine_path: $("#enginePath").value.trim(),
    models_dir: $("#modelsDir").value.trim(),
  };
}

async function saveSettings(quiet = false) {
  try {
    state.settings = await invoke("save_settings", { settings: readSettings() });
    state.songEngine = state.settings.engine;
    setPlace(state.settings.use_remote ? "remote" : "here");
    if (!quiet) {
      $("#saveState").textContent = "Saved";
      setTimeout(() => ($("#saveState").textContent = ""), 2000);
    }
    refreshEngine();
    refreshCatalog();
  } catch (e) {
    toast(String(e), true);
  }
}
$("#saveSettings").addEventListener("click", () => saveSettings());

$("#llmTest").addEventListener("click", async () => {
  await saveSettings(true);
  const out = $("#llmTestResult");
  out.textContent = "Loading the model and asking it something…";
  try {
    out.textContent = "✓ " + (await invoke("llm_test"));
  } catch (e) {
    out.textContent = "✗ " + e;
  }
});

$("#ollamaRefresh").addEventListener("click", async () => {
  try {
    const models = await invoke("ollama_models", { url: $("#ollamaUrl").value });
    $("#ollamaList").innerHTML = models.map((m) => `<option value="${esc(m)}">`).join("");
    toast(models.length ? `${models.length} Ollama models found` : "Ollama has no models yet: ollama pull gemma3:12b");
    if (models.length && !$("#ollamaModel").value) $("#ollamaModel").value = models[0];
  } catch (e) {
    toast(String(e), true);
  }
});

$("#openaiRefresh").addEventListener("click", async () => {
  try {
    const models = await invoke("server_models", { url: $("#openaiUrl").value, key: $("#openaiKey").value });
    $("#openaiList").innerHTML = models.map((m) => `<option value="${esc(m)}">`).join("");
    toast(models.length ? `${models.length} models found. Click the model box to pick one.` : "The server lists no models; type the name.");
    if (models.length === 1 && !$("#openaiModel").value) $("#openaiModel").value = models[0];
  } catch (e) {
    toast(String(e), true);
  }
});

// --------------------------------------------------------- other computers

const showError = (el, message) => {
  el.hidden = !message;
  el.textContent = message || "";
};

function renderShare(info) {
  $("#shareOn").checked = info.on;
  $("#shareCodeRow").hidden = !info.code;
  $("#shareCode").value = info.code || "";
  showError($("#shareError"), info.error);
}

async function refreshComputers() {
  const s = state.settings;
  $("#remoteForm").hidden = !!s.remote_code;
  $("#remoteOn").hidden = !s.remote_code;
  renderShare(await invoke("share_info"));
  if (!s.remote_code) return;
  const line = $("#remoteState");
  line.textContent = `${s.remote_name}: checking…`;
  try {
    const hello = await invoke("remote_status");
    const models = [hello.ace, hello.step, hello.yue2].filter(Boolean).join(", ") || "no music model downloaded there yet";
    line.textContent = `Connected to ${hello.name} (${hello.hardware}): ${models}`;
    showError($("#remoteError"), "");
  } catch (e) {
    line.textContent = `${s.remote_name}: not reachable`;
    showError($("#remoteError"), String(e));
  }
}

async function setShare(on, renew = false) {
  try {
    renderShare(await invoke("share_set", { on, renew }));
  } catch (e) {
    showError($("#shareError"), String(e));
  }
  state.settings = await invoke("get_settings");
}
$("#shareOn").addEventListener("change", (e) => setShare(e.target.checked));
$("#shareRenew").addEventListener("click", async () => {
  await setShare(true, true);
  toast("New code made. The old one no longer works.");
});
$("#shareCopy").addEventListener("click", async () => {
  const input = $("#shareCode");
  try {
    await navigator.clipboard.writeText(input.value);
  } catch {
    input.select();
    document.execCommand("copy");
  }
  toast("Connection code copied");
});

async function connectRemote(code) {
  const button = $("#remoteConnect");
  showError($("#remoteError"), "");
  button.disabled = true;
  try {
    const hello = await invoke("remote_connect", { code });
    $("#remoteCode").value = "";
    state.settings = await invoke("get_settings");
    toast(hello ? `Connected to ${hello.name}. New songs are made there.` : "Disconnected. Songs are made on this computer.");
    setPlace(hello ? "remote" : "here");
    await refreshComputers();
    renderChecklist();
  } catch (e) {
    showError($("#remoteError"), String(e));
  }
  button.disabled = false;
}
$("#remoteConnect").addEventListener("click", () => {
  const code = $("#remoteCode").value.trim();
  if (code) connectRemote(code);
  else $("#remoteCode").focus();
});
$("#remoteForget").addEventListener("click", () => connectRemote(""));

$("#engineStart").addEventListener("click", async () => {
  await saveSettings(true);
  toast("Starting the engine…");
  try {
    await invoke("engine_start");
    toast("Engine ready");
  } catch (e) {
    toast(String(e), true);
  }
  refreshEngine();
});
$("#engineStop").addEventListener("click", async () => {
  await invoke("engine_stop");
  refreshEngine();
});
$("#engineLogBtn").addEventListener("click", async () => {
  const log = $("#engineLog");
  log.hidden = !log.hidden;
  if (!log.hidden) {
    log.textContent = (await invoke("engine_log")).join("\n") || "The engine has not written anything yet.";
    log.scrollTop = log.scrollHeight;
  }
});

// ------------------------------------------------------------------ events

listen("job", (job) => {
  upsertJob(job);
  if (job.state === "done") {
    loadTracks().then(() => {
      if (job.remote) return;
      toast(`“${job.title}” is ready`);
      if (!state.current || audio.paused) {
        const first = job.track_ids[0];
        if (first) playTrack(first, sessionTracks().map((t) => t.id));
      }
    });
  }
  if (job.state === "error") toast(`“${job.title}” failed`, true);
  if (job.state === "running") refreshEngine();
});
listen("library", () => loadTracks());
listen("jobs", async () => {
  state.jobs = await invoke("list_jobs");
  renderSession();
});
listen("engine", () => refreshEngine());
listen("download", (p) => {
  progress[p.id] = p;
  if (p.state === "done") toast(`${(state.catalog?.entries.find((e) => e.id === p.id) || {}).label || p.id} downloaded`);
  if (p.state === "error") toast(`Download failed: ${p.error}`, true);
  if (p.state !== "running" && p.state !== "preparing") {
    refreshCatalog();
    refreshEngine();
    if (state.view === "settings") refreshStorage();
  } else if (state.view === "models") renderModels();
  else if (state.view === "create") renderRemakeNeed();
});
listen("engine-log", (line) => {
  const log = $("#engineLog");
  if (!log.hidden) {
    log.textContent += "\n" + line;
    log.scrollTop = log.scrollHeight;
  }
  // The latest engine line is the most honest progress there is.
  const running = state.jobs.find((j) => j.state === "running");
  if (running && /Composing|Starting|Re-render/.test(running.stage)) {
    running.detail = line.replace(/^\[[^\]]*\]\s*/, "").slice(0, 90);
    renderSession();
  }
});

// -------------------------------------------------------------------- boot

(async function boot() {
  applyTheme(savedTheme);
  updateCounters();
  $(".create").dataset.tab = "song";
  try {
    [state.settings, state.system] = await Promise.all([invoke("get_settings"), invoke("system_info")]);
    state.jobs = await invoke("list_jobs");
    await Promise.all([refreshCatalog(), refreshEngine(), loadTracks(), loadPresets()]);
    const ready = canSing();
    state.songEngine = state.settings.engine;
    setPlace(state.settings.use_remote ? "remote" : "here");
    show(ready ? "create" : "home");
  } catch (e) {
    toast(String(e), true);
  }
  drawWave();
})();
