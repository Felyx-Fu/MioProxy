import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TrafficSnapshot } from "../api/mihomo";
import { trafficStore } from "./trafficStore";

function snapshot(overrides: Partial<TrafficSnapshot> = {}): TrafficSnapshot {
  return {
    timestamp: 1000,
    up: 10,
    down: 20,
    todayUp: 100,
    todayDown: 200,
    history: [
      { timestamp: 900, up: 1, down: 2 },
      { timestamp: 1000, up: 10, down: 20 },
    ],
    ...overrides,
  };
}

beforeEach(() => trafficStore.reset());
afterEach(() => trafficStore.reset());

describe("trafficStore", () => {
  it("setSnapshot stores the snapshot and notifies", () => {
    const listener = vi.fn();
    const unsubscribe = trafficStore.subscribe(listener);
    const next = snapshot();
    trafficStore.setSnapshot(next);
    expect(trafficStore.getSnapshot()).toEqual({ snapshot: next, error: null });
    expect(listener).toHaveBeenCalledTimes(1);
    unsubscribe();
  });

  it("does not notify when only timestamps changed", () => {
    trafficStore.setSnapshot(snapshot());
    const before = trafficStore.getSnapshot();
    const listener = vi.fn();
    const unsubscribe = trafficStore.subscribe(listener);
    trafficStore.setSnapshot(snapshot({
      timestamp: 2000,
      history: [
        { timestamp: 1900, up: 1, down: 2 },
        { timestamp: 2000, up: 10, down: 20 },
      ],
    }));
    expect(listener).not.toHaveBeenCalled();
    expect(trafficStore.getSnapshot()).toBe(before);
    unsubscribe();
  });

  it.each([
    ["up", snapshot({ up: 11 })],
    ["down", snapshot({ down: 21 })],
    ["todayUp", snapshot({ todayUp: 101 })],
    ["todayDown", snapshot({ todayDown: 201 })],
    ["history point", snapshot({ history: [{ timestamp: 900, up: 1, down: 2 }, { timestamp: 1000, up: 10, down: 99 }] })],
    ["history length", snapshot({ history: [{ timestamp: 1000, up: 10, down: 20 }] })],
  ])("notifies when %s changes", (_field, next) => {
    trafficStore.setSnapshot(snapshot());
    const listener = vi.fn();
    const unsubscribe = trafficStore.subscribe(listener);
    trafficStore.setSnapshot(next);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(trafficStore.getSnapshot().snapshot).toBe(next);
    unsubscribe();
  });

  it("setSnapshot clears a previous error even when values are unchanged", () => {
    trafficStore.setSnapshot(snapshot());
    trafficStore.setError("boom");
    const listener = vi.fn();
    const unsubscribe = trafficStore.subscribe(listener);
    trafficStore.setSnapshot(snapshot({ timestamp: 2000 }));
    expect(listener).toHaveBeenCalledTimes(1);
    expect(trafficStore.getSnapshot().error).toBeNull();
    unsubscribe();
  });

  it("setError notifies once per distinct error and keeps the snapshot", () => {
    const current = snapshot();
    trafficStore.setSnapshot(current);
    const listener = vi.fn();
    const unsubscribe = trafficStore.subscribe(listener);
    trafficStore.setError("boom");
    trafficStore.setError("boom");
    expect(listener).toHaveBeenCalledTimes(1);
    expect(trafficStore.getSnapshot()).toEqual({ snapshot: current, error: "boom" });
    trafficStore.setError("other");
    expect(listener).toHaveBeenCalledTimes(2);
    expect(trafficStore.getSnapshot().error).toBe("other");
    unsubscribe();
  });

  it("reset clears snapshot and error", () => {
    trafficStore.setSnapshot(snapshot());
    trafficStore.setError("boom");
    const listener = vi.fn();
    const unsubscribe = trafficStore.subscribe(listener);
    trafficStore.reset();
    expect(trafficStore.getSnapshot()).toEqual({ snapshot: null, error: null });
    expect(listener).toHaveBeenCalledTimes(1);
    unsubscribe();
  });

  it("does not notify after unsubscribe", () => {
    const listener = vi.fn();
    const unsubscribe = trafficStore.subscribe(listener);
    unsubscribe();
    trafficStore.setSnapshot(snapshot());
    trafficStore.setError("boom");
    trafficStore.reset();
    expect(listener).not.toHaveBeenCalled();
  });
});
