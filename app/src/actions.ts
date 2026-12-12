import { cancelClean, cancelRestart, clean, restartPc, scan } from "./bridge";
import { announce, el } from "./dom";
import { escapeHtml, formatBytes, plural } from "./format";
import { render } from "./render";
import { chosen, defaultSelection, IRREVERSIBLE, RESTART_SECONDS, state } from "./state";
import { renderDock } from "./views/dock";
import { renderSummary } from "./views/summary";

export function fail(error: unknown): void {
  state.phase = "error";
  state.error = error instanceof Error ? error.message : String(error);
  render();
  keepFocus();
}

/**
 * Counts scans and cleans. A scan answer is only used if nothing newer has
 * started since, so a slow background rescan can never replace the numbers a
 * later scan or a running clean depends on.
 */
let generation = 0;
// Names the current clean so a Stop only reaches it. The clock rather than a
// counter, so a reloaded window never reuses the number of an earlier run.
let cleanRun = 0;

/**
 * When the control that had focus disappears or is disabled by a redraw,
 * focus would fall back to the page. Put it on the main button instead, which
 * is what the keyboard user wants next.
 */
export function keepFocus(): void {
  const active = document.activeElement as HTMLElement | null;
  const lost =
    !active ||
    active === document.body ||
    !active.isConnected ||
    (active as HTMLButtonElement).disabled === true ||
    // The result area only holds focus while the main button cannot.
    (active === el.summary && !el.go.disabled);
  if (!lost) return;
  if (!el.go.disabled) {
    el.go.focus({ preventScroll: true });
    return;
  }
  // The main button is disabled too, as it is while a stop is under way. The
  // result area says what is happening, so focus waits there instead.
  el.summary.tabIndex = -1;
  el.summary.focus({ preventScroll: true });
}

export async function runScan(): Promise<void> {
  const mine = ++generation;
  state.phase = "scanning";
  state.result = null;
  state.copied = false;
  state.scanStep = null;
  state.progress.clear();
  render();

  try {
    const data = await scan();
    if (mine !== generation) return;
    state.scan = data;
    if (data.queueCheck?.restarted) state.settled = data.queueCheck;
    state.selected = defaultSelection(data);
    state.phase = "ready";
    render();

    const picked = chosen();
    const bytes = picked.reduce((n, p) => n + p.bytes, 0);
    announce(
      bytes > 0
        ? `Scan finished. ${formatBytes(bytes)} ready to clear in ${plural(picked.length, "cache type")}.`
        : "Scan finished. Your caches are already empty.",
    );
  } catch (error) {
    if (mine === generation) fail(error);
  }
}

/** A real clean that includes something irreversible asks first. */
export function requestClean(): void {
  const risky = state.preview ? [] : chosen().filter((p) => IRREVERSIBLE.has(p.id));
  if (risky.length === 0) {
    void runClean();
    return;
  }
  el.sureList.innerHTML = risky
    .map((p) => `<li>${escapeHtml(p.label)}, ${formatBytes(p.bytes)}</li>`)
    .join("");
  el.sure.showModal();
}

export async function runClean(): Promise<void> {
  const ids = chosen().map((p) => p.id);
  if (ids.length === 0) return;

  // Any scan still running is now out of date.
  const mine = ++generation;
  state.phase = "cleaning";
  state.progress.clear();
  state.activity = [];
  state.result = null;
  state.cancelling = false;
  state.disksBefore = new Map((state.scan?.disks ?? []).map((d) => [d.drive, d.free]));
  state.settled = null;
  state.startedAt = Date.now();
  state.now = state.startedAt;
  render();
  // The ticked checkbox that had focus is now disabled.
  keepFocus();
  // The running total and the file feed sit at the top. A list scrolled down
  // would hide them for the whole run.
  el.scroll.scrollTo({ top: 0 });

  try {
    cleanRun = Math.max(Date.now(), cleanRun + 1);
    state.result = await clean(cleanRun, ids, state.preview, state.queue);
    state.phase = "done";
    render();
    // After a Stop, focus waited on the result while the button was disabled.
    // It is enabled again as Scan again.
    keepFocus();

    const result = state.result;
    const amount = formatBytes(result.freed);
    announce(
      result.cancelled
        ? `Stopped. ${amount} freed before you stopped.`
        : result.preview
          ? `Preview finished. ${amount} would be freed.`
          : `Clean finished. ${amount} freed.`,
    );
    // Bring the headline number back into view.
    el.scroll.scrollTo({ top: 0 });

    // Refresh the driver record and sizes without leaving the result screen.
    scan()
      .then((fresh) => {
        if (mine !== generation) return;
        state.scan = fresh;
        render();
      })
      .catch(() => {});
  } catch (error) {
    fail(error);
  }
}

export async function stopClean(): Promise<void> {
  state.cancelling = true;
  renderDock();
  renderSummary();
  // The button that was pressed now reads Stopping and is disabled.
  keepFocus();
  try {
    await cancelClean(cleanRun);
  } catch {
    /* the run ends on its own either way */
  }
}

export async function startRestart(): Promise<void> {
  try {
    const seconds = await restartPc(RESTART_SECONDS);
    state.restart = { kind: "counting", endsAt: Date.now() + seconds * 1000 };
  } catch (error) {
    state.restart = {
      kind: "error",
      message: error instanceof Error ? error.message : String(error),
    };
  }
  state.now = Date.now();
  render();
  // The Restart now button that opened the dialog went away with its notice.
  // While the countdown runs, Cancel restart is the one thing worth reaching.
  const cancel = el.notice.querySelector<HTMLElement>('[data-action="cancel-restart"]');
  if (cancel && state.restart?.kind === "counting") {
    cancel.focus({ preventScroll: true });
    // The countdown is a timer, which a screen reader does not read as it
    // ticks, so say once that it started.
    announce(`Restarting in ${Math.round((state.restart.endsAt - state.now) / 1000)} seconds.`);
  } else {
    keepFocus();
  }
}

export async function stopRestart(): Promise<void> {
  try {
    await cancelRestart();
    state.restart = null;
    announce("Restart cancelled.");
  } catch (error) {
    state.restart = {
      kind: "error",
      message: error instanceof Error ? error.message : String(error),
    };
  }
  render();
  // The countdown and its Cancel restart button are gone.
  keepFocus();
}

export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    // Older WebView builds only allow the legacy route.
    const box = document.createElement("textarea");
    box.value = text;
    box.style.position = "fixed";
    box.style.opacity = "0";
    document.body.appendChild(box);
    box.select();
    const ok = document.execCommand("copy");
    box.remove();
    return ok;
  }
}
