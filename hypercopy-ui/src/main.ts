import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow, ProgressBarStatus } from "@tauri-apps/api/window";
import { open } from "@tauri-apps/plugin-dialog";

type ClipboardFiles = { sources: string[]; is_move: boolean };
type Launch = { paste_destination: string | null; clipboard: ClipboardFiles | null };
type PastePreview = { items: number; conflicts: number; examples: string[] };
type Overwrite = "replace" | "keep-both" | "newer" | "skip";
type Failure = { path: string; error: string };
type TransferSummary = { skipped: number; failures: Failure[]; cancelled: boolean };
type Progress = {
  percent: number;
  bytes_done: number;
  total_bytes: number;
  speed_bps: number;
  current_file: string;
  files_done: number;
  total_files: number;
  paused: boolean;
};

const byId = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;

const views = {
  home: byId("home-view"),
  conflict: byId("conflict-view"),
  progress: byId("progress-view"),
  result: byId("result-view"),
};

function show(view: keyof typeof views) {
  for (const [name, element] of Object.entries(views)) {
    element.hidden = name !== view;
  }
}

/** Sets the title bar too: Tauri does not copy the page title to the window. */
let currentTitle = "";
function setTitle(title: string) {
  if (title === currentTitle) return;
  currentTitle = title;
  document.title = title;
  getCurrentWindow().setTitle(title).catch(() => {});
}

/** Progress on the taskbar button, as Explorer shows it: green, yellow when paused, red on errors. */
let currentTaskbar = "";
function setTaskbar(status: ProgressBarStatus, progress = 0) {
  const key = `${status}:${Math.round(progress)}`;
  if (key === currentTaskbar) return;
  currentTaskbar = key;
  getCurrentWindow().setProgressBar({ status, progress: Math.round(progress) }).catch(() => {});
}

/**
 * Ends the app. In Tauri the page's own window.close() only tears down the web view and leaves
 * an empty window behind. Destroy skips the close request, which the backend refuses while a
 * copy is running; every caller runs once the copy has stopped.
 */
function closeWindow() {
  getCurrentWindow().destroy().catch(() => window.close());
}

function baseName(path: string) {
  return path.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || path;
}

/** "a", "a and b", "a, b and 3 more" */
function listNames(names: string[]) {
  if (names.length <= 2) return names.join(" and ");
  return `${names.slice(0, 2).join(", ")} and ${(names.length - 2).toLocaleString()} more`;
}

function plural(count: number, one: string, many: string) {
  return `${count.toLocaleString()} ${count === 1 ? one : many}`;
}

// ── Where the transfer started from, and how far it has got ──
// Opened from the Start menu, the window starts on the home view and goes back to it;
// opened by "Paste with HyperCopy", it closes instead.
let openedFromHome = false;
let phase: "idle" | "preparing" | "running" | "done" = "idle";
let transferIsMove = false;

function leave() {
  phase = "idle";
  if (openedFromHome) {
    setTitle("HyperCopy");
    setTaskbar(ProgressBarStatus.None);
    show("home");
  } else {
    closeWindow();
  }
}

// ── Progress view ──
const operationInfo = byId<HTMLDivElement>("operation-info");
const percentComplete = byId<HTMLDivElement>("percent-complete");
const progressBarFill = byId<HTMLDivElement>("progress-bar-fill");
const progressBar = document.querySelector(".progress-bar-container") as HTMLDivElement;
const speedDisplay = byId<HTMLDivElement>("speed-display");
const currentFileDisplay = byId<HTMLSpanElement>("current-file-display");
const timeRemainingDisplay = byId<HTMLSpanElement>("time-remaining-display");
const itemsRemainingDisplay = byId<HTMLSpanElement>("items-remaining-display");

const btnToggleDetails = byId<HTMLButtonElement>("btn-toggle-details");
const detailsSection = byId<HTMLDivElement>("details-section");
const toggleArrow = byId<HTMLSpanElement>("toggle-arrow");
const toggleText = byId<HTMLSpanElement>("toggle-text");

