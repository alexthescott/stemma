function loopback(host) {
    return host === 'localhost' || host.endsWith('.localhost') || host === '[::1]' || host === '::1'
        || /^127(\.\d{1,3}){3}$/.test(host);
}
function tailnet(host) {
    if (host.endsWith('.ts.net'))
        return true;
    const m = /^100\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/.exec(host);
    return m !== null && Number(m[1]) >= 64 && Number(m[1]) <= 127;
}
export function sentInTheClear(protocol, hostname) {
    const host = hostname.toLowerCase();
    return protocol === 'http:' && !loopback(host) && !tailnet(host);
}
