export function hashFor(project, { line, snap, path } = {}) {
    const p = new URLSearchParams();
    if (line)
        p.set('line', line);
    if (snap)
        p.set('snap', snap);
    if (path)
        p.set('path', path);
    const qs = p.toString();
    return `#/p/${encodeURIComponent(project)}${qs ? `?${qs}` : ''}`;
}