const btnCancel = byId<HTMLButtonElement>("btn-cancel");
const btnPause = byId<HTMLButtonElement>("btn-pause");

let detailsCollapsed = false;

// Speed history for graphing
const speedHistory: number[] = [];
const maxHistoryLength = 50;

btnToggleDetails.addEventListener("click", () => {
  detailsCollapsed = !detailsCollapsed;
  if (detailsCollapsed) {
    detailsSection.classList.add("collapsed");
    toggleArrow.innerText = "▼";
    toggleText.innerText = "More details";
  } else {
    detailsSection.classList.remove("collapsed");
    toggleArrow.innerText = "▲";
    toggleText.innerText = "Fewer details";
  }
});

btnCancel.addEventListener("click", async () => {
  // Nothing has been copied yet while the destination is being checked.
  if (phase === "preparing") {
    leave();
    return;
  }
  try {
    await invoke("cancel_copy");
  } catch (err) {
    console.error("Failed to cancel copy:", err);
  }
});

function updatePauseButton(paused: boolean) {
  btnPause.setAttribute("title", paused ? "Resume" : "Pause");
  btnPause.setAttribute("aria-label", paused ? "Resume copy" : "Pause copy");
  btnPause.classList.toggle("is-paused", paused);
  document.body.classList.toggle("is-paused", paused);
  btnPause.innerHTML = paused
    ? `<svg width="12" height="12" viewBox="0 0 24 24"><path fill="currentColor" d="M8 5v14l11-7z"/></svg>`
    : `<svg width="12" height="12" viewBox="0 0 24 24"><path fill="currentColor" d="M6 19h4V5H6v14zm8-14v14h4V5h-4z"/></svg>`;
}

btnPause.addEventListener("click", async () => {
  btnPause.disabled = true;
  try {
    updatePauseButton(await invoke("toggle_copy_pause") as boolean);
  } catch (err) {
    console.error("Failed to toggle pause:", err);
  } finally {
    btnPause.disabled = phase !== "running";
  }
});

function formatSize(bytes: number) {
  const kb = 1024;
  const mb = kb * 1024;
  const gb = mb * 1024;
  if (bytes > gb) return (bytes / gb).toFixed(2) + " GB";
  if (bytes > mb) return (bytes / mb).toFixed(2) + " MB";
  if (bytes > kb) return (bytes / kb).toFixed(2) + " KB";
  return bytes + " B";
}

function formatTime(seconds: number) {
  if (seconds === Infinity || isNaN(seconds)) return "Calculating...";
  if (seconds < 1) return "Less than a second";

  const hrs = Math.floor(seconds / 3600);
  const mins = Math.floor((seconds % 3600) / 60);
  const secs = Math.floor(seconds % 60);

  const parts = [];
  if (hrs > 0) parts.push(`${hrs} hour${hrs > 1 ? 's' : ''}`);
  if (mins > 0) parts.push(`${mins} minute${mins > 1 ? 's' : ''}`);
  if (secs > 0 || parts.length === 0) parts.push(`${secs} second${secs > 1 ? 's' : ''}`);

  return parts.join(", ");
}

function updateChart(speedBps: number) {
  speedHistory.push(speedBps);
  if (speedHistory.length > maxHistoryLength) {
    speedHistory.shift();
  }

  const maxSpeed = Math.max(...speedHistory, 1024 * 1024); // scale to at least 1MB/s
  const width = document.querySelector(".chart-grid")?.clientWidth || 446;
  const height = 100;

  const points = speedHistory.map((val, idx) => {
    const x = (idx / (maxHistoryLength - 1)) * width;
    const y = height - (val / maxSpeed) * 80; // keep some padding at top
    return `${x.toFixed(1)},${y.toFixed(1)}`;
  });

  if (points.length > 0) {
    const linePath = "M " + points.join(" L ");
    const fillPath = `${linePath} L ${(points.length - 1) * (width / (maxHistoryLength - 1))},${height} L 0,${height} Z`;
    document.getElementById("speed-path")?.setAttribute("d", fillPath);
  }
}

