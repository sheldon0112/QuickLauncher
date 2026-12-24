import Quick from "./Quick.vue";
import { createApp } from "vue";
import App from "./App.vue";
import "./style.css";
import { invoke } from "@tauri-apps/api/core";
import { isMac } from "./platform";

createApp(location.search === "?quick" ? Quick : App).mount("#app");

window.addEventListener("keydown", (event) => {
  const matched = isMac
    ? event.code === "Space" &&
      event.altKey &&
      !event.metaKey &&
      !event.ctrlKey &&
      !event.shiftKey
    : event.code === "Space" &&
      event.ctrlKey &&
      event.altKey &&
      !event.metaKey &&
      !event.shiftKey;
  if (matched) {
    event.preventDefault();
    if (!event.repeat)
      void invoke(location.search === "?quick" ? "dismiss" : "quick");
  }
});
