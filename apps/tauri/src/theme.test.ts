import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  normalizeThemePreference,
  readSystemDark,
  resolveTheme,
} from "./theme.ts";

describe("normalizeThemePreference", () => {
  it("keeps system/dark/light", () => {
    assert.equal(normalizeThemePreference("system"), "system");
    assert.equal(normalizeThemePreference("dark"), "dark");
    assert.equal(normalizeThemePreference("light"), "light");
  });

  it("falls back to system for junk", () => {
    assert.equal(normalizeThemePreference("midnight"), "system");
    assert.equal(normalizeThemePreference(null), "system");
    assert.equal(normalizeThemePreference(undefined), "system");
    assert.equal(normalizeThemePreference(1), "system");
  });
});

describe("resolveTheme", () => {
  it("maps dark preference to midnight", () => {
    assert.equal(resolveTheme("dark", true), "midnight");
    assert.equal(resolveTheme("dark", false), "midnight");
  });

  it("maps light preference to nord", () => {
    assert.equal(resolveTheme("light", true), "nord");
    assert.equal(resolveTheme("light", false), "nord");
  });

  it("follows system when preference is system", () => {
    assert.equal(resolveTheme("system", true), "midnight");
    assert.equal(resolveTheme("system", false), "nord");
  });
});

describe("readSystemDark", () => {
  it("uses MediaQueryList when provided", () => {
    assert.equal(readSystemDark({ matches: true } as MediaQueryList), true);
    assert.equal(readSystemDark({ matches: false } as MediaQueryList), false);
  });
});