function setPercent(percent: number) {
  percentComplete.innerText = percent.toFixed(0) + "% complete";
  progressBarFill.style.width = percent + "%";
  progressBar.setAttribute("aria-valuenow", String(Math.round(percent)));
}

function showProgress(sources: string[], destination: string, isMove: boolean) {
  const what = sources.length === 1 ? baseName(sources[0]) : plural(sources.length, "item", "items");
  operationInfo.innerText = `${isMove ? "Moving" : "Copying"} ${what} to ${baseName(destination)}`;
  setPercent(0);
  speedHistory.length = 0;
  document.getElementById("speed-path")?.setAttribute("d", "");
  speedDisplay.innerText = "Speed: 0 B/s";
  currentFileDisplay.innerText = "Checking the destination...";
  timeRemainingDisplay.innerText = "Calculating...";
  itemsRemainingDisplay.innerText = "Calculating...";
  updatePauseButton(false);
  btnPause.disabled = true;
  document.body.classList.remove("is-complete");
  setTitle("0% complete");
  setTaskbar(ProgressBarStatus.Indeterminate);
  show("progress");
}

listen<Progress>("copy-progress", (event) => {
  if (phase !== "running") return;
  const p = event.payload;
  updatePauseButton(Boolean(p.paused));

  setPercent(p.percent);
  setTitle(p.percent.toFixed(0) + "% complete");
  setTaskbar(p.paused ? ProgressBarStatus.Paused : ProgressBarStatus.Normal, p.percent);

  // Speed & Graph
  speedDisplay.innerText = "Speed: " + formatSize(p.speed_bps) + "/s";
  updateChart(p.speed_bps);

  // Current file
  currentFileDisplay.innerText = p.current_file || "Scanning...";

  // Time remaining, from the average speed over the last few seconds: the latest sample
  // swings with every small file.
  const remainingBytes = p.total_bytes - p.bytes_done;
  const averageSpeed = speedHistory.reduce((sum, speed) => sum + speed, 0) / speedHistory.length;
  const timeSecs = averageSpeed > 0 ? remainingBytes / averageSpeed : Infinity;
  timeRemainingDisplay.innerText = formatTime(timeSecs);

  // Items remaining
  const remainingFiles = p.total_files - p.files_done;
  itemsRemainingDisplay.innerText = `${remainingFiles.toLocaleString()} (${formatSize(remainingBytes)})`;
});

listen<TransferSummary>("copy-done", (event) => {
  phase = "done";
  btnPause.disabled = true;
  const { skipped, failures, cancelled } = event.payload;
  if (cancelled) {
    closeWindow();
    return;
  }

  const skippedText = skipped > 0 ? `${plural(skipped, "existing file was", "existing files were")} skipped.` : "";
  if (failures.length > 0) {
    const done = `Everything else was ${transferIsMove ? "moved" : "copied"}.`;
    showResult(`Finished with ${plural(failures.length, "error", "errors")}`, `${done} ${skippedText}`, failures);
    return;
  }

  operationInfo.innerText = skipped > 0
    ? `Transfer complete · ${plural(skipped, "existing file", "existing files")} skipped`
    : "Transfer complete";
  setPercent(100);
  setTitle("Transfer complete");
  setTaskbar(ProgressBarStatus.Normal, 100);
  document.body.classList.add("is-complete");
  setTimeout(() => closeWindow(), skipped > 0 ? 1600 : 800);
});

// ── Result view: a transfer that could not start, or finished with errors ──
const resultList = byId<HTMLUListElement>("result-list");
const btnResultBack = byId<HTMLButtonElement>("btn-result-back");
const maxFailuresShown = 200;

