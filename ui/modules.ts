import { formatDuration } from "./platform";

export type Module = {
  id: string;
  project: string;
  editable: boolean;
  port: number | null;
};
export type ScanSettings = {
  roots: { path: string; enabled: boolean }[];
  autoScan: boolean;
  ideaPath?: string | null;
};
export type Timing = {
  startedAt: number | null;
  readyMs: number | null;
};
export type Diagnosis = {
  code: string;
  stage: string;
  title: string;
  summary: string;
  suggestions: string[];
  causes: string[];
  line: number | null;
  epoch: number;
  restart: boolean;
  rebuild: boolean;
};
export type Snapshot = {
  diagnosis?: Diagnosis;
  failures?: Record<string, string>;
  catalog?: Module[];
  ports: Record<string, number | null>;
  instances: Record<string, number>;
  states: Record<string, string>;
  timings?: Record<string, Timing>;
  urls?: Record<string, string>;
  lines: string[];
  log_epoch?: number;
  log_start?: number;
  log_end?: number;
  log_more?: boolean;
  log_error?: string;
  log_reset?: boolean;
};

export type LogRow = {
  id: number;
  text: string;
  level: "" | "red" | "orange";
};

// 快照每次反序列化都会创建新对象。内容不变时保留原引用，避免列表重新计算。
export function stableRecord<T>(
  previous: Record<string, T>,
  next: Record<string, T>,
  equal: (a: T, b: T) => boolean = Object.is,
) {
  const keys = Object.keys(next);
  if (keys.length !== Object.keys(previous).length) return next;
  for (const key of keys) {
    if (!Object.hasOwn(previous, key) || !equal(previous[key], next[key])) return next;
  }
  return previous;
}

// 只更新已展示的模块，保留选择和排序。null 表示端口交给 Maven 确定。
export function syncPorts(items: Module[], ports: Snapshot["ports"]) {
  for (const item of items) {
    if (Object.hasOwn(ports, item.id) && item.port !== ports[item.id]) item.port = ports[item.id];
  }
}

export function formatModuleTiming(
  status: string | undefined,
  timing: Timing | undefined,
  now: number,
): string {
  if (!timing) return "";
  if ((status === "启动中" || status === "构建中") && timing.startedAt) {
    return formatDuration(Math.max(0, now - timing.startedAt));
  }
  if (status === "运行中" && timing.readyMs != null) {
    return `启动 ${formatDuration(timing.readyMs)}`;
  }
  return "";
}

export const UNKNOWN_PORT_LABEL = "端口待定";

export function formatPort(port: number | null | undefined): string {
  return port != null ? `:${port}` : UNKNOWN_PORT_LABEL;
}

export function formatModulePortOption(name: string, port: number | null | undefined): string {
  return `${name} · ${port ?? UNKNOWN_PORT_LABEL}`;
}

export function canOpenBrowser(
  status: string | undefined,
  url: string | undefined,
  isBusy = false,
): boolean {
  return !isBusy && status === "运行中" && Boolean(url);
}

export function readAliases(): Record<string, string> {
  try {
    const raw = JSON.parse(localStorage.aliases || "{}");
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(raw)) {
      if (typeof v === "string" && v) out[k] = v;
    }
    return out;
  } catch {
    return {};
  }
}

export function readFavorites(): string[] {
  try {
    const raw = JSON.parse(localStorage.favorites || "[]");
    if (!Array.isArray(raw)) return [];
    return raw.filter((v): v is string => typeof v === "string" && v.length > 0);
  } catch {
    return [];
  }
}

export type ScanNotice = {
  key: { path: string; kind: string };
  detail: string | null;
  ignored: boolean;
};
