import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";

let sourcePath = "";
let destPath = "";

// Element selections
const operationInfo = document.getElementById("operation-info") as HTMLDivElement;
const percentComplete = document.getElementById("percent-complete") as HTMLDivElement;
const progressBarFill = document.getElementById("progress-bar-fill") as HTMLDivElement;
const speedDisplay = document.getElementById("speed-display") as HTMLDivElement;
const currentFileDisplay = document.getElementById("current-file-display") as HTMLSpanElement;
const timeRemainingDisplay = document.getElementById("time-remaining-display") as HTMLSpanElement;
const itemsRemainingDisplay = document.getElementById("items-remaining-display") as HTMLSpanElement;

const btnToggleDetails = document.getElementById("btn-toggle-details") as HTMLButtonElement;
const detailsSection = document.getElementById("details-section") as HTMLDivElement;
const toggleArrow = document.getElementById("toggle-arrow") as HTMLSpanElement;
const toggleText = document.getElementById("toggle-text") as HTMLSpanElement;

const btnCancel = document.getElementById("btn-cancel") as HTMLButtonElement;
const btnPause = document.getElementById("btn-pause") as HTMLButtonElement;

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
    btnPause.disabled = false;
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
  const width = 430; // match CSS container width roughly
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

// Listen for progress updates
listen("copy-progress", (event: any) => {
  const p = event.payload;
  updatePauseButton(Boolean(p.paused));
  
  // Title / Percent
  const percentText = p.percent.toFixed(0) + "% complete";
  percentComplete.innerText = percentText;
  document.title = percentText;
  progressBarFill.style.width = p.percent + "%";
  document.querySelector(".progress-bar-container")?.setAttribute("aria-valuenow", String(Math.round(p.percent)));
  
  // Speed & Graph
  speedDisplay.innerText = "Speed: " + formatSize(p.speed_bps) + "/s";
  updateChart(p.speed_bps);
  
  // Current file
  currentFileDisplay.innerText = p.current_file || "Scanning...";
  
  // Time remaining
  const remainingBytes = p.total_bytes - p.bytes_done;
  const timeSecs = p.speed_bps > 0 ? remainingBytes / p.speed_bps : Infinity;
  timeRemainingDisplay.innerText = formatTime(timeSecs);
  
  // Items remaining
  const remainingFiles = p.total_files - p.files_done;
  itemsRemainingDisplay.innerText = `${remainingFiles.toLocaleString()} (${formatSize(remainingBytes)})`;
});

listen("copy-finished", (event: any) => {
  const skipped = Number(event.payload ?? 0);
  operationInfo.innerText = skipped > 0
    ? `Transfer complete · ${skipped.toLocaleString()} existing item${skipped === 1 ? "" : "s"} skipped`
    : "Transfer complete";
  percentComplete.innerText = "100% complete";
  progressBarFill.style.width = "100%";
  document.querySelector(".progress-bar-container")?.setAttribute("aria-valuenow", "100");
  document.body.classList.add("is-complete");
  setTimeout(() => {
    window.close();
  }, 800);
});

listen("copy-error", (event: any) => {
  const errorText = String(event.payload);
  if (errorText.toLowerCase().includes("cancelled") || errorText.toLowerCase().includes("cancel")) {
    window.close();
  } else {
    alert("Error during copy: " + errorText);
    window.close();
  }
});

// Setup copy details on load
async function init() {
  try {
    const initialSrc = await invoke("get_initial_source") as string | null;
    const initialDest = await invoke("get_initial_dest") as string | null;
    const isMove = await invoke("get_initial_move") as boolean;
    const autoStart = await invoke("get_auto_start") as boolean;
    
    if (autoStart && initialSrc && initialDest) {
      sourcePath = initialSrc;
      destPath = initialDest;
      
      const srcName = sourcePath.split(/[\\/]/).pop() || sourcePath;
      const destName = destPath.split(/[\\/]/).pop() || destPath;
      operationInfo.innerText = `${isMove ? 'Moving' : 'Copying'} items from ${srcName} to ${destName}`;
      
      const clipboardSources = await invoke("get_clipboard_sources") as string[] | null;
      
      if (clipboardSources && clipboardSources.length > 0) {
        await invoke("start_clipboard_copy", {
          sources: clipboardSources,
          destination: destPath,
          isMove: isMove
        });
      } else {
        await invoke("start_copy", {
          source: sourcePath,
          destination: destPath,
          options: {
            verify: false,
            move_files: isMove,
            overwrite: false
          }
        });
      }
    } else {
      const clipboardFiles = await invoke("get_clipboard_files_check") as [string[], string] | null;
      if (clipboardFiles && clipboardFiles[0].length > 0) {
        const selectedDest = await open({
          multiple: false,
          directory: true,
          title: "Select Destination Folder to Paste"
        });
        
        if (selectedDest && typeof selectedDest === 'string') {
          sourcePath = clipboardFiles[0][0];
          destPath = selectedDest;
          const isClipboardMove = clipboardFiles[1] === "move";
          
          const srcName = sourcePath.split(/[\\/]/).pop() || sourcePath;
          const destName = destPath.split(/[\\/]/).pop() || destPath;
          operationInfo.innerText = `${isClipboardMove ? 'Moving' : 'Copying'} items from ${srcName} to ${destName}`;
          
          await invoke("start_clipboard_copy", {
            sources: clipboardFiles[0],
            destination: destPath,
            isMove: isClipboardMove
          });
        } else {
          window.close();
        }
      } else {
        alert("To paste with HyperCopy, first copy files or folders in Windows Explorer.");
        window.close();
      }
    }
  } catch (err) {
    console.error("Error initializing:", err);
    alert("Initialization Error: " + err);
    window.close();
  }
}

init();