function showResult(title: string, text: string, failures: Failure[] = []) {
  byId("result-title").textContent = title;
  byId("result-text").textContent = text;
  const items = failures.slice(0, maxFailuresShown).map((failure) => {
    const item = document.createElement("li");
    const path = document.createElement("span");
    path.className = "result-path";
    path.textContent = failure.path;
    path.title = failure.path;
    const error = document.createElement("span");
    error.className = "result-error";
    error.textContent = failure.error;
    item.append(path, error);
    return item;
  });
  if (failures.length > maxFailuresShown) {
    const more = document.createElement("li");
    more.textContent = `…and ${(failures.length - maxFailuresShown).toLocaleString()} more`;
    items.push(more);
  }
  resultList.replaceChildren(...items);
  resultList.hidden = failures.length === 0;
  btnResultBack.hidden = !openedFromHome;
  setTitle(title);
  setTaskbar(failures.length > 0 ? ProgressBarStatus.Error : ProgressBarStatus.None, 100);
  show("result");
}

btnResultBack.addEventListener("click", leave);
byId("btn-result-close").addEventListener("click", () => closeWindow());

// ── Conflict prompt ──
let answerConflict: ((choice: Overwrite | null) => void) | null = null;

/** "report.pdf" -> "report (2).pdf", as Keep both names the copy. */
function numberedName(name: string) {
  const dot = name.lastIndexOf(".");
  return dot > 0 ? `${name.slice(0, dot)} (2)${name.slice(dot)}` : `${name} (2)`;
}

function askConflict(preview: PastePreview, destination: string): Promise<Overwrite | null> {
  const count = preview.conflicts;
  byId("conflict-title").textContent =
    `${plural(count, "file already exists", "files already exist")} in “${baseName(destination)}”`;
  const more = count - preview.examples.length;
  byId("conflict-examples").textContent =
    preview.examples.join(", ") + (more > 0 ? ` and ${more.toLocaleString()} more` : "");
  // Non-breaking spaces keep the example name on one line.
  byId("keep-both-desc").textContent = preview.examples.length > 0
    ? `New copies get a number, like “${numberedName(baseName(preview.examples[0])).replace(/ /g, " ")}”`
    : "New copies get a number";
  setTitle("Replace or skip files");
  setTaskbar(ProgressBarStatus.Paused, 100);
  show("conflict");
  return new Promise((resolve) => {
    answerConflict = resolve;
  });
}

function answer(choice: Overwrite | null) {
  const resolve = answerConflict;
  answerConflict = null;
  resolve?.(choice);
}

for (const button of document.querySelectorAll<HTMLButtonElement>(".choice")) {
  button.addEventListener("click", () => answer(button.dataset.overwrite as Overwrite));
}
byId("btn-conflict-cancel").addEventListener("click", () => answer(null));
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && !views.conflict.hidden) answer(null);
});

// ── A transfer: check the destination, ask about conflicts, then start ──
let attempt = 0;

async function startTransfer(sources: string[], destination: string, isMove: boolean) {
  const thisAttempt = ++attempt;
  // False once this attempt was cancelled while the destination was being checked.
  const stillWanted = () => thisAttempt === attempt && phase === "preparing";
  phase = "preparing";
  transferIsMove = isMove;
  showProgress(sources, destination, isMove);

  let preview: PastePreview;
  try {
    preview = await invoke<PastePreview>("check_paste", { sources, destination, isMove });
  } catch (err) {
    if (stillWanted()) showResult("Can't start", String(err));
    return;
  }
  if (!stillWanted()) return;

  if (preview.items === 0) {
    showResult("Nothing to move", "These items are already in this folder.");
    return;
  }

  let overwrite: Overwrite = "newer";
  if (preview.conflicts > 0) {
    const choice = await askConflict(preview, destination);
    if (!choice) {
      leave();
      return;
    }
    overwrite = choice;
    showProgress(sources, destination, isMove);
  }

  try {
    phase = "running";
    btnPause.disabled = false;
    await invoke("start_paste", { sources, destination, isMove, overwrite });
  } catch (err) {
    phase = "idle";
    showResult("Can't start", String(err));
  }
}

