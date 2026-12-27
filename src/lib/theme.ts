// System colors (Material You on Android 12+) applied over the UI's own
// palette from styles.css.
//
// The tokens are set as inline custom properties on <html> rather than through
// an injected <style>: CSSOM changes are not subject to the page's CSP, and the
// inline values win over the stylesheet's :root rules in both themes.

import { ref } from "vue";

import { api, type ColorMode, type ColorTokens, type CustomStyle, type SystemColors, type Theme } from "./api";
import { DEFAULT_STYLE, normalizeStyle, styleVars } from "./customStyle";

/** The tokens the system palette may replace; status colors keep their meaning. */
const TOKENS = ["bg", "surface", "raised", "line", "ink", "muted", "accent", "accent-ink", "accent-soft"];

const darkQuery = window.matchMedia("(prefers-color-scheme: dark)");
let palette: SystemColors | null = null;

/** The look chosen in the settings: the theme and day, night or the system's. */
let theme: Theme = "classic";
let colorMode: ColorMode = "system";
let style: CustomStyle = DEFAULT_STYLE;
/** The properties the user's own theme has set on <html>. */
let styled: string[] = [];

/** Whether the night palette is on, for what must follow it (the mascot). */
export const dark = ref(false);

/** The themes in the list. */
export const THEMES: Theme[] = ["classic", "gamer", "anime", "custom"];
/** Every theme there is: the hidden one works once chosen, found or not. */
const ALL_THEMES: Theme[] = [...THEMES, "zebra"];
export const COLOR_MODES: ColorMode[] = ["system", "light", "dark"];

/** Whether the night palette is in use now. */
export function isDark(mode: ColorMode = colorMode): boolean {
  return mode === "system" ? darkQuery.matches : mode === "dark";
}

/** Sets the theme and the day/night on <html>; unknown values fall back to the defaults. */
export function setAppearance(nextTheme: Theme | undefined, nextMode: ColorMode | undefined, nextStyle?: CustomStyle) {
  style = normalizeStyle(nextStyle);
  theme = ALL_THEMES.includes(nextTheme as Theme) ? (nextTheme as Theme) : "classic";
  colorMode = COLOR_MODES.includes(nextMode as ColorMode) ? (nextMode as ColorMode) : "system";
  apply();
}

function apply() {
  const html = document.documentElement;
  html.setAttribute("data-theme", theme);
  dark.value = isDark();
  html.setAttribute("data-mode", dark.value ? "dark" : "light");
  const root = html.style;
  for (const name of styled) root.removeProperty(name);
  styled = [];
  if (theme === "custom") {
    const vars = styleVars(style, dark.value);
    for (const [name, value] of Object.entries(vars)) root.setProperty(name, value);
    root.setProperty("color-scheme", dark.value ? "dark" : "light");
    styled = [...Object.keys(vars), "color-scheme"];
    return;
  }
  // The system's own palette (Material You) belongs to the default theme
  // following the system; any other choice has its own colors.
  const own = theme === "classic" && colorMode === "system";
  const tokens: ColorTokens | undefined = own ? (darkQuery.matches ? palette?.dark : palette?.light) : undefined;
  for (const name of TOKENS) {
    const value = tokens?.[name];
    if (value) root.setProperty(`--color-${name}`, value);
    else root.removeProperty(`--color-${name}`);
  }
}

async function refresh() {
  palette = await api.systemColors().catch(() => null);
  apply();
}

/** Starts following the system palette and theme. */
export async function followSystemColors() {
  darkQuery.addEventListener("change", apply);
  // The wallpaper, and with it the palette, may change while the app is away.
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") refresh();
  });
  await refresh();
}
