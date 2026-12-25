import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ConnectionsResponse } from "../api/mihomo";
import { connectionStore } from "./connectionStore";

const data: ConnectionsResponse = { downloadTotal: 42, uploadTotal: 7, connections: [] };

beforeEach(() => connectionStore.reset());
afterEach(() => connectionStore.reset());

describe("connectionStore", () => {
  it("setLoading notifies only when the value changes", () => {
    const listener = vi.fn();
    const unsubscribe = connectionStore.subscribe(listener);
    connectionStore.setLoading(false);
    expect(listener).not.toHaveBeenCalled();
    connectionStore.setLoading(true);
    connectionStore.setLoading(true);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(connectionStore.getSnapshot().loading).toBe(true);
    connectionStore.setLoading(false);
    expect(listener).toHaveBeenCalledTimes(2);
    expect(connectionStore.getSnapshot().loading).toBe(false);
    unsubscribe();
  });

  it("setData stores data and clears loading and error", () => {
    connectionStore.setLoading(true);
    connectionStore.setError("boom");
    connectionStore.setLoading(true);
    const listener = vi.fn();
    const unsubscribe = connectionStore.subscribe(listener);
    connectionStore.setData(data);
    expect(connectionStore.getSnapshot()).toEqual({ data, loading: false, error: null });
    expect(listener).toHaveBeenCalledTimes(1);
    unsubscribe();
  });

  it("setError stores the error and clears loading, keeping previous data", () => {
    connectionStore.setData(data);
    connectionStore.setLoading(true);
    const listener = vi.fn();
    const unsubscribe = connectionStore.subscribe(listener);
    connectionStore.setError("boom");
    expect(connectionStore.getSnapshot()).toEqual({ data, loading: false, error: "boom" });
    expect(listener).toHaveBeenCalledTimes(1);
    unsubscribe();
  });

  it("reset clears data, loading and error", () => {
    connectionStore.setData(data);
    connectionStore.setError("boom");
    const listener = vi.fn();
    const unsubscribe = connectionStore.subscribe(listener);
    connectionStore.reset();
    expect(connectionStore.getSnapshot()).toEqual({ data: null, loading: false, error: null });
    expect(listener).toHaveBeenCalledTimes(1);
    unsubscribe();
  });

  it("does not notify after unsubscribe", () => {
    const listener = vi.fn();
    const unsubscribe = connectionStore.subscribe(listener);
    unsubscribe();
    connectionStore.setLoading(true);
    connectionStore.setData(data);
    connectionStore.setError("boom");
    connectionStore.reset();
    expect(listener).not.toHaveBeenCalled();
  });
});