// ── Home view ──
const home = {
  sources: [] as string[],
  /** Taken from the clipboard (and refreshed from it) rather than picked in a dialog. */
  fromClipboard: false,
  clipboardIsMove: false,
  destination: "",
};
const btnStart = byId<HTMLButtonElement>("btn-start");
const operationInputs = document.querySelectorAll<HTMLInputElement>('input[name="operation"]');

function homeIsMove() {
  return (document.querySelector('input[name="operation"]:checked') as HTMLInputElement).value === "move";
}

function setHomeOperation(isMove: boolean) {
  for (const input of operationInputs) input.checked = (input.value === "move") === isMove;
}

function folderOf(path: string) {
  const trimmed = path.replace(/[\\/]+$/, "");
  const cut = Math.max(trimmed.lastIndexOf("\\"), trimmed.lastIndexOf("/"));
  return cut > 0 ? trimmed.slice(0, cut + (trimmed[cut - 1] === ":" ? 1 : 0)) : trimmed;
}

function renderHome() {
  const count = home.sources.length;
  byId("source-names").textContent = count > 0 ? listNames(home.sources.map(baseName)) : "Nothing selected";
  byId("source-note").textContent =
    count === 0 ? "Choose files or folders, or copy them in Explorer first."
    : home.fromClipboard ? `On the clipboard: ${plural(count, "item", "items")} ${home.clipboardIsMove ? "cut" : "copied"} in Explorer`
    : `In ${folderOf(home.sources[0])}`;
  byId("dest-name").textContent = home.destination ? baseName(home.destination) : "No folder chosen";
  byId("dest-note").textContent = home.destination;
  const isMove = homeIsMove();
  btnStart.textContent = isMove ? "Move" : "Copy";
  btnStart.disabled = count === 0 || !home.destination;
}

function useClipboard(clipboard: ClipboardFiles | null) {
  home.fromClipboard = clipboard !== null;
  home.sources = clipboard?.sources ?? [];
  home.clipboardIsMove = clipboard?.is_move ?? false;
  if (clipboard) setHomeOperation(clipboard.is_move);
  renderHome();
}

function usePicked(picked: string | string[] | null) {
  if (!picked || picked.length === 0) return;
  home.sources = Array.isArray(picked) ? picked : [picked];
  home.fromClipboard = false;
  renderHome();
}

byId("btn-pick-files").addEventListener("click", async () => {
  usePicked(await open({ multiple: true, directory: false, title: "Choose files" }));
});
byId("btn-pick-folders").addEventListener("click", async () => {
  usePicked(await open({ multiple: true, directory: true, title: "Choose folders" }));
});
byId("btn-pick-dest").addEventListener("click", async () => {
  const picked = await open({
    multiple: false,
    directory: true,
    title: homeIsMove() ? "Choose where to move to" : "Choose where to copy to",
  });
  if (typeof picked === "string") {
    home.destination = picked;
    renderHome();
  }
});
for (const input of operationInputs) input.addEventListener("change", renderHome);
btnStart.addEventListener("click", () => startTransfer(home.sources, home.destination, homeIsMove()));

// Files copied in Explorer while the window was in the background show up on return.
window.addEventListener("focus", async () => {
  if (views.home.hidden || (home.sources.length > 0 && !home.fromClipboard)) return;
  useClipboard(await invoke<ClipboardFiles | null>("read_clipboard"));
});

// ── Start ──
async function init() {
  try {
    const launch = await invoke<Launch>("get_launch");
    if (launch.paste_destination && launch.clipboard) {
      await startTransfer(launch.clipboard.sources, launch.paste_destination, launch.clipboard.is_move);
      return;
    }
    // Opened from the Start menu, or Paste with HyperCopy with nothing on the clipboard.
    openedFromHome = true;
    home.destination = launch.paste_destination ?? "";
    useClipboard(launch.clipboard ?? await invoke<ClipboardFiles | null>("read_clipboard"));
    setTitle("HyperCopy");
    show("home");
  } catch (err) {
    console.error("Error initializing:", err);
    showResult("Something went wrong", String(err));
  }
}

init();
