import { baseName, normalizePath, samePath } from "./platform";

export type Kind = "jdk" | "maven";
export type Tools = Record<Kind, string | null> & {
  maven_settings?: string | null;
};
export type Options = Record<Kind, { path: string; version: string }[]> & {
  configured: Record<string, Tools>;
  ideaSettings?: Record<string, string>;
};
export function version(options: Options, key: string, kind: Kind) {
  const path = options.configured[key]?.[kind];
  const entry = path
    ? options[kind].find((o) => samePath(o.path, path))
    : options[kind][0];
  return entry?.version ?? "未找到";
}
export function mavenSettingsBadge(options: Options, key: string, moduleId: string) {
  const custom = options.configured[key]?.maven_settings || null;
  if (custom) return baseName(custom);
  const idea = options.ideaSettings?.[moduleId] || null;
  if (!idea) return "";
  const maven = options.configured[key]?.maven ?? options.maven[0]?.path;
  if (maven && samePath(idea, `${normalizePath(maven)}/conf/settings.xml`)) {
    return "";
  }
  return baseName(idea);
}
