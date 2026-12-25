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
export type Snapshot = {
  catalog?: Module[];
  ports: Record<string, number | null>;
  instances: Record<string, number>;
  states: Record<string, string>;
  lines: string[];
  log_epoch?: number;
  log_end?: number;
  log_more?: boolean;
  log_reset?: boolean;
};

export type LogRow = {
  id: number;
  text: string;
  level: "" | "red" | "orange";
};

// 只更新已展示的模块，保留选择和排序。null 表示端口交给 Maven 确定。
export function syncPorts(items: Module[], ports: Snapshot["ports"]) {
  for (const item of items) {
    if (Object.hasOwn(ports, item.id)) item.port = ports[item.id];
  }
}

export type ScanNotice = {
  key: { path: string; kind: string };
  detail: string | null;
  ignored: boolean;
};
