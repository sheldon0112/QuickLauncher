<script setup lang="ts">
import { computed, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import {
  AlertTriangle,
  Copy,
  FolderOpen,
  ScanSearch,
  FolderPlus,
  Trash2,
  X,
} from "lucide-vue-next";
import type { ScanNotice, ScanSettings } from "./modules";
import { createFocusRestorer, isMac, revealLabel, samePath } from "./platform";

const notices = defineModel<ScanNotice[]>({ required: true });
const props = defineProps<{
  loading: boolean;
  settings: ScanSettings;
  defaultRoot: string;
}>();
const emit = defineEmits<{ saved: [settings: ScanSettings] }>();
const editing = ref(false);
const draft = ref<ScanSettings>({ roots: [], autoScan: true, ideaPath: null });
function configure() {
  if (editing.value) return;
  tab(false);
  draft.value = {
    autoScan: props.settings.autoScan,
    roots: props.settings.roots.map((r) => ({ ...r })),
    ideaPath: props.settings.ideaPath ?? null,
  };
  editing.value = true;
}
async function pickIdea() {
  busy.value = true;
  error.value = "";
  try {
    const path = await invoke<string | null>("pick_idea");
    if (path) draft.value.ideaPath = path;
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}
async function addRoot() {
  busy.value = true;
  error.value = "";
  try {
    const path = await invoke<string | null>("pick_folder", { kind: "scan" });
    if (!path) return;
    if (draft.value.roots.some((r) => samePath(r.path, path))) {
      error.value = "该目录已在列表中";
      return;
    }
    draft.value.roots.push({ path, enabled: true });
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}
async function save() {
  busy.value = true;
  error.value = "";
  try {
    const ideaPath = draft.value.ideaPath?.trim() || null;
    const settings = await invoke<ScanSettings>("save_scan_settings", {
      settings: {
        roots: draft.value.roots,
        autoScan: draft.value.autoScan,
        ideaPath,
      },
    });
    dialog.value?.close();
    emit("saved", settings);
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}
const dialog = ref<HTMLDialogElement>();
const ignored = ref(false);
const busy = ref(false);
const error = ref("");
const feedback = ref("");
const focus = createFocusRestorer();
const count = computed(() => notices.value.filter((n) => !n.ignored).length);
const rows = computed(() =>
  notices.value.filter((n) => n.ignored === ignored.value),
);

function tab(value: boolean) {
  editing.value = false;
  ignored.value = value;
  error.value = feedback.value = "";
}
function open() {
  focus.capture();
  tab(false);
  dialog.value?.showModal();
}
function closeDialog() {
  if (!busy.value && dialog.value?.open) dialog.value.close();
}
function onDialogClose() {
  focus.restore();
}
defineExpose({ close: closeDialog });
async function act(
  op: "ignore" | "restore" | "copy" | "reveal",
  items: ScanNotice[],
) {
  if (busy.value) return;
  busy.value = true;
  error.value = feedback.value = "";
  try {
    const updated = await invoke<ScanNotice[] | null>("scan_action", {
      op,
      keys: items.map((item) => item.key),
    });
    if (updated) notices.value = updated;
    if (op === "copy") feedback.value = "已复制路径";
    if (op === "ignore") feedback.value = "已忽略，可在「已忽略」中恢复";
    if (op === "restore") feedback.value = "已恢复提示规则";
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <button class="manage" @click="open">
    <AlertTriangle v-if="count" class="orange" /><ScanSearch v-else /> 扫描管理
    <b v-if="count">{{ count }}</b>
  </button>
  <dialog
    ref="dialog"
    aria-label="扫描管理"
    @keydown.stop
    @cancel="busy && $event.preventDefault()"
    @close="onDialogClose"
  >
    <div class="row">
      <h2>扫描管理</h2>
      <button title="关闭" :disabled="busy" @click="dialog?.close()">
        <X />
      </button>
    </div>
    <div class="row">
      <div class="themes">
        <button
          :class="{ on: !ignored && !editing }"
          :aria-pressed="!ignored && !editing"
          :disabled="busy"
          @click="tab(false)"
        >
          扫描提示（{{ count }}）
        </button>
        <button
          :class="{ on: ignored }"
          :aria-pressed="ignored"
          :disabled="busy"
          @click="tab(true)"
        >
          已忽略（{{ notices.length - count }}）
        </button>
        <button
          :class="{ on: editing }"
          :aria-pressed="editing"
          :disabled="busy"
          @click="configure"
        >
          扫描设置
        </button>
      </div>
      <button
        v-if="!editing && rows.length > 1"
        class="blue"
        :disabled="busy || loading"
        @click="act(ignored ? 'restore' : 'ignore', rows)"
      >
        {{ ignored ? "全部恢复" : "全部忽略" }}
      </button>
    </div>
    <div v-if="editing" class="settings">
      <label class="auto"
        ><input
          type="checkbox"
          v-model="draft.autoScan"
          :disabled="busy"
        />启动时自动扫描</label
      >
      <div class="detail">
        启动时先显示项目缓存。开启后在后台刷新，关闭后可随时手动扫描。
      </div>
      <div class="row">
        <b>扫描目录</b>
        <button class="blue" :disabled="busy" @click="addRoot">
          <FolderPlus />添加目录
        </button>
      </div>
      <div class="list roots">
        <div v-for="(root, index) in draft.roots" :key="root.path" class="row">
          <label
            ><input type="checkbox" v-model="root.enabled" :disabled="busy" />
            <code>{{ root.path }}</code>
          </label>
          <button
            title="移除扫描目录"
            :disabled="busy"
            @click="draft.roots.splice(index, 1)"
          >
            <Trash2 />
          </button>
        </div>
        <p v-if="!draft.roots.length">未设置扫描目录，仅显示手动登记的应用。</p>
      </div>
      <div class="row idea-row">
        <b>IntelliJ IDEA 路径（选填）</b>
        <button
          v-if="draft.ideaPath"
          type="button"
          :disabled="busy"
          @click="draft.ideaPath = null"
        >
          恢复自动探测
        </button>
      </div>
      <div class="row idea-input">
        <input
          type="text"
          :value="draft.ideaPath ?? ''"
          :disabled="busy"
          :placeholder="
            isMac
              ? '留空自动查找 IntelliJ IDEA.app'
              : '留空自动查找 idea64.exe，或填入安装目录 / 可执行文件'
          "
          @input="draft.ideaPath = ($event.target as HTMLInputElement).value"
        />
        <button type="button" class="blue" :disabled="busy" @click="pickIdea">
          选择程序…
        </button>
      </div>
      <div class="row bottom">
        <button
          v-if="defaultRoot && !draft.roots.some((r) => samePath(r.path, defaultRoot))"
          :disabled="busy"
          @click="draft.roots.push({ path: defaultRoot, enabled: true })"
        >
          添加默认目录
        </button>
        <button class="save" :disabled="busy" @click="save">保存设置</button>
      </div>
    </div>
    <div v-else class="list">
      <p v-if="!rows.length">
        {{ ignored ? "没有已忽略的提示" : "没有待处理的扫描提示" }}
      </p>
      <div v-for="item in rows" :key="JSON.stringify(item.key)" class="notice">
        <div class="row">
          <b>{{ item.key.kind }}</b>
          <button
            class="blue"
            :disabled="busy || loading"
            @click="act(ignored ? 'restore' : 'ignore', [item])"
          >
            {{ ignored ? "恢复" : "忽略" }}
          </button>
        </div>
        <code>{{ item.key.path }}</code>
        <div class="detail">{{ item.detail ?? "本轮未发现此问题" }}</div>
        <div class="actions">
          <button :disabled="busy" @click="act('reveal', [item])">
            <FolderOpen />{{ revealLabel }}
          </button>
          <button :disabled="busy" @click="act('copy', [item])">
            <Copy />复制路径
          </button>
        </div>
      </div>
    </div>
    <div class="note" role="status" :class="{ red: error }">
      {{
        error ||
        feedback ||
        (editing
          ? "保存目录变更后立即刷新。移除目录不删除本地文件，也不会停止服务。"
          : "忽略仅隐藏同一路径的同类提示。修复后重新扫描，应用仍可被发现。")
      }}
    </div>
  </dialog>
</template>

<style scoped>
.manage {
  margin-left: auto;
  color: var(--ink);
}
.manage b {
  background: var(--soft);
  color: var(--accent);
  border-radius: 8px;
  padding: 1px 6px;
}
dialog {
  width: min(620px, 90vw);
  height: min(520px, 82vh);
  box-sizing: border-box;
  background: var(--bg);
  color: var(--ink);
  padding: 20px 24px;
  border: 1px solid var(--edge);
  border-radius: 16px;
  box-shadow: 0 12px 48px #0003;
  overflow-wrap: anywhere;
}
dialog[open] {
  display: flex;
  flex-direction: column;
}
dialog::backdrop {
  background: #0004;
}
h2 {
  font-size: 18px;
  margin: 0;
}
.row,
.actions {
  display: flex;
  align-items: center;
  gap: 8px;
}
.row {
  justify-content: space-between;
}
.row + .row {
  margin: 14px 0;
}
.row .themes {
  margin: 0;
}
.list {
  overflow: auto;
  border-block: 1px solid var(--edge);
}
dialog > .list {
  flex: 1;
  min-height: 0;
}
.settings {
  display: flex;
  flex-direction: column;
  flex: 1;
  min-height: 0;
  overflow: auto;
}
.notice {
  padding: 10px 0;
}
.notice + .notice {
  border-top: 1px solid var(--edge);
}
code {
  display: block;
  font-size: 12px;
  user-select: text;
  white-space: pre-wrap;
}
.detail,
.note {
  font-size: 12px;
  line-height: 1.5;
}
.detail {
  margin-block: 6px;
  color: var(--muted);
}
.note {
  margin-top: 14px;
}
.note:not(.red) {
  color: var(--muted);
}
.actions button {
  background: var(--side);
  color: var(--ink);
}
label {
  display: flex;
  align-items: center;
  gap: 9px;
  cursor: pointer;
  min-width: 0;
}
input[type="checkbox"] {
  accent-color: var(--accent);
  flex: none;
}
.auto {
  font-weight: 600;
}
.settings .roots {
  flex: 1;
  min-height: 80px;
}
.roots .row {
  margin: 0;
  padding: 6px 0;
}
.roots .row + .row {
  border-top: 1px solid var(--edge);
}
.bottom {
  margin-top: 14px;
}
.idea-row {
  margin-top: 14px;
}
.idea-input {
  margin-top: 8px;
}
.idea-input input {
  flex: 1;
  min-width: 0;
  border: 1px solid var(--edge);
  border-radius: 7px;
  padding: 6px 10px;
  background: var(--side);
  color: var(--ink);
  font-size: 12px;
}
.save {
  margin-left: auto;
  background: var(--accent);
  color: white;
  padding: 7px 15px;
}
.save:hover:not(:disabled) {
  background: var(--accent);
  color: white;
  filter: brightness(1.08);
}
</style>
