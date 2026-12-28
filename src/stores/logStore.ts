
export type LogLevel = "INFO" | "WARN" | "ERROR" | "DEBUG";
export type LogEntry = {
  /**
   * Backend monotonic sequence (see `log_history` / `mihomo-log-entry`).
   * Optional only for fixtures and legacy payloads; entries without a
   * seq are always accepted, entries with one are deduplicated by it.
   */
  seq?: number;
  timestamp: number;
  level: LogLevel;
  message: string;
};

export type LogState = {
  entries: LogEntry[];
  paused: boolean;
  frozenEntries: LogEntry[];
  bufferedCount: number;
};

const MAX_ENTRIES = 3000;
// Seen sequences are pruned once far behind the newest one: a future
// history pull only replays the backend ring (same 3000 cap), so seqs
// older than this window can never be offered again.
const SEEN_SEQ_WINDOW = 10_000;
const listeners = new Set<() => void>();
const seenSeqs = new Set<number>();
let maxSeqSeen = 0;
let state: LogState = { entries: [], paused: false, frozenEntries: [], bufferedCount: 0 };

function notify() {
  listeners.forEach((listener) => listener());
}

/**
 * Drops entries whose seq was already accepted (history/live overlap,
 * feed remounts) and records the rest. Seq-less entries pass through.
 */
function acceptNew(entries: LogEntry[]): LogEntry[] {
  const accepted: LogEntry[] = [];
  for (const entry of entries) {
    if (entry.seq === undefined) {
      accepted.push(entry);
      continue;
    }
    if (seenSeqs.has(entry.seq)) continue;
    seenSeqs.add(entry.seq);
    if (entry.seq > maxSeqSeen) maxSeqSeen = entry.seq;
    accepted.push(entry);
  }
  if (seenSeqs.size > SEEN_SEQ_WINDOW * 2) {
    const floor = maxSeqSeen - SEEN_SEQ_WINDOW;
    for (const seq of seenSeqs) {
      if (seq <= floor) seenSeqs.delete(seq);
    }
  }
  return accepted;
}

/**
 * Appends in arrival order, except when a batch carries seqs older than
 * the current tail (a history pull resolving after live entries already
 * flushed): then the combined list is stable-sorted by seq so history
 * lands in place instead of piling up at the end. Seq-less entries keep
 * the position of their predecessor.
 */
function mergeEntries(existing: LogEntry[], accepted: LogEntry[]): LogEntry[] {
  const combined = [...existing, ...accepted];
  const tailSeq = existing.length > 0 ? existing[existing.length - 1].seq : undefined;
  const outOfOrder =
    tailSeq !== undefined && accepted.some((entry) => entry.seq !== undefined && entry.seq < tailSeq);
  if (!outOfOrder) return combined.slice(-MAX_ENTRIES);
  let lastSeq = 0;
  const keyed = combined.map((entry) => {
    if (entry.seq !== undefined) lastSeq = entry.seq;
    return { entry, key: lastSeq };
  });
  keyed.sort((a, b) => a.key - b.key);
  return keyed.map(({ entry }) => entry).slice(-MAX_ENTRIES);
}

export const logStore = {
  getSnapshot: () => state,
  subscribe: (listener: () => void) => {
    listeners.add(listener);
    return () => listeners.delete(listener);
  },
  append: (entry: LogEntry) => {
    logStore.appendMany([entry]);
  },
  appendMany: (entries: LogEntry[]) => {
    if (entries.length === 0) return;
    const accepted = acceptNew(entries);
    if (accepted.length === 0) return;
    state = {
      ...state,
      entries: mergeEntries(state.entries, accepted),
      bufferedCount: state.paused ? state.bufferedCount + accepted.length : 0,
    };
    notify();
  },
  clear: () => {
    // seenSeqs intentionally survives clear: a feed remount re-pulling
    // history must not resurrect entries the user just cleared.
    state = { ...state, entries: [], frozenEntries: [], bufferedCount: 0 };
    notify();
  },
  setPaused: (paused: boolean) => {
    if (paused === state.paused) return;
    state = paused
      ? { ...state, paused: true, frozenEntries: state.entries, bufferedCount: 0 }
      : { ...state, paused: false, frozenEntries: [], bufferedCount: 0 };
    notify();
  },
};
