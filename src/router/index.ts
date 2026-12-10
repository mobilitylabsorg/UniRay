import { createRouter, createWebHashHistory } from "vue-router";

import ConnectView from "../views/ConnectView.vue";

export const router = createRouter({
  history: createWebHashHistory(),
  routes: [
    { path: "/", name: "connect", component: ConnectView },
    // The whole list: a tab on a TV, "all servers" from a phone's connection
    // screen, where it is shown in short.
    { path: "/servers", name: "servers", component: () => import("../views/ServersView.vue") },
    { path: "/routing", name: "routing", component: () => import("../views/RoutingView.vue") },
    // What the core has connected to lately, each with a way to send it elsewhere.
    { path: "/connections", name: "connections", component: () => import("../views/ConnectionsView.vue") },
    // macOS: the panel under the menu bar icon, a window of its own.
    { path: "/panel", name: "panel", component: () => import("../views/PanelView.vue") },
    { path: "/logs", name: "logs", component: () => import("../views/LogsView.vue") },
    { path: "/settings", name: "settings", component: () => import("../views/SettingsView.vue") },
  ],
});
