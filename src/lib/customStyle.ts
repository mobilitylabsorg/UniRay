// The user's own theme: a colour, how much of it the backgrounds take, and
// the corners. Both palettes, day and night, are worked out from the colour,
// and every text colour is moved until it reads on the surfaces it is used on.

import type { CustomShape, CustomStyle, CustomTint } from "./api";

export const TINTS: CustomTint[] = ["none", "soft", "strong"];
export const SHAPES: CustomShape[] = ["sharp", "medium", "round"];
/** Ready colours: a system colour picker is not everywhere (Android TV). */
export const ACCENTS = ["#0b7a5e", "#1f6feb", "#7c3aed", "#d6336c", "#d9480f", "#e0a800", "#2f9e44", "#0c8599"];
export const DEFAULT_STYLE: CustomStyle = { accent: "#1f6feb", tint: "soft", shape: "medium" };

type Rgb = [number, number, number];

/** `#rgb` or `#rrggbb`, the `#` optional, as `#rrggbb`; null for anything else. */
export function parseHex(text: string): string | null {
  const hex = text.trim().replace(/^#/, "").toLowerCase();
  if (/^[0-9a-f]{6}$/.test(hex)) return `#${hex}`;
  if (/^[0-9a-f]{3}$/.test(hex)) return `#${[...hex].map((digit) => digit + digit).join("")}`;
  return null;
}

/** Missing or unknown values (a hand edit, another version) become the defaults. */
export function normalizeStyle(style: Partial<CustomStyle> | null | undefined): CustomStyle {
  return {
    accent: parseHex(String(style?.accent ?? "")) ?? DEFAULT_STYLE.accent,
    tint: TINTS.includes(style?.tint as CustomTint) ? (style!.tint as CustomTint) : DEFAULT_STYLE.tint,
    shape: SHAPES.includes(style?.shape as CustomShape) ? (style!.shape as CustomShape) : DEFAULT_STYLE.shape,
  };
}

const rgb = (hex: string): Rgb => [1, 3, 5].map((at) => parseInt(hex.slice(at, at + 2), 16)) as Rgb;
const hexOf = (color: Rgb) => `#${color.map((part) => Math.round(part).toString(16).padStart(2, "0")).join("")}`;

/** `share` of `over` laid on `base`. */
function mix(base: string, over: string, share: number): string {
  const [a, b] = [rgb(base), rgb(over)];
  return hexOf(a.map((part, index) => part + (b[index] - part) * share) as Rgb);
}

function luminance(hex: string): number {
  const [r, g, b] = rgb(hex).map((part) => {
    const value = part / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** The WCAG contrast ratio of two colours. */
export function contrast(a: string, b: string): number {
  const [light, dim] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (light + 0.05) / (dim + 0.05);
}

/** The colour moved towards `end` until it reads (4.5:1) on all of `on`. */
function readable(color: string, end: string, on: string[]): string {
  for (let step = 0; step <= 50; step++) {
    const next = mix(color, end, step / 50);
    if (on.every((surface) => contrast(next, surface) >= 4.5)) return next;
  }
  return end;
}

const BASE = {
  light: {
    bg: "#f4f5f7", surface: "#ffffff", raised: "#eceef2", line: "#dfe2e8", ink: "#14171c", muted: "#5d6676",
    danger: "#b02e2e", "danger-soft": "#fbe7e7", "danger-ink": "#ffffff", warn: "#8a5a00", "warn-soft": "#fbf0dc",
    down: "#136f8f", up: "#5b4bb0",
  },
  dark: {
    bg: "#0e1013", surface: "#171a1f", raised: "#20242b", line: "#2a2f38", ink: "#eceef2", muted: "#a3acba",
    danger: "#f07070", "danger-soft": "#3a1c1c", "danger-ink": "#1a0606", warn: "#e5a23c", "warn-soft": "#3a2c14",
    down: "#6cc4e6", up: "#a99bf0",
  },
};

const SHARE = { none: 0, soft: 0.05, strong: 0.12 };

/** The colour tokens of styles.css for the style, by day or by night. */
export function palette(style: CustomStyle, dark: boolean): Record<string, string> {
  const base = dark ? BASE.dark : BASE.light;
  const end = dark ? "#ffffff" : "#000000";
  const share = SHARE[style.tint];
  const bg = mix(base.bg, style.accent, share);
  // By day the cards stay white; by night they take the colour as well.
  const surface = dark ? mix(base.surface, style.accent, share) : base.surface;
  const raised = mix(base.raised, style.accent, share * 1.3);
  const line = mix(base.line, style.accent, share * 1.8);
  const soft = mix(surface, style.accent, dark ? 0.2 : 0.13);
  const surfaces = [bg, surface, raised];
  const accent = readable(style.accent, end, [...surfaces, soft]);
  const accentInk = contrast("#ffffff", accent) >= contrast("#0e1013", accent) ? "#ffffff" : "#0e1013";
  return {
    bg, surface, raised, line,
    ink: readable(base.ink, end, [...surfaces, soft]),
    muted: readable(base.muted, end, surfaces),
    accent, "accent-ink": accentInk, "accent-soft": soft,
    danger: readable(base.danger, end, [...surfaces, base["danger-soft"]]),
    "danger-soft": base["danger-soft"], "danger-ink": base["danger-ink"],
    warn: readable(base.warn, end, [...surfaces, base["warn-soft"]]),
    "warn-soft": base["warn-soft"],
    down: readable(base.down, end, surfaces),
    up: readable(base.up, end, surfaces),
    good: accent, "good-soft": soft,
  };
}

const CORNERS: Record<CustomShape, [string, string]> = {
  sharp: ["0.375rem", "22%"],
  medium: ["1rem", "50%"],
  round: ["1.5rem", "50%"],
};

/** The style as custom properties, for <html> and for its swatch in the settings. */
export function styleVars(style: CustomStyle, dark: boolean): Record<string, string> {
  const [radius, power] = CORNERS[style.shape];
  const vars: Record<string, string> = { "--r": radius, "--power-radius": power };
  for (const [name, value] of Object.entries(palette(style, dark))) vars[`--color-${name}`] = value;
  return vars;
}
