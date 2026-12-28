import { act, cleanup, renderHook } from "@testing-library/react";
import { listen } from "@tauri-apps/api/event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { mihomoApi } from "../api/mihomo";
import { logStore, type LogEntry } from "../stores/logStore";
import { useLogs } from "./useLogs";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("../api/mihomo", () => ({ mihomoApi: { logHistory: vi.fn() } }));

type Handler = (event: { payload: LogEntry }) => void;

const listenMock = vi.mocked(listen);
let handler: Handler | undefined;
let unlisten: ReturnType<typeof vi.fn>;

function entry(message: string, seq?: number): LogEntry {
  return { seq, timestamp: 0, level: "INFO", message };
}

function emit(message: string, seq?: number) {
  act(() => handler?.({ payload: entry(message, seq) }));
}

const logHistoryMock = vi.mocked(mihomoApi.logHistory);

beforeEach(() => {
  vi.useFakeTimers();
  handler = undefined;
  unlisten = vi.fn();
  listenMock.mockReset();
  listenMock.mockImplementation(((event: string, callback: Handler) => {
    expect(event).toBe("mihomo-log-entry");
    handler = callback;
    return Promise.resolve(unlisten);
  }) as never);
  logHistoryMock.mockReset();
  logHistoryMock.mockResolvedValue([]);
  logStore.setPaused(false);
  logStore.clear();
});

afterEach(() => {
  cleanup();
  logStore.setPaused(false);
  logStore.clear();
  vi.useRealTimers();
});

it("buffers events and flushes them as one batch after 200ms", async () => {
  const listener = vi.fn();
  const unsubscribe = logStore.subscribe(listener);
  const { result } = renderHook(() => useLogs());
  await act(async () => {});

  emit("a");
  emit("b");
  emit("c");
  expect(result.current.entries).toEqual([]);
  expect(listener).not.toHaveBeenCalled();

  act(() => vi.advanceTimersByTime(199));
  expect(result.current.entries).toEqual([]);

  act(() => vi.advanceTimersByTime(1));
  expect(result.current.entries.map((e) => e.message)).toEqual(["a", "b", "c"]);
  expect(listener).toHaveBeenCalledTimes(1);
  unsubscribe();
});

it("starts a new flush window for events arriving after a flush", async () => {
  const { result } = renderHook(() => useLogs());
  await act(async () => {});

  emit("a");
  act(() => vi.advanceTimersByTime(200));
  emit("b");
  act(() => vi.advanceTimersByTime(199));
  expect(result.current.entries.map((e) => e.message)).toEqual(["a"]);
  act(() => vi.advanceTimersByTime(1));
  expect(result.current.entries.map((e) => e.message)).toEqual(["a", "b"]);
});

it("flushes pending entries and unlistens on unmount instead of dropping them", async () => {
  const { unmount } = renderHook(() => useLogs());
  await act(async () => {});

  emit("a");
  emit("b");
  unmount();
  expect(unlisten).toHaveBeenCalledTimes(1);
  expect(logStore.getSnapshot().entries.map((e) => e.message)).toEqual(["a", "b"]);

  // The cleared timer must not flush a second time.
  act(() => vi.advanceTimersByTime(1000));
  expect(logStore.getSnapshot().entries).toHaveLength(2);
});

it("counts buffered entries while paused once the batch flushes", async () => {
  const { result } = renderHook(() => useLogs());
  await act(async () => {});

  act(() => result.current.setPaused(true));
  emit("a");
  emit("b");
  act(() => vi.advanceTimersByTime(200));
  expect(result.current.bufferedCount).toBe(2);
  expect(result.current.frozenEntries).toEqual([]);
});

// Seq values are unique per test: the store's seen seqs survive clear().
it("merges pulled history with live events buffered during the pull, deduping overlap", async () => {
  let resolveHistory: (entries: LogEntry[]) => void = () => {};
  logHistoryMock.mockReturnValue(new Promise<LogEntry[]>((resolve) => { resolveHistory = resolve; }));
  const { result } = renderHook(() => useLogs());
  await act(async () => {});

  // Live events arriving while the pull is in flight: one already in the
  // history snapshot (seq 200_002), one newer than it (seq 200_004).
  emit("b", 200_002);
  emit("d", 200_004);
  act(() => vi.advanceTimersByTime(200));
  // Held back until history lands, so ordering is settled in one merge.
  expect(result.current.entries).toEqual([]);

  await act(async () => {
    resolveHistory([entry("a", 200_001), entry("b", 200_002), entry("c", 200_003)]);
  });
  expect(result.current.entries.map((e) => e.message)).toEqual(["a", "b", "c", "d"]);
  expect(logHistoryMock).toHaveBeenCalledTimes(1);
});

it("still delivers live events when the history pull fails", async () => {
  logHistoryMock.mockRejectedValue(new Error("bridge unavailable"));
  const { result } = renderHook(() => useLogs());
  await act(async () => {});

  emit("live", 200_101);
  act(() => vi.advanceTimersByTime(200));
  expect(result.current.entries.map((e) => e.message)).toEqual(["live"]);
});

it("releases buffered live events if the history pull never settles", async () => {
  logHistoryMock.mockReturnValue(new Promise<LogEntry[]>(() => {}));
  const { result } = renderHook(() => useLogs());
  await act(async () => {});

  emit("live", 200_201);
  act(() => vi.advanceTimersByTime(1999));
  expect(result.current.entries).toEqual([]);
  act(() => vi.advanceTimersByTime(1));
  expect(result.current.entries.map((e) => e.message)).toEqual(["live"]);
});
