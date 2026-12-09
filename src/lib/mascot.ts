import type { Component } from "vue";

import type { Theme } from "./api";

/**
 * A small illustration a theme may have next to the connection's status text
 * (the power card). A theme without an entry shows nothing and takes no
 * space. Register a component here to give a theme one, e.g.
 * `anime: defineAsyncComponent(() => import("../components/mascots/Anime.vue"))`.
 * None is shipped yet.
 */
export const MASCOTS: Partial<Record<Theme, Component>> = {};
