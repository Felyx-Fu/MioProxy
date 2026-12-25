import { listen } from "@tauri-apps/api/event";
import { useEffect, useSyncExternalStore } from "react";
import { logStore, type LogEntry } from "../stores/logStore";

export type { LogEntry, LogLevel } from "../stores/logStore";

// Batch log events so a burst of entries causes one store update (and one
// re-render of subscribers) per flush window instead of one per entry.
const FLUSH_INTERVAL_MS = 200;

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
 */
export function useLogsFeed() {
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    let buffer: LogEntry[] = [];
    let timer: number | undefined;
    const flush = () => {
      timer = undefined;
      if (buffer.length === 0) return;
      const batch = buffer;
      buffer = [];
      logStore.appendMany(batch);
    };
    void listen<LogEntry>("mihomo-log-entry", (event) => {
      if (!active) {
        // Arrived after unmount raced the unlisten; keep it rather than drop it.
        logStore.append(event.payload);
        return;
      }
      buffer.push(event.payload);
      if (timer === undefined) timer = window.setTimeout(flush, FLUSH_INTERVAL_MS);
    }).then((stop) => {
      if (active) unlisten = stop;
      else stop();
    });
    return () => {
      active = false;
      unlisten?.();
      if (timer !== undefined) window.clearTimeout(timer);
      // Flush whatever was already received so unmounting never loses logs.
      flush();
    };
  }, []);
}

export function useLogs() {
  useLogsFeed();
  return useLogsState();
}
