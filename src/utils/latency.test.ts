import { beforeEach, describe, expect, it } from "vitest";
import type { ProxyGroup } from "../api/mihomo";
import {
  DEFAULT_DELAY_TEST_URL,
  DEFAULT_DELAY_TIMEOUT_MS,
  DELAY_TEST_SETTINGS_STORAGE_KEY,
  clampDelayTimeoutMs,
  createProxyDelayContext,
  currentNodeDelayContext,
  effectiveDelayTestUrl,
  isValidDelayTestUrl,
  loadDelayTestSettings,
  providerNameForEntry,
  proxyDelayKey,
  proxyEntryKind,
  saveDelayTestSettings,
} from "./latency";

describe("proxy latency context", () => {
  beforeEach(() => window.localStorage.clear());

  it("uses the active group URL and the HTTPS fallback without user settings", () => {
    expect(effectiveDelayTestUrl(undefined)).toBe(DEFAULT_DELAY_TEST_URL);
    expect(effectiveDelayTestUrl("  ")).toBe(DEFAULT_DELAY_TEST_URL);
    expect(effectiveDelayTestUrl(" https://group.example.test/204 ")).toBe("https://group.example.test/204");

    const context = createProxyDelayContext(
      "ACTIVE",
      { type: "URLTest", testUrl: "https://group.example.test/204", expectedStatus: "204" },
      "same node",
      { type: "Vmess", "provider-name": "provider-a" },
    );
    expect(context).toMatchObject({
      group: "ACTIVE",
      proxy: "same node",
      provider: "provider-a",
      testUrl: "https://group.example.test/204",
      expectedStatus: "204",
      kind: "provider",
    });
  });

  it("uses the active group's URL for the automatic current-node test", () => {
    const proxies = {
      proxies: {
        ACTIVE: { type: "URLTest", now: "same node", all: ["same node"], testUrl: "https://active.example.test/204" },
        OTHER: { type: "Selector", now: "same node", all: ["same node"], testUrl: "https://other.example.test/204" },
        "same node": { type: "Vmess", "provider-name": "provider-a" },
      },
    };

    expect(currentNodeDelayContext(proxies, "ACTIVE", "same node")).toMatchObject({
      group: "ACTIVE",
      proxy: "same node",
      provider: "provider-a",
      testUrl: "https://active.example.test/204",
    });
  });

  it("resolves provider identity from explicit Mihomo metadata, not the node name", () => {
    expect(providerNameForEntry({ type: "Vmess", "provider-name": "provider-a" })).toBe("provider-a");
    expect(providerNameForEntry({ type: "Vmess", providerName: "provider-b" })).toBe("provider-b");
    expect(providerNameForEntry({ type: "Vmess" })).toBeUndefined();
    expect(proxyEntryKind({ type: "Selector", "provider-name": "stale" })).toBe("group");
    expect(proxyEntryKind({ type: "Direct" })).toBe("builtin");
    expect(proxyEntryKind({ type: "Vmess", name: "provider-a" } as ProxyGroup)).toBe("ordinary");
  });

  it("uses backend group-scoped provider metadata when provider-name is empty", () => {
    const context = createProxyDelayContext(
      "PROXY",
      {
        type: "Selector",
        all: ["HK-1"],
        memberContexts: {
          "HK-1": {
            kind: "provider",
            provider: "PROXY",
            providerResolution: "resolved",
          },
        },
      },
      "HK-1",
      { type: "Vless", "provider-name": "" },
    );

    expect(context).toMatchObject({
      group: "PROXY",
      proxy: "HK-1",
      provider: "PROXY",
      kind: "provider",
    });
  });

  it("does not fabricate a provider for an ambiguous backend resolution", () => {
    const context = createProxyDelayContext(
      "AUTO",
      {
        type: "Selector",
        memberContexts: {
          "same node": {
            kind: "ordinary",
            providerCandidates: ["provider-a", "provider-b"],
            providerResolution: "ambiguous",
          },
        },
      },
      "same node",
      { type: "Vmess", "provider-name": "" },
    );

    expect(context).toMatchObject({
      kind: "ordinary",
    });
    expect(context.provider).toBeUndefined();
  });

  it("does not reuse latency for the same node across groups, providers, or URLs", () => {
    const first = createProxyDelayContext(
      "GROUP-A",
      { type: "URLTest", testUrl: "https://a.example.test/204" },
      "same node",
      { type: "Vmess", "provider-name": "provider-a" },
    );
    const otherGroup = { ...first, group: "GROUP-B" };
    const otherProvider = { ...first, provider: "provider-b" };
    const otherUrl = { ...first, testUrl: "https://b.example.test/204" };

    expect(new Set([proxyDelayKey(first), proxyDelayKey(otherGroup), proxyDelayKey(otherProvider), proxyDelayKey(otherUrl)]).size).toBe(4);
  });

  it("prefers the user-configured URL and timeout over the group testUrl", () => {
    const group = { type: "URLTest", testUrl: "https://group.example.test/204" };
    const entry = { type: "Vmess" };

    expect(createProxyDelayContext("G", group, "node", entry, {
      url: "https://user.example.test/204",
      timeoutMs: 2_500,
    })).toMatchObject({ testUrl: "https://user.example.test/204", timeoutMs: 2_500 });

    // Empty user URL falls back to the group URL; no group URL leaves the
    // backend default (generate_204) in effect.
    expect(createProxyDelayContext("G", group, "node", entry, {
      url: "",
      timeoutMs: 3_000,
    })).toMatchObject({ testUrl: "https://group.example.test/204", timeoutMs: 3_000 });

    const fallback = createProxyDelayContext("G", { type: "Selector" }, "node", entry, {
      url: "",
      timeoutMs: DEFAULT_DELAY_TIMEOUT_MS,
    });
    expect(fallback.testUrl).toBeUndefined();
    expect(effectiveDelayTestUrl(fallback.testUrl)).toBe(DEFAULT_DELAY_TEST_URL);
    expect(fallback.timeoutMs).toBe(DEFAULT_DELAY_TIMEOUT_MS);
  });

  it("reads saved settings from localStorage when no settings are passed", () => {
    saveDelayTestSettings({ url: "https://saved.example.test/204", timeoutMs: 7_500 });
    expect(window.localStorage.getItem(DELAY_TEST_SETTINGS_STORAGE_KEY)).toContain("saved.example.test");

    const context = createProxyDelayContext(
      "G",
      { type: "URLTest", testUrl: "https://group.example.test/204" },
      "node",
      { type: "Vmess" },
    );
    expect(context).toMatchObject({ testUrl: "https://saved.example.test/204", timeoutMs: 7_500 });
  });

  it("clamps the timeout and drops non-HTTPS stored URLs", () => {
    expect(clampDelayTimeoutMs(undefined)).toBe(DEFAULT_DELAY_TIMEOUT_MS);
    expect(clampDelayTimeoutMs(Number.NaN)).toBe(DEFAULT_DELAY_TIMEOUT_MS);
    expect(clampDelayTimeoutMs(10)).toBe(1_000);
    expect(clampDelayTimeoutMs(60_000)).toBe(10_000);

    window.localStorage.setItem(
      DELAY_TEST_SETTINGS_STORAGE_KEY,
      JSON.stringify({ url: "http://insecure.example.test/204", timeoutMs: 99_999 }),
    );
    expect(loadDelayTestSettings()).toEqual({ url: "", timeoutMs: 10_000 });

    window.localStorage.setItem(DELAY_TEST_SETTINGS_STORAGE_KEY, "not json");
    expect(loadDelayTestSettings()).toEqual({ url: "", timeoutMs: DEFAULT_DELAY_TIMEOUT_MS });
  });

  it("returns a stable cached object until the stored value changes", () => {
    saveDelayTestSettings({ url: "https://cached.example.test/204", timeoutMs: 4_000 });
    const first = loadDelayTestSettings();
    expect(loadDelayTestSettings()).toBe(first);

    window.localStorage.setItem(
      DELAY_TEST_SETTINGS_STORAGE_KEY,
      JSON.stringify({ url: "https://other.example.test/204", timeoutMs: 4_000 }),
    );
    const next = loadDelayTestSettings();
    expect(next).not.toBe(first);
    expect(next.url).toBe("https://other.example.test/204");
    expect(loadDelayTestSettings()).toBe(next);
  });

  it("only accepts https:// URLs as a configured test URL", () => {
    expect(isValidDelayTestUrl("https://example.test/204")).toBe(true);
    expect(isValidDelayTestUrl(" https://example.test/204 ")).toBe(true);
    expect(isValidDelayTestUrl("http://example.test/204")).toBe(false);
    expect(isValidDelayTestUrl("example.test/204")).toBe(false);
    expect(isValidDelayTestUrl("https://")).toBe(false);
    expect(isValidDelayTestUrl("")).toBe(false);
  });

  it("does not reuse latency across different timeouts", () => {
    const base = createProxyDelayContext("G", { type: "Selector" }, "node", { type: "Vmess" }, {
      url: "",
      timeoutMs: 5_000,
    });
    expect(proxyDelayKey({ ...base, timeoutMs: 2_000 })).not.toBe(proxyDelayKey(base));
    // A context without an explicit timeout keys the same as the default.
    expect(proxyDelayKey({ ...base, timeoutMs: undefined })).toBe(proxyDelayKey(base));
  });
});
