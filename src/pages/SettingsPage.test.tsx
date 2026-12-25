import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AppearanceProvider } from "../appearance/AppearanceProvider";
import { I18nProvider } from "../i18n/I18nProvider";
import { DELAY_TEST_SETTINGS_STORAGE_KEY, loadDelayTestSettings } from "../utils/latency";
import { SettingsPage } from "./SettingsPage";

function renderSettings() {
  if (typeof window.matchMedia !== "function") {
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      value: (query: string) => ({
        matches: false,
        media: query,
        onchange: null,
        addListener: () => undefined,
        removeListener: () => undefined,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
        dispatchEvent: () => false,
      } as MediaQueryList),
    });
  }
  return render(
    <I18nProvider>
      <AppearanceProvider>
        <SettingsPage
          status={null}
          coreState="stopped"
          proxyStatus={null}
          proxyState="disabled"
          tunStatus={null}
          tunBusy={false}
          serviceConnection={null}
          startup={null}
          updatePreferences={null}
          busy={false}
          onRequestProxyTransition={vi.fn()}
          onRequestTunTransition={vi.fn()}
          onToggleStartup={vi.fn()}
          onToggleMinimized={vi.fn()}
          onToggleUpdatePreference={vi.fn()}
          appUpdate={{
            currentVersion: "1.0.3",
            updating: false,
            checkpoint: null,
            recoveryError: null,
            checking: false,
            installing: false,
            downloading: false,
            downloaded: false,
            progress: null,
            availableVersion: null,
            releaseNotes: null,
            error: null,
          }}
          onCheckForUpdate={vi.fn()}
          onInstallUpdate={vi.fn()}
          coreUpdate={null}
          coreUpdateBusy={false}
          onCheckCoreUpdate={vi.fn()}
          onInstallCoreUpdate={vi.fn()}
          diagnosticBusy={false}
          diagnosticPath={null}
          onGenerateDiagnosticBundle={vi.fn()}
          onNavigate={vi.fn()}
        />
      </AppearanceProvider>
    </I18nProvider>,
  );
}

describe("SettingsPage latency test settings", () => {
  beforeEach(() => {
    window.localStorage.clear();
    window.localStorage.setItem("mioproxy.ui.language:v1", "en-US");
  });

  afterEach(() => cleanup());

  it("saves an HTTPS URL and clamped timeout to localStorage", () => {
    renderSettings();
    fireEvent.click(screen.getByRole("button", { name: "Network" }));

    fireEvent.change(screen.getByLabelText("Latency test URL"), {
      target: { value: "https://delay.example.test/204" },
    });
    fireEvent.change(screen.getByLabelText("Latency test timeout (ms)"), {
      target: { value: "60000" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    expect(screen.getByRole("status")).toHaveTextContent("Latency test settings saved.");
    expect(loadDelayTestSettings()).toEqual({ url: "https://delay.example.test/204", timeoutMs: 10_000 });
    expect(screen.getByLabelText("Latency test timeout (ms)")).toHaveValue(10_000);
  });

  it("rejects a non-HTTPS URL without saving", () => {
    renderSettings();
    fireEvent.click(screen.getByRole("button", { name: "Network" }));

    fireEvent.change(screen.getByLabelText("Latency test URL"), {
      target: { value: "http://delay.example.test/204" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    expect(screen.getByRole("alert")).toHaveTextContent("https://");
    expect(window.localStorage.getItem(DELAY_TEST_SETTINGS_STORAGE_KEY)).toBeNull();
  });
});
