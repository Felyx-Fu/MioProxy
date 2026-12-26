import { useEffect, useSyncExternalStore } from "react";
import { mihomoApi } from "../api/mihomo";
import { formatAppError } from "../utils/appError";
import { connectionStore } from "../stores/connectionStore";

// The connection store is a singleton, so its poller is one too: module
// state lets the App root own the feed without subscribing (connection
// updates then re-render only leaf subscribers), while pages call the
// actions below directly. Mount useConnectionsFeed exactly once.
let feedEnabled = false;
let feedActive = false;
let requestInFlight = false;
let generation = 0;

export async function refreshConnections() {
  if (!feedEnabled || !feedActive || requestInFlight) return;
  const currentGeneration = generation;
  const isCurrent = () => feedActive && generation === currentGeneration;
  requestInFlight = true;
  connectionStore.setLoading(true);
  try {
    const data = await mihomoApi.connections();
    if (isCurrent()) connectionStore.setData(data);
  } catch (error) {
    if (isCurrent()) connectionStore.setError(formatAppError(error));
  } finally {
    if (isCurrent()) requestInFlight = false;
  }
}

export async function closeConnection(id: string) {
  await mihomoApi.closeConnection(id);
  await refreshConnections();
}

export async function closeAllConnections() {
  await mihomoApi.closeAllConnections();
  await refreshConnections();
}

/**
 * Subscribe to connection state only, so the 2s poll re-renders just the
 * components showing connections instead of the App root.
 */
export function useConnectionsState() {
  return useSyncExternalStore(connectionStore.subscribe, connectionStore.getSnapshot, connectionStore.getSnapshot);
}

/**
 * Owns connection polling. Mount exactly once (App root); it does not
 * subscribe, so poll results never re-render the component mounting it.
 */
export function useConnectionsFeed(enabled: boolean) {
  useEffect(() => {
    feedEnabled = enabled;
    feedActive = enabled;
    if (!enabled) {
      connectionStore.reset();
      return;
    }
    void refreshConnections();
    const timer = window.setInterval(() => {
      if (!document.hidden) void refreshConnections();
    }, 2000);
    const onVisibilityChange = () => {
      if (!document.hidden) void refreshConnections();
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisibilityChange);
      feedActive = false;
      // Retired requests must not publish data or unlock a newer request.
      generation += 1;
      requestInFlight = false;
    };
  }, [enabled]);
}

export function useConnections(enabled: boolean) {
  useConnectionsFeed(enabled);
  const state = useConnectionsState();
  return { ...state, refresh: refreshConnections, closeConnection, closeAllConnections };
}
