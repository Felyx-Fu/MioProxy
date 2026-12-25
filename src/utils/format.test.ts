import { describe, expect, it } from "vitest";
import { formatBytes, formatDate, formatRate, latencyTone, maskUrl } from "./format";

describe("formatBytes", () => {
  it("formats bytes and scaled units", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1024)).toBe("1.00 KB");
    expect(formatBytes(1536)).toBe("1.50 KB");
    expect(formatBytes(10 * 1024)).toBe("10 KB");
    expect(formatBytes(5 * 1024 ** 3)).toBe("5.00 GB");
    expect(formatBytes(3 * 1024 ** 5)).toBe("3072 TB");
  });

  it("returns a dash for missing or invalid values", () => {
    expect(formatBytes(null)).toBe("—");
    expect(formatBytes(undefined)).toBe("—");
    expect(formatBytes(Number.NaN)).toBe("—");
    expect(formatBytes(Number.POSITIVE_INFINITY)).toBe("—");
    expect(formatBytes(-1)).toBe("—");
  });
});

describe("formatRate", () => {
  it("appends per-second suffix", () => {
    expect(formatRate(2048)).toBe("2.00 KB/s");
    expect(formatRate(null)).toBe("—");
  });
});

describe("formatDate", () => {
  it("returns a dash for missing or invalid values", () => {
    expect(formatDate(null)).toBe("-");
    expect(formatDate(undefined)).toBe("-");
    expect(formatDate(Number.NaN)).toBe("-");
  });

  it("formats epoch seconds", () => {
    expect(formatDate(0, "en-US")).not.toBe("-");
  });
});

describe("maskUrl", () => {
  it("hides path and query of subscription urls", () => {
    expect(maskUrl("https://example.com/sub?token=secret")).toBe("https://example.com/…");
  });

  it("hides unparsable values entirely", () => {
    expect(maskUrl("not a url")).toBe("已隐藏订阅地址");
  });
});

describe("latencyTone", () => {
  it("classifies delay ranges", () => {
    expect(latencyTone(0)).toBe("fast");
    expect(latencyTone(159)).toBe("fast");
    expect(latencyTone(160)).toBe("medium");
    expect(latencyTone(349)).toBe("medium");
    expect(latencyTone(350)).toBe("slow");
  });

  it("returns unknown for missing or invalid values", () => {
    expect(latencyTone(null)).toBe("unknown");
    expect(latencyTone(undefined)).toBe("unknown");
    expect(latencyTone(Number.NaN)).toBe("unknown");
    expect(latencyTone(-5)).toBe("unknown");
  });
});
