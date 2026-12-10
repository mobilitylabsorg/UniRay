import { createHash } from "node:crypto";
import { describe, expect, it } from "vitest";

import { opens, suffixes } from "./secret";

const digest = createHash("sha256").update("friends.example").digest("hex");

describe("the hidden theme's key", () => {
  it("lists a host's domains down to two labels", () => {
    expect(suffixes("VPN.eu.friends.example.")).toEqual(["vpn.eu.friends.example", "eu.friends.example", "friends.example"]);
    expect(suffixes("10.8.0.1")).toEqual([]);
    expect(suffixes("2a00::1")).toEqual([]);
    expect(suffixes("localhost")).toEqual([]);
  });

  it("is a host in the domain, not one that only looks like it", async () => {
    expect(await opens(["ams.example.test", "vpn.friends.example"], digest)).toBe(true);
    expect(await opens(["friends.example"], digest)).toBe(true);
    expect(await opens(["notfriends.example", "friends.example.test", "10.0.0.1"], digest)).toBe(false);
    expect(await opens([], digest)).toBe(false);
  });

  it("is not opened by ordinary servers", async () => {
    expect(await opens(["ams.example.test", "vpn.example.com"])).toBe(false);
  });
});
