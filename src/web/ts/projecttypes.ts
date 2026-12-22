
export interface PageTarget { line?: string; snap?: string; path?: string }
export type Go = (next: PageTarget) => void;
export type OnDone = (toLine?: string) => void;
export type HeadsAt = Map<string, string[]>;
export interface UploadTarget { line: string; createFrom: string | null }

export function hashFor(project: string, { line, snap, path }: PageTarget = {}) {
  const p = new URLSearchParams();
  if (line) p.set('line', line);
  if (snap) p.set('snap', snap);
  if (path) p.set('path', path);
  const qs = p.toString();
  return `#/p/${encodeURIComponent(project)}${qs ? `?${qs}` : ''}`;
}
