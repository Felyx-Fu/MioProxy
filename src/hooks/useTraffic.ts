import { listen } from "@tauri-apps/api/event";
import { useEffect, useSyncExternalStore } from "react";
import type { TrafficSnapshot } from "../api/mihomo";
import { trafficStore } from "../stores/trafficStore";

/**
 * Subscribe to traffic state only. Leaf components that display traffic use
 * this so a snapshot update re-renders just them, not the App root.
 */
export function useTrafficState() {
  return useSyncExternalStore(trafficStore.subscribe, trafficStore.getSnapshot, trafficStore.getSnapshot);
}

/**
 * Owns the Tauri event listeners feeding the traffic store. Mount exactly
 * once (App root); it does not subscribe, so traffic updates never
 * re-render the component that mounts it.
 */
export function useTrafficFeed() {
  useEffect(() => {
    let active = true;
    let unlistenTraffic: (() => void) | undefined;
    let unlistenStopped: (() => void) | undefined;
    void listen<TrafficSnapshot>("mihomo-traffic", (event) => trafficStore.setSnapshot(event.payload)).then((unlisten) => {
      if (active) unlistenTraffic = unlisten;
      else unlisten();
    });
    void listen("mihomo-stopped", () => trafficStore.reset()).then((unlisten) => {
      if (active) unlistenStopped = unlisten;
      else unlisten();
    });
    return () => {
      active = false;
      unlistenTraffic?.();
      unlistenStopped?.();
    };
  }, []);
}

export function useTraffic() {
  useTrafficFeed();
  return useTrafficState();
}
