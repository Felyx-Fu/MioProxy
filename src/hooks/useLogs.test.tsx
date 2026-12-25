import { act, cleanup, renderHook } from "@testing-library/react";
import { listen } from "@tauri-apps/api/event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { logStore, type LogEntry } from "../stores/logStore";
import { useLogs } from "./useLogs";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

type Handler = (event: { payload: LogEntry }) => void;

const listenMock = vi.mocked(listen);
let handler: Handler | undefined;
let unlisten: ReturnType<typeof vi.fn>;

function entry(message: string): LogEntry {
  return { timestamp: 0, level: "INFO", message };
}

function emit(message: string) {
  act(() => handler?.({ payload: entry(message) }));
}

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
