// Run with `pnpm test:unit` (node's own test runner, no extra dependencies).
import assert from "node:assert/strict";
import { test } from "node:test";

import type { Server } from "./api.ts";
import { canChain, chainCandidates, chainOf, MAX_HOPS, targetCandidates } from "./nodes.ts";

function server(id: string, extra: Partial<Server> = {}): Server {
  return {
    id,
    name: id,
    protocol: "vless",
    address: `${id}.example`,
    port: 443,
    transport: "raw",
    security: "tls",
    link: null,
    subscriptionId: null,
    delayMs: null,
    source: { kind: "outbound", value: {} },
    ...extra,
  };
}

test("a chain runs from the first hop to the server", () => {
  const all = [server("a"), server("b", { detour: "a" }), server("c", { detour: "b" })];
  assert.deepEqual(chainOf(all, "c")?.map((link) => link.id), ["a", "b", "c"]);
  assert.deepEqual(chainOf(all, "a")?.map((link) => link.id), ["a"]);
});

test("a loop has no chain, and a removed server ends one", () => {
  assert.equal(chainOf([server("a", { detour: "b" }), server("b", { detour: "a" })], "a"), null);
  assert.deepEqual(chainOf([server("a", { detour: "gone" })], "a")?.map((link) => link.id), ["a"]);
});

test("only plain Xray servers are offered", () => {
  const wireguard = server("wg", { source: { kind: "wireGuard", value: {} } });
  const json = server("json", { source: { kind: "config", value: {} } });
  const all = [server("a"), server("b"), wireguard, json];
  assert.equal(canChain(wireguard), false);
  assert.equal(canChain(server("legacy", { source: undefined })), true);
  assert.deepEqual(chainCandidates(all, "a").map((candidate) => candidate.id), ["b"]);
  assert.deepEqual(chainCandidates(all, "wg"), []);
  assert.deepEqual(targetCandidates(all).map((candidate) => candidate.id), ["a", "b"]);
});

test("a server that would close a loop is not offered", () => {
  const all = [server("a"), server("b", { detour: "a" }), server("c", { detour: "b" })];
  assert.deepEqual(chainCandidates(all, "a").map((candidate) => candidate.id), []);
  assert.deepEqual(chainCandidates(all, "b").map((candidate) => candidate.id), ["a"]);
});

test("a chain is as long as the limit allows", () => {
  const all = [server("n0")];
  for (let index = 1; index <= MAX_HOPS; index++) all.push(server(`n${index}`, { detour: `n${index - 1}` }));
  const extra = server("extra");
  const offered = chainCandidates([...all, extra], "extra").map((candidate) => candidate.id);
  assert.ok(offered.includes("n3"));
  assert.ok(!offered.includes(`n${MAX_HOPS}`), "n4 would make extra's chain five hops");
});
