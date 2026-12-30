<script setup lang="ts">
import { computed, ref, onMounted, onUnmounted, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { Globe, RotateCw, Square, Terminal, X } from "lucide-vue-next";
import { canOpenBrowser, formatModuleTiming, formatPort, type Module, type Timing } from "./modules";
import { baseName, createFocusRestorer } from "./platform";

const props = defineProps<{
  items: Module[];
  states: Record<string, string>;
  instances: Record<string, number>;
  timings: Record<string, Timing>;
  urls: Record<string, string>;
  busy: Set<string>;
  now: number;
  labelOf: (project: string) => string;
}>();

const emit = defineEmits<{
  close: [];
  inspect: [module: Module];
  refresh: [];
}>();

const dialog = ref<HTMLDialogElement>();
const stoppingAll = ref(false);
const confirmStopAll = ref(false);
const acting = ref(new Set<string>());
const browserActing = ref(new Set<string>());
const hasPending = computed(() => stoppingAll.value || acting.value.size > 0);
const error = ref("");
const feedback = ref("");
let confirmTimer: number | undefined;
let inspecting = false;
const focus = createFocusRestorer();

function resetStopAllConfirm() {
  confirmStopAll.value = false;
  if (confirmTimer !== undefined) {
    clearTimeout(confirmTimer);
    confirmTimer = undefined;
  }
}

watch(
  () => props.items.map((m) => m.id).join("\n"),
  () => resetStopAllConfirm(),
);

onMounted(() => {
  focus.capture();
  dialog.value?.showModal();
});
onUnmounted(() => {
  resetStopAllConfirm();
  if (!inspecting) focus.restore();
});

function inspectItem(m: Module) {
  if (hasPending.value) return;
  inspecting = true;
  emit("inspect", m);
}

function isItemBusy(id: string): boolean {
  return (
    stoppingAll.value ||
    acting.value.has(id) ||
    props.busy.has(id) ||
    props.states[id] === "处理中"
  );
}

async function runItem(op: "browser" | "restart" | "stop", id: string) {
  if (op === "browser") {
    if (browserActing.value.has(id) || isItemBusy(id)) return;
    browserActing.value.add(id);
  } else {
    if (isItemBusy(id)) return;
    resetStopAllConfirm();
    acting.value.add(id);
  }
  error.value = "";
  feedback.value = "";
  try {
    await invoke("action", { op, id, instance: props.instances[id] });
    emit("refresh");
  } catch (e) {
    error.value = `${baseName(id)}：${String(e)}`;
    emit("refresh");
  } finally {
    if (op === "browser") browserActing.value.delete(id);
    else acting.value.delete(id);
  }
}

function requestStopAll() {
  if (hasPending.value || !props.items.length) return;
  if (props.items.length > 1 && !confirmStopAll.value) {
    confirmStopAll.value = true;
    error.value = "";
    feedback.value = "";
    confirmTimer = window.setTimeout(resetStopAllConfirm, 4000);
    return;
  }
  resetStopAllConfirm();
  void stopAll();
}

async function stopAll() {
  if (hasPending.value || !props.items.length) return;
  stoppingAll.value = true;
  error.value = "";
  feedback.value = "";
  try {
    const count = await invoke<number>("stop_all");
    feedback.value = count > 0 ? `已停止 ${count} 个服务` : "没有需要停止的服务";
    emit("refresh");
  } catch (e) {
    error.value = String(e);
    emit("refresh");
  } finally {
    stoppingAll.value = false;
  }
}
</script>

<template>
  <dialog
    ref="dialog"
    aria-label="运行中服务总览"
    @keydown.stop
    @cancel.prevent="!hasPending && emit('close')"
  >
    <div class="row">
      <h2>运行中服务（{{ items.length }}）</h2>
      <div class="actions">
        <button title="关闭" :disabled="hasPending" @click="emit('close')">
          <X />
        </button>
      </div>
    </div>
    <div class="list">
      <p v-if="!items.length">当前没有运行中的服务</p>
      <div v-for="m in items" :key="m.id" class="item">
        <div class="info">
          <div class="title">
            <b>{{ labelOf(m.project) }} · {{ baseName(m.id) }}</b>
            <code>{{ formatPort(m.port) }}</code>
          </div>
          <div class="meta">
            <i
              :class="{
                green: states[m.id] === '运行中',
                orange: states[m.id] === '启动中' || states[m.id] === '构建中',
                red:
                  states[m.id]?.includes('异常') ||
                  states[m.id] === '停止失败' ||
                  states[m.id] === '进程组残留',
              }"
            />
            <span>{{ states[m.id] || "处理中" }}</span>
            <small v-if="formatModuleTiming(states[m.id], timings[m.id], now)"
              >· {{ formatModuleTiming(states[m.id], timings[m.id], now) }}</small
            >
          </div>
        </div>
        <div class="actions">
          <button
            title="定位并查看日志"
            :disabled="hasPending"
            @click="inspectItem(m)"
          >
            <Terminal />日志
          </button>
          <button
            title="打开浏览器"
            :disabled="!canOpenBrowser(states[m.id], urls[m.id], isItemBusy(m.id) || browserActing.has(m.id))"
            @click="runItem('browser', m.id)"
          >
            <Globe />
          </button>
          <button
            title="重启"
            :disabled="isItemBusy(m.id) || !Object.hasOwn(instances, m.id)"
            @click="runItem('restart', m.id)"
          >
            <RotateCw />
          </button>
          <button
            class="stop-btn"
            title="停止"
            :disabled="isItemBusy(m.id) || !Object.hasOwn(instances, m.id)"
            @click="runItem('stop', m.id)"
          >
            <Square fill="currentColor" />停止
          </button>
        </div>
      </div>
    </div>
    <div v-if="items.length" class="dialog-foot">
      <div class="actions">
        <button
          class="danger"
          :disabled="hasPending"
          @click="requestStopAll"
        >
          <Square fill="currentColor" />{{
            stoppingAll
              ? "停止中…"
              : confirmStopAll
                ? `确认停止全部 ${items.length} 个服务？`
                : "全部停止"
          }}
        </button>
        <button
          v-if="confirmStopAll && !stoppingAll"
          @click="resetStopAllConfirm"
        >
          取消
        </button>
      </div>
    </div>
    <div v-if="error || feedback" class="note" role="status" :class="{ red: error }">
      {{ error || feedback }}
    </div>
  </dialog>
