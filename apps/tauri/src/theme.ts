/** Theme preference vs resolved visual scheme. */

export type ThemePreference = "system" | "dark" | "light";
export type ResolvedTheme = "midnight" | "nord";

export function normalizeThemePreference(raw: unknown): ThemePreference {
  if (raw === "dark" || raw === "light" || raw === "system") return raw;
  return "system";
}

/**
 * Map user preference + OS dark mode → CSS data-theme scheme.
 * dark → Midnight Fluent; light → Nord Mist; system → follows OS.
 */
export function resolveTheme(pref: ThemePreference, systemDark: boolean): ResolvedTheme {
  if (pref === "dark") return "midnight";
  if (pref === "light") return "nord";
  return systemDark ? "midnight" : "nord";
}

export function readSystemDark(mql?: MediaQueryList | null): boolean {
  if (mql) return mql.matches;
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    return window.matchMedia("(prefers-color-scheme: dark)").matches;
  }
  // Desktop default when media query unavailable: dark (matches prior Bondsmith UI).
  return true;
}
