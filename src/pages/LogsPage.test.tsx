import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { LogEntry } from "../hooks/useLogs";
import { I18nProvider } from "../i18n/I18nProvider";
import { LogsPage } from "./LogsPage";

function entries(count: number): LogEntry[] {
  return Array.from({ length: count }, (_, index) => ({
    timestamp: 1_700_000_000_000 + index * 1000,
    level: "INFO" as const,
    message: `entry-${index}`,
  }));
}

function renderLogs(count: number) {
  return render(
    <I18nProvider>
      <LogsPage
        state={{
          entries: entries(count),
          paused: false,
          frozenEntries: [],
          bufferedCount: 0,
          clear: vi.fn(),
          setPaused: vi.fn(),
        }}
      />
    </I18nProvider>,
  );
}

afterEach(() => cleanup());

describe("LogsPage render limit", () => {
  it("renders only the latest 300 rows and loads earlier ones on demand", () => {
    const { container } = renderLogs(1000);
    expect(container.querySelectorAll("tbody tr")).toHaveLength(300);
    expect(screen.getByText("entry-999")).toBeInTheDocument();
    expect(screen.queryByText("entry-0")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /显示更早日志|Show earlier logs/ }));
    expect(container.querySelectorAll("tbody tr")).toHaveLength(600);
    expect(screen.getByText("entry-400")).toBeInTheDocument();
  });

  it("renders everything when below the limit", () => {
    const { container } = renderLogs(12);
    expect(container.querySelectorAll("tbody tr")).toHaveLength(12);
    expect(screen.queryByRole("button", { name: /显示更早日志|Show earlier logs/ })).not.toBeInTheDocument();
  });
});
