import { act, cleanup, renderHook } from "@testing-library/react";
import { listen } from "@tauri-apps/api/event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { TrafficSnapshot } from "../api/mihomo";
import { trafficStore } from "../stores/trafficStore";
import { useTraffic } from "./useTraffic";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

type Handler = (event: { payload: TrafficSnapshot }) => void;

const listenMock = vi.mocked(listen);
let handlers: Record<string, Handler>;
let unlistens: Record<string, ReturnType<typeof vi.fn>>;

function snapshot(overrides: Partial<TrafficSnapshot> = {}): TrafficSnapshot {
  return { timestamp: 1000, up: 10, down: 20, todayUp: 100, todayDown: 200, history: [], ...overrides };
}

beforeEach(() => {
  handlers = {};
  unlistens = {};
  listenMock.mockReset();
  listenMock.mockImplementation(((event: string, callback: Handler) => {
    handlers[event] = callback;
    unlistens[event] = vi.fn();
    return Promise.resolve(unlistens[event]);
  }) as never);
  trafficStore.reset();
});

afterEach(() => {
  cleanup();
  trafficStore.reset();
});

it("publishes traffic events and resets when the core stops", async () => {
  const { result } = renderHook(() => useTraffic());
  await act(async () => {});
  expect(Object.keys(handlers).sort()).toEqual(["mihomo-stopped", "mihomo-traffic"]);
  expect(result.current).toEqual({ snapshot: null, error: null });

  const next = snapshot();
  act(() => handlers["mihomo-traffic"]({ payload: next }));
  expect(result.current.snapshot).toBe(next);

  act(() => handlers["mihomo-stopped"]({ payload: next }));
  expect(result.current).toEqual({ snapshot: null, error: null });
});

it("does not re-render for a snapshot whose values are unchanged", async () => {
  const { result } = renderHook(() => useTraffic());
  await act(async () => {});

  act(() => handlers["mihomo-traffic"]({ payload: snapshot() }));
  const before = result.current;
  act(() => handlers["mihomo-traffic"]({ payload: snapshot({ timestamp: 2000 }) }));
  expect(result.current).toBe(before);

  act(() => handlers["mihomo-traffic"]({ payload: snapshot({ timestamp: 3000, down: 21 }) }));
  expect(result.current).not.toBe(before);
  expect(result.current.snapshot?.down).toBe(21);
});

it("unlistens both events on unmount", async () => {
  const { unmount } = renderHook(() => useTraffic());
  await act(async () => {});
  unmount();
  expect(unlistens["mihomo-traffic"]).toHaveBeenCalledTimes(1);
  expect(unlistens["mihomo-stopped"]).toHaveBeenCalledTimes(1);
});

it("unlistens immediately when unmounted before listen resolves", async () => {
  const { unmount } = renderHook(() => useTraffic());
  unmount();
  await act(async () => {});
  expect(unlistens["mihomo-traffic"]).toHaveBeenCalledTimes(1);
  expect(unlistens["mihomo-stopped"]).toHaveBeenCalledTimes(1);
});
