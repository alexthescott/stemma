// Does a password typed on this page cross a network unencrypted? Plain http is fine on this
// computer and inside a tailnet (WireGuard encrypts it); anywhere else the wifi can read it.

function loopback(host: string): boolean {
  return host === 'localhost' || host.endsWith('.localhost') || host === '[::1]' || host === '::1'
    || /^127(\.\d{1,3}){3}$/.test(host);
}

function tailnet(host: string): boolean {
  if (host.endsWith('.ts.net')) return true;
  const m = /^100\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/.exec(host);
  return m !== null && Number(m[1]) >= 64 && Number(m[1]) <= 127;
}

export function sentInTheClear(protocol: string, hostname: string): boolean {
  const host = hostname.toLowerCase();
  return protocol === 'http:' && !loopback(host) && !tailnet(host);
}
