<script setup lang="ts">
import { isMac } from "./platform";
import { prefs } from "./preferences";
import { onMounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { ArrowDownCircle, X } from "lucide-vue-next";

const busy = ref(false);
const message = ref("");
const available = ref("");
defineEmits<{ contextmenu: [event: MouseEvent] }>();
defineExpose({ check, busy });

async function check(manual: boolean) {
  if (busy.value) return;
  busy.value = true;
  available.value = "";
  message.value = manual ? "正在检查更新…" : "";
  try {
    const [version, next] = await invoke<[string, string | null]>("check_update");
    available.value = next || "";
    message.value = next ? `发现新版本 v${next}` : manual ? `v${version} 已是最新版` : "";
  } catch (error) {
    if (manual) message.value = `检查失败：${error}`;
  } finally {
    busy.value = false;
  }
}

async function install() {
  if (busy.value || !available.value) return;
  busy.value = true;
  message.value = `正在下载并安装 v${available.value}…`;
  try {
    await invoke("install_update", { version: available.value });
    if (isMac) {
      message.value = "正在重启…";
    } else {
      message.value = "已启动安装程序，请按提示完成更新";
      busy.value = false;
    }
  } catch (error) {
    message.value = `更新失败：${error}`;
    busy.value = false;
  }
}

onMounted(() => { if (prefs.value!.autoUpdate) void check(false); });
</script>

<template>
  <header @contextmenu.prevent="$emit('contextmenu', $event)">
    <slot />
    <button
      v-if="available"
      :title="'查看新版本 v' + available"
      aria-label="查看新版本"
      :disabled="busy"
      @click="message = `发现新版本 v${available}`"
    ><ArrowDownCircle /></button>
  </header>
  <div v-if="message" class="update" role="status">
    <button v-if="!busy" title="关闭更新提示" @click="message = ''"><X /></button>
    {{ message }}
    <button v-if="available && !busy" class="blue" @click="install">下载、安装并重启</button>
  </div>
</template>

<style scoped>
header button { margin-left: auto; }
.update {
  background: var(--bg);
  border: 1px solid var(--edge);
  border-radius: 8px;
  padding: 8px;
  margin-bottom: 10px;
  font-size: 12px;
  line-height: 20px;
  overflow-wrap: anywhere;
  max-height: 28vh;
  overflow: auto;
}
.update button[title] { float: right; padding: 2px; }
.update .blue { width: 100%; font-weight: 600; }
</style>