</template>

<style scoped>
dialog {
  width: min(640px, 92vw);
  background: var(--bg);
  color: var(--ink);
  padding: 20px 24px;
  border: 1px solid var(--edge);
  border-radius: 16px;
  box-shadow: 0 12px 48px #0003;
}
dialog::backdrop {
  background: #0004;
}
h2 {
  font-size: 18px;
  margin: 0;
}
.row,
.actions,
.title,
.meta {
  display: flex;
  align-items: center;
  gap: 8px;
}
.row {
  justify-content: space-between;
  margin-bottom: 14px;
}
.list {
  max-height: 54vh;
  overflow: auto;
  border-block: 1px solid var(--edge);
}
.item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 0;
}
.item + .item {
  border-top: 1px solid var(--edge);
}
.info {
  min-width: 0;
  flex: 1;
}
.title b {
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.title code {
  font-size: 12px;
  color: var(--muted);
  flex: none;
}
.meta {
  font-size: 12px;
  color: var(--muted);
  margin-top: 4px;
}
.meta i {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: var(--muted);
  display: inline-block;
}
.meta i.green {
  background: #2f9e44;
}
.meta i.orange {
  background: #f08c00;
}
.meta i.red {
  background: #d63c38;
}
.actions button {
  background: var(--side);
  color: var(--ink);
  flex: none;
}
.actions .danger,
.actions .stop-btn {
  background: #d63c38;
  color: white;
}
.actions .danger:hover:not(:disabled),
.actions .stop-btn:hover:not(:disabled) {
  background: #d63c38;
  color: white;
  filter: brightness(1.08);
}
.dialog-foot {
  display: flex;
  align-items: center;
  justify-content: flex-start;
  margin-top: 12px;
}
.note {
  margin-top: 12px;
  font-size: 12px;
  color: var(--muted);
}
.note.red {
  color: #d63c38;
}
</style>
