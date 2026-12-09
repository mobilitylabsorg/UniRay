import { createPinia } from "pinia";
import { createApp } from "vue";

import App from "./App.vue";
import { i18n } from "./i18n";
import { router } from "./router";
import "./styles.css";

async function start() {
  // Opened in a plain browser during development there is no backend: a stand-in
  // answers (src/dev/mock.ts). The branch is dropped from production builds.
  if (import.meta.env.DEV && !("__TAURI_INTERNALS__" in window)) {
    await (await import("./dev/mock")).installMock();
  }
  createApp(App).use(createPinia()).use(router).use(i18n).mount("#app");
}

void start();
