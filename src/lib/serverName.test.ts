import { describe, expect, it } from "vitest";

import { parseServerName, pickerLine } from "./serverName";

describe("pickerLine", () => {
  it("keeps the country flag in front of the name", () => {
    expect(pickerLine(parseServerName("🇩🇪 【⚗️】 Bokrug | Hysteria"))).toBe("🇩🇪 ⚗️ Bokrug · Hysteria");
  });

  it("shows the globe of a balancer and nothing for a name without a flag", () => {
    expect(pickerLine(parseServerName("🌐 Auto"))).toBe("🌐 Auto");
    expect(pickerLine(parseServerName("My server"))).toBe("My server");
  });
});

describe("parseServerName", () => {
  it("takes the place after a bar for the name when only it has a flag", () => {
    expect(parseServerName("Мобильная сеть | 🇬🇧 United Kingdom | 🌐 | [*CIDR]")).toEqual({
      country: "GB",
      globe: false,
      emoji: null,
      title: "United Kingdom",
      details: ["Мобильная сеть", "🌐 | [*CIDR]"],
    });
    expect(parseServerName("Мобильная сеть | 🇩🇪 Germany — #5")).toMatchObject({ country: "DE", title: "Germany — #5", details: ["Мобильная сеть"] });
  });

  it("takes a globe with a name, not a part of flags alone", () => {
    expect(parseServerName("Мобильная сеть | 🌐 Anycast-IP | 🇫🇷 🇬🇧 | [*CIDR]")).toMatchObject({
      country: null,
      globe: true,
      title: "Anycast-IP",
      details: ["Мобильная сеть", "🇫🇷 🇬🇧 | [*CIDR]"],
    });
    expect(parseServerName("Server | 🇫🇷 🇬🇧")).toMatchObject({ country: null, title: "Server", details: ["🇫🇷 🇬🇧"] });
  });

  it("leaves the other names as they were", () => {
    expect(parseServerName("🇫🇮 Финляндия | Claude IP | TCP")).toMatchObject({ country: "FI", title: "Финляндия", details: ["Claude IP | TCP"] });
    expect(parseServerName("🇩🇪 【⚗️】 Bokrug | Hysteria")).toMatchObject({ country: "DE", emoji: "⚗️", title: "Bokrug", details: ["Hysteria"] });
    expect(parseServerName("🌐【⚡ Обычные 】")).toMatchObject({ globe: true, emoji: "⚡", title: "Обычные" });
    expect(parseServerName("Мобильная сеть | 0.0.0.0")).toMatchObject({ country: null, title: "Мобильная сеть", details: ["0.0.0.0"] });
  });
});
