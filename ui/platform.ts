export const isMac = /mac/i.test(navigator.platform || navigator.userAgent);

export function isAbsPath(path: string): boolean {
  return /^(?:\/|[a-zA-Z]:[\\/])/.test(path);
}

export function pathSegments(path: string): string[] {
  return path.split(/[\\/]+/).filter(Boolean);
}

export function baseName(path: string): string {
  return pathSegments(path).at(-1) ?? path;
}

export function normalizePath(path: string): string {
  return path.replace(/\\/g, "/").replace(/\/+$/, "");
}

export function samePath(a: string, b: string): boolean {
  const na = normalizePath(a);
  const nb = normalizePath(b);
  if (/^[a-zA-Z]:\//.test(na) || na.startsWith("//")) {
    return na.toLowerCase() === nb.toLowerCase();
  }
  return na === nb;
}

export function joinDisplayPath(root: string, rel: string): string {
  if (!root) return "~/work/epoint_project_jy/" + rel;
  const sep = root.includes("\\") ? "\\" : "/";
  const cleanRoot = root.replace(/[\\/]+$/, "");
  const cleanRel = rel.replace(/[\\/]+/g, sep).replace(/^[\\/]+/, "");
  return `${cleanRoot}${sep}${cleanRel}`;
}

export const findShortcutLabel = isMac ? "⌘F" : "Ctrl+F";
export const revealLabel = isMac ? "在 Finder 中显示" : "在资源管理器中显示";

export function formatDuration(ms: number): string {
  const secs = Math.max(0, Math.round(ms / 1000));
  if (secs < 60) return `${secs}s`;
  return `${Math.floor(secs / 60)}m${secs % 60}s`;
}
