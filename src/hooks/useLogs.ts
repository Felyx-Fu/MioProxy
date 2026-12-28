import { listen } from "@tauri-apps/api/event";
import { useEffect, useSyncExternalStore } from "react";
import { mihomoApi } from "../api/mihomo";
import { logStore, type LogEntry } from "../stores/logStore";

export type { LogEntry, LogLevel } from "../stores/logStore";

// Batch log events so a burst of entries causes one store update (and one
// re-render of subscribers) per flush window instead of one per entry.
const FLUSH_INTERVAL_MS = 200;
// The history pull is a local command and settles immediately; this only
// guards against a wedged bridge stalling the live feed forever. A late
// history response still merges correctly (the store dedupes by seq and
// sorts out-of-order batches into place).
const HISTORY_TIMEOUT_MS = 2_000;

/**
 * Subscribe to log state only, so log bursts re-render just the logs page
 * instead of the App root.
 */
export function useLogsState() {
  const state = useSyncExternalStore(logStore.subscribe, logStore.getSnapshot, logStore.getSnapshot);
  return {
    ...state,
    clear: logStore.clear,
    setPaused: logStore.setPaused,
  };
}

/**
 * Owns the Tauri event listener feeding the log store. Mount exactly once
 * (App root); mounting it in more than one place would duplicate entries.
 * It does not subscribe, so log updates never re-render its host.
 *
 * On mount it also pulls the backend history ring, which holds entries
 * emitted before this listener existed (early startup). The listener is
 * registered first and live events are buffered while the pull is in
 * flight, then history and buffer merge through the store's seq dedupe —
 * pulling first and subscribing after would lose whatever was emitted
 * in between.
 */
export function useLogsFeed() {
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    let buffer: LogEntry[] = [];
    let timer: number | undefined;
    let historyPending = true;
    const flush = () => {
      timer = undefined;
      if (historyPending || buffer.length === 0) return;
      const batch = buffer;
      buffer = [];
      logStore.appendMany(batch);
    };
    const scheduleFlush = () => {
      if (timer === undefined) timer = window.setTimeout(flush, FLUSH_INTERVAL_MS);
    };
    void listen<LogEntry>("mihomo-log-entry", (event) => {
      if (!active) {
        // Arrived after unmount raced the unlisten; keep it rather than drop it.
        logStore.append(event.payload);
        return;
      }
      buffer.push(event.payload);
      scheduleFlush();
    }).then((stop) => {
      if (active) unlisten = stop;
      else stop();
    });
    const historyTimeout = window.setTimeout(() => {
      historyPending = false;
      flush();
    }, HISTORY_TIMEOUT_MS);
    // Deferred call so a synchronous bridge failure (no Tauri internals)
    // lands in the catch below instead of breaking the effect.
    void Promise.resolve()
      .then(() => mihomoApi.logHistory())
      .then((history) => {
        // Append even if unmounted meanwhile (StrictMode remount, fast
        // navigation): the store is global and seq dedupe makes a second
        // pull harmless, while dropping it could lose early entries.
        if (Array.isArray(history)) logStore.appendMany(history);
      })
      .catch(() => {
        // No history (bridge unavailable): the live feed still works.
      })
      .finally(() => {
        window.clearTimeout(historyTimeout);
        historyPending = false;
        if (active) flush();
        else if (buffer.length > 0) {
          // Unmounted while the pull was in flight; cleanup already ran,
          // so hand the buffered live entries over directly.
          const batch = buffer;
          buffer = [];
          logStore.appendMany(batch);
        }
      });
    return () => {
      active = false;
      unlisten?.();
      if (timer !== undefined) window.clearTimeout(timer);
      // Flush whatever was already received so unmounting never loses logs.
      // While history is still pending the finally handler above owns the
      // buffer, so it can merge history first and dedupe the overlap.
      if (!historyPending) flush();
    };
  }, []);
}

export function useLogs() {
  useLogsFeed();
  return useLogsState();
}
