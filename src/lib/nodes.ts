// Advanced node settings: which servers can be chained, and what a chain looks
// like. Mirrors `uniray-core::nodes`, which decides; this only keeps the
// pickers from offering what it would refuse.

import type { Server } from "./api";

/** The longest chain: hops before the server. */
export const MAX_HOPS = 4;

/**
 * Whether the server can be part of a proxy chain or be a rule's target: a
 * plain Xray outbound. A provider's JSON config has its own routing, and
 * WireGuard, AmneziaWG and Naive run on the engine.
 */
export function canChain(server: Pick<Server, "source">): boolean {
  return !server.source || server.source.kind === "outbound";
}

/**
 * The servers `id` is reached through, then `id` itself: the first is the one
 * this machine connects to. A server that is gone ends the chain; `null` when
 * the chain loops.
 */
export function chainOf(servers: Server[], id: string): Server[] | null {
  const byId = new Map(servers.map((server) => [server.id, server]));
  const links: Server[] = [];
  const seen = new Set<string>();
  let current = byId.get(id);
  while (current) {
    if (seen.has(current.id)) return null;
    seen.add(current.id);
    links.unshift(current);
    current = current.detour ? byId.get(current.detour) : undefined;
  }
  return links;
}

/** The servers `id` may be reached through: no loop, no chain longer than the limit. */
export function chainCandidates(servers: Server[], id: string): Server[] {
  const self = servers.find((server) => server.id === id);
  if (!self || !canChain(self)) return [];
  return servers.filter((candidate) => {
    if (candidate.id === id || !canChain(candidate)) return false;
    const links = chainOf(servers.map((server) => (server.id === id ? { ...server, detour: candidate.id } : server)), id);
    return links !== null && links.length <= MAX_HOPS + 1;
  });
}

/** The servers a rule or a category may go through. */
export function targetCandidates(servers: Server[]): Server[] {
  return servers.filter(canChain);
}
