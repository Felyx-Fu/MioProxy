import type { TrafficSnapshot } from "../api/mihomo";

export type TrafficState = {
  snapshot: TrafficSnapshot | null;
  error: string | null;
};

const listeners = new Set<() => void>();
let state: TrafficState = { snapshot: null, error: null };

function notify() {
  listeners.forEach((listener) => listener());
}

// Timestamps are not rendered anywhere (the chart plots history by index),
// so snapshots that only differ by timestamp are treated as identical and
// do not trigger a re-render, e.g. idle zero traffic ticking every second.
function sameSnapshot(a: TrafficSnapshot, b: TrafficSnapshot) {
  return (
    a.up === b.up &&
    a.down === b.down &&
    a.todayUp === b.todayUp &&
    a.todayDown === b.todayDown &&
    a.history.length === b.history.length &&
    a.history.every((point, index) => point.up === b.history[index].up && point.down === b.history[index].down)
  );
}

export const trafficStore = {
  getSnapshot: () => state,
  subscribe: (listener: () => void) => {
    listeners.add(listener);
    return () => listeners.delete(listener);
  },
  setSnapshot: (snapshot: TrafficSnapshot) => {
    if (state.error === null && state.snapshot && sameSnapshot(state.snapshot, snapshot)) return;
    state = { snapshot, error: null };
    notify();
  },
  setError: (error: string) => {
    if (state.error === error) return;
    state = { ...state, error };
    notify();
  },
  reset: () => {
    state = { snapshot: null, error: null };
    notify();
  },
};
