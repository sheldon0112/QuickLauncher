import Quick from "./Quick.vue";
import { createApp } from "vue";
import App from "./App.vue";
import "./style.css";
createApp(location.search === "?quick" ? Quick : App).mount("#app");

import { invoke } from "@tauri-apps/api/core";
window.addEventListener("keydown", (event) => {
  if (
    event.code === "Space" &&
    event.altKey &&
    !event.metaKey &&
    !event.ctrlKey &&
    !event.shiftKey
  ) {
    event.preventDefault();
    if (!event.repeat)
      void invoke(location.search === "?quick" ? "dismiss" : "quick");
  }
});
