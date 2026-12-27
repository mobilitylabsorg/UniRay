import { describe, expect, it } from "vitest";

import { ACCENTS, contrast, DEFAULT_STYLE, normalizeStyle, palette, parseHex, SHAPES, styleVars, TINTS } from "./customStyle";

describe("parseHex", () => {
  it("reads both lengths, with and without the #", () => {
    expect(parseHex("#1F6FEB")).toBe("#1f6feb");
    expect(parseHex(" abc ")).toBe("#aabbcc");
  });
  it("refuses anything else", () => {
    for (const text of ["", "#12", "red", "#12345g", "url(x)"]) expect(parseHex(text)).toBeNull();
  });
});

describe("normalizeStyle", () => {
  it("fills in what is missing or unknown", () => {
    expect(normalizeStyle(undefined)).toEqual(DEFAULT_STYLE);
    expect(normalizeStyle({ accent: "nope", tint: "loud" as never, shape: "round" })).toEqual({ ...DEFAULT_STYLE, shape: "round" });
  });
});

describe("palette", () => {
  it("every text colour reads on its surfaces, whatever the colour", () => {
    for (const accent of [...ACCENTS, "#000000", "#ffffff", "#ffff00", "#0000ff", "#808080", "#ff00ff", "#00ff00"]) {
      for (const tint of TINTS) {
        for (const dark of [false, true]) {
          const p = palette({ accent, tint, shape: "medium" }, dark);
          const pairs: [string, string][] = [
            ...["ink", "muted", "accent", "danger", "warn", "down", "up", "good"].flatMap((text) => ["bg", "surface", "raised"].map((on): [string, string] => [text, on])),
            ["ink", "accent-soft"], ["accent", "accent-soft"], ["good", "good-soft"], ["accent-ink", "accent"],
            ["danger", "danger-soft"], ["danger-ink", "danger"], ["warn", "warn-soft"],
          ];
          for (const [text, on] of pairs) {
            expect(contrast(p[text], p[on]), `${accent} ${tint} ${dark ? "dark" : "light"}: ${text} on ${on}`).toBeGreaterThanOrEqual(4.5);
          }
        }
      }
    }
  });
  it("gives the corners with the colours", () => {
    for (const shape of SHAPES) expect(styleVars({ ...DEFAULT_STYLE, shape }, true)["--r"]).toMatch(/rem$/);
  });
});
