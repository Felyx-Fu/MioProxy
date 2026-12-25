import type { ComponentProps } from "react";
import { closeAllConnections, closeConnection, refreshConnections, useConnectionsState } from "../hooks/useConnections";
import { useLogsState } from "../hooks/useLogs";
import { useTrafficState } from "../hooks/useTraffic";
import { ConnectionsPage } from "../pages/ConnectionsPage";
import { DashboardPage } from "../pages/DashboardPage";
import { LogsPage } from "../pages/LogsPage";
import { RuntimeStatusBar } from "./RuntimeStatusBar";

// Live-data subscriptions live in these leaf wrappers instead of the App
// root: traffic ticks, log bursts and the 2s connection poll re-render
// only the region showing that data, not the whole tree (sidebar, page
// logic, delay-settings reads in App, ...). The feeds themselves are
// mounted once in App via useTrafficFeed/useLogsFeed/useConnectionsFeed.

type DashboardLiveProps = Omit<ComponentProps<typeof DashboardPage>, "traffic" | "connectionCount" | "memory">;

export function DashboardLive(props: DashboardLiveProps) {
  const traffic = useTrafficState();
  const connections = useConnectionsState();
  return (
    <DashboardPage
      {...props}
      traffic={traffic.snapshot}
      connectionCount={connections.data ? connections.data.connections.length : null}
      memory={connections.data?.memory ?? null}
    />
  );
}

type RuntimeStatusBarLiveProps = Omit<ComponentProps<typeof RuntimeStatusBar>, "traffic" | "connectionCount">;

export function RuntimeStatusBarLive(props: RuntimeStatusBarLiveProps) {
  const traffic = useTrafficState();
  const connections = useConnectionsState();
  return (
    <RuntimeStatusBar
      {...props}
      traffic={traffic.snapshot}
      connectionCount={connections.data ? connections.data.connections.length : null}
    />
  );
}

export function ConnectionsLive() {
  const state = useConnectionsState();
  return (
    <ConnectionsPage
      state={state}
      onRefresh={refreshConnections}
      onClose={closeConnection}
      onCloseAll={closeAllConnections}
    />
  );
}

export function LogsLive() {
  const state = useLogsState();
  return <LogsPage state={state} />;
}
