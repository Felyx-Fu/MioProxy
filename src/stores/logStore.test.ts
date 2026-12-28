import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { logStore, type LogEntry } from "./logStore";

function entry(message: string, timestamp = 0): LogEntry {
  return { timestamp, level: "INFO", message };
}

beforeEach(() => {
  logStore.setPaused(false);
  logStore.clear();
});

afterEach(() => {
  logStore.setPaused(false);
  logStore.clear();
});

describe("logStore", () => {
  it("append adds an entry and notifies once", () => {
    const listener = vi.fn();
    const unsubscribe = logStore.subscribe(listener);
    logStore.append(entry("hello"));
    expect(logStore.getSnapshot().entries.map((e) => e.message)).toEqual(["hello"]);
    expect(listener).toHaveBeenCalledTimes(1);
    unsubscribe();
  });

  it("appendMany adds the whole batch in order with a single notification", () => {
    const listener = vi.fn();
    const unsubscribe = logStore.subscribe(listener);
    logStore.appendMany([entry("a"), entry("b"), entry("c")]);
    expect(logStore.getSnapshot().entries.map((e) => e.message)).toEqual(["a", "b", "c"]);
    expect(listener).toHaveBeenCalledTimes(1);
    unsubscribe();
  });

  it("appendMany with no entries does not notify or change state", () => {
    const listener = vi.fn();
    const unsubscribe = logStore.subscribe(listener);
    const before = logStore.getSnapshot();
    logStore.appendMany([]);
    expect(listener).not.toHaveBeenCalled();
    expect(logStore.getSnapshot()).toBe(before);
    unsubscribe();
  });

  it("truncates to the newest 3000 entries", () => {
    const batch = Array.from({ length: 3005 }, (_, i) => entry(`m${i}`, i));
    logStore.appendMany(batch);
    const { entries } = logStore.getSnapshot();
    expect(entries).toHaveLength(3000);
    expect(entries[0].message).toBe("m5");
    expect(entries[entries.length - 1].message).toBe("m3004");

    logStore.append(entry("overflow"));
    const after = logStore.getSnapshot().entries;
    expect(after).toHaveLength(3000);
    expect(after[0].message).toBe("m6");
    expect(after[after.length - 1].message).toBe("overflow");
  });

  it("freezes entries while paused and accumulates bufferedCount per batch", () => {
    logStore.append(entry("before"));
    logStore.setPaused(true);
    expect(logStore.getSnapshot().frozenEntries.map((e) => e.message)).toEqual(["before"]);
    expect(logStore.getSnapshot().bufferedCount).toBe(0);

    logStore.appendMany([entry("x"), entry("y"), entry("z")]);
    logStore.append(entry("w"));
    const paused = logStore.getSnapshot();
    expect(paused.bufferedCount).toBe(4);
    expect(paused.frozenEntries.map((e) => e.message)).toEqual(["before"]);
    expect(paused.entries.map((e) => e.message)).toEqual(["before", "x", "y", "z", "w"]);

    logStore.setPaused(false);
    const resumed = logStore.getSnapshot();
    expect(resumed.paused).toBe(false);
    expect(resumed.bufferedCount).toBe(0);
    expect(resumed.frozenEntries).toEqual([]);
    expect(resumed.entries.map((e) => e.message)).toEqual(["before", "x", "y", "z", "w"]);
  });

  it("keeps bufferedCount at 0 while not paused", () => {
    logStore.appendMany([entry("a"), entry("b")]);
    expect(logStore.getSnapshot().bufferedCount).toBe(0);
  });

  it("setPaused with the current value does not notify", () => {
    const listener = vi.fn();
    const unsubscribe = logStore.subscribe(listener);
    logStore.setPaused(false);
    expect(listener).not.toHaveBeenCalled();
    logStore.setPaused(true);
    logStore.setPaused(true);
    expect(listener).toHaveBeenCalledTimes(1);
    unsubscribe();
  });

  it("clear empties entries, frozen entries and bufferedCount", () => {
    logStore.append(entry("a"));
    logStore.setPaused(true);
    logStore.appendMany([entry("b"), entry("c")]);
    const listener = vi.fn();
    const unsubscribe = logStore.subscribe(listener);
    logStore.clear();
    const state = logStore.getSnapshot();
    expect(state.entries).toEqual([]);
    expect(state.frozenEntries).toEqual([]);
    expect(state.bufferedCount).toBe(0);
    expect(listener).toHaveBeenCalledTimes(1);
    unsubscribe();
  });

  // Seq values are unique per test: seen seqs intentionally survive
  // clear(), so reusing a seq across tests would dedupe against them.
  it("dedupes entries by seq across and within batches", () => {
    const seqEntry = (seq: number, message: string): LogEntry => ({ seq, timestamp: seq, level: "INFO", message });
    logStore.appendMany([seqEntry(100_001, "a"), seqEntry(100_002, "b"), seqEntry(100_002, "b again")]);
    logStore.append(seqEntry(100_001, "a again"));
    logStore.appendMany([seqEntry(100_002, "b thrice"), seqEntry(100_003, "c")]);
    expect(logStore.getSnapshot().entries.map((e) => e.message)).toEqual(["a", "b", "c"]);
  });

  it("always accepts seq-less entries, even identical ones", () => {
    logStore.append(entry("same"));
    logStore.append(entry("same"));
    expect(logStore.getSnapshot().entries).toHaveLength(2);
  });

  it("merges a late history batch into seq order instead of appending it", () => {
    const seqEntry = (seq: number): LogEntry => ({ seq, timestamp: seq, level: "INFO", message: `m${seq}` });
    // Live entries flushed first, then the history pull resolves with
    // older entries plus overlap.
    logStore.appendMany([seqEntry(100_103), seqEntry(100_104)]);
    logStore.appendMany([seqEntry(100_101), seqEntry(100_102), seqEntry(100_103)]);
    expect(logStore.getSnapshot().entries.map((e) => e.seq)).toEqual([100_101, 100_102, 100_103, 100_104]);
  });

  it("clear does not let a history re-pull resurrect cleared entries", () => {
    const seqEntry = (seq: number): LogEntry => ({ seq, timestamp: seq, level: "INFO", message: `m${seq}` });
    logStore.appendMany([seqEntry(100_201), seqEntry(100_202)]);
    logStore.clear();
    logStore.appendMany([seqEntry(100_201), seqEntry(100_202), seqEntry(100_203)]);
    expect(logStore.getSnapshot().entries.map((e) => e.seq)).toEqual([100_203]);
  });

  it("counts only accepted entries toward bufferedCount while paused", () => {
    const seqEntry = (seq: number): LogEntry => ({ seq, timestamp: seq, level: "INFO", message: `m${seq}` });
    logStore.append(seqEntry(100_301));
    logStore.setPaused(true);
    logStore.appendMany([seqEntry(100_301), seqEntry(100_302)]);
    expect(logStore.getSnapshot().bufferedCount).toBe(1);
  });

  it("does not notify after unsubscribe", () => {
    const listener = vi.fn();
    const unsubscribe = logStore.subscribe(listener);
    unsubscribe();
    logStore.append(entry("a"));
    logStore.appendMany([entry("b")]);
    logStore.clear();
    expect(listener).not.toHaveBeenCalled();
  });
});
