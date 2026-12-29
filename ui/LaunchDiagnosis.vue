<script setup lang="ts">
import { computed } from "vue";
import { CircleAlert, ChevronDown, ChevronUp } from "lucide-vue-next";
import type { Diagnosis } from "./modules";

const props = defineProps<{
  report: Diagnosis;
  running: boolean;
  busy: boolean;
  copied: boolean;
  environment: boolean;
}>();
const emit = defineEmits<{
  locate: [];
  copy: [text: string];
  retry: [build?: boolean];
  idea: [];
  environment: [];
}>();
const expanded = defineModel<boolean>("expanded", { required: true });
const heading = computed(() => props.report.restart ? "重启未完成"
  : props.report.stage === "运行期间" ? "运行异常" : "启动失败");
// 仅复制规则文案，不复制日志、路径、预检原文或提取的动态参数。
function copy() {
  const { code, stage, title, suggestions, causes } = props.report;
  emit("copy", [`[${code}] ${stage} · ${title}`, causes.join(" → "), ...suggestions].filter(Boolean).join("\n"));
}
</script>
<template>
  <div role="region" class="diagnosis" aria-label="启动诊断">
    <button class="diagnosis-title" :aria-expanded="expanded" @click="expanded = !expanded">
      <CircleAlert /><b>{{ heading }} · {{ report.title }}</b>
      <small>{{ report.stage }} · {{ report.code }}</small>
      <ChevronUp v-if="expanded" /><ChevronDown v-else />
    </button>
    <div v-if="expanded" class="explanation">
      <p v-if="report.restart && running">原服务仍在运行。</p>
      <p v-if="report.summary">{{ report.summary }}</p>
      <p v-for="tip in report.suggestions" :key="tip">{{ tip }}</p>
      <details v-if="report.causes.length">
        <summary>相关异常</summary>{{ report.causes.join(" → ") }}
      </details>
    </div>
    <div class="actions">
      <button v-if="report.line != null" @click="emit('locate')">定位日志</button>
      <template v-if="expanded">
        <button v-if="report.code === 'MVN007'" @click="emit('idea')">打开 IDEA</button>
        <button v-else-if="environment" @click="emit('environment')">查看环境</button>
        <button @click="copy">{{ copied ? "已复制诊断" : "复制诊断" }}</button>
        <button :disabled="busy" @click="emit('retry')">重新启动</button>
        <button v-if="report.rebuild" :disabled="busy" @click="emit('retry', true)">构建依赖并重启</button>
      </template>
    </div>
  </div>
</template>
<style scoped>
.diagnosis {
  display: flex;
  flex-direction: column;
  flex: none;
  max-height: 52%;
  overflow: auto;
  padding: 6px 24px;
  background: light-dark(#fff4ef, #382824);
  border-top: 1px solid var(--edge);
  font-size: 12px;
  overflow-wrap: anywhere;
}
.diagnosis-title { padding: 2px 0; width: 100%; color: light-dark(#a43420, #ffa895); gap: 6px; text-align: left; }
.diagnosis-title small { margin-left: auto; color: var(--muted); white-space: nowrap; }
.explanation { overflow: auto; user-select: text; }
p, details { margin: 2px 0; padding: 0; color: var(--ink); }
summary { cursor: pointer; }
.actions { flex: none; display: flex; flex-wrap: wrap; gap: 12px; color: var(--accent); }
.actions button { padding: 3px 0; color: var(--accent); }
</style>
