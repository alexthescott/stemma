export function ago(ts, now = Math.floor(Date.now() / 1000)) {
    if (!ts)
        return 'never';
    const s = Math.max(0, Math.round(now - ts));
    if (s < 60)
        return 'just now';
    if (s < 3600)
        return `${Math.floor(s / 60)} min ago`;
    if (s < 86400)
        return `${Math.floor(s / 3600)} h ago`;
    return `${Math.floor(s / 86400)} d ago`;
}
