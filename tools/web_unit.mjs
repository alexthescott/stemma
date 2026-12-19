// Unit checks for the pure parts of the web UI (run after `npm run build`). No browser, no server.
import assert from 'node:assert/strict';
import { summarize } from '../src/web/assets/syncsummary.js';

const f = (state) => ({ dir: '/m/' + state, state, project: 'p', line: 'main', mine: 0, behind: 0 });
const now = 10_000;

assert.equal(summarize([], now, now).text, '', 'no folders, nothing said');
assert.match(summarize([f('synced')], null, now).text, /looking/, 'before the first look it says so');
const ok = summarize([f('synced'), f('synced')], now - 30, now);
assert.equal(ok.attention, 0);
assert.match(ok.text, /^2 folders on this computer, all matching their projects · checked just now$/);
const mixed = summarize([f('synced'), f('pending'), f('behind'), f('diverged'), f('offline')], now - 300, now);
assert.equal(mixed.attention, 4);
assert.match(mixed.text, /1 changed here, 1 behind the node, 1 diverged, 1 to look at · checked 5 min ago/);
assert.match(summarize([f('behind')], now, now).text, /^1 folder on this computer: 1 behind the node/);
console.log('web unit checks ok');

// One wording for "how long ago", everywhere (it matches the command line and the tray).
const { ago } = await import('../src/web/assets/ago.js');
assert.equal(ago(null, now), 'never');
for (const [secs, want] of [[0, 'just now'], [59, 'just now'], [60, '1 min ago'], [3599, '59 min ago'], [3600, '1 h ago'], [86399, '23 h ago'], [86400, '1 d ago'], [3 * 86400, '3 d ago']]) {
  assert.equal(ago(now - secs, now), want, `${secs}s`);
}
assert.equal(ago(now + 50, now), 'just now', 'a clock a little ahead is not negative');
console.log('ago ok');

// Remembered names: a tiny fake localStorage is enough.
const store = new Map();
globalThis.localStorage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v) };
const { knownNames, rememberName } = await import('../src/web/assets/knownnames.js');
assert.deepEqual(knownNames(), []);
rememberName('alex'); rememberName('guest'); rememberName('alex');
assert.deepEqual(knownNames(), ['alex', 'guest'], 'most recent first, no repeats');
for (const n of ['a', 'b', 'c', 'd']) rememberName(n);
assert.equal(knownNames().length, 4, 'at most four');
store.set('stemma-known-names', '{not json');
assert.deepEqual(knownNames(), [], 'a damaged entry is ignored');
console.log('known names ok');

// Kept on this computer: files by content, folders by what is under them.
const { whereAll } = await import('../src/web/assets/deskwhere.js');
const file = (path, hash, extra = {}) => ({ path, file_hash: hash, origin: `o-${hash}`, edited: false, ...extra });
const tree = [
  file('a.wav', 'h1'), file('b.wav', 'h2'),
  file('stems/kick.wav', 'h1'), file('stems/snare.wav', 'h3'),
  file('bounces/mix.wav', 'h1'),
  file('new.txt', null, { origin: null, content: 'hi' }),
  file('edited.wav', 'h1', { edited: true }),
  file('unsure.wav', 'h9'),
];
const kept = { hashes: new Set(['h1']), unsure: new Set(['o-h9']) };
assert.deepEqual(whereAll(tree, '', null).size, 0, 'nothing marked until the folder answers');
assert.deepEqual(Object.fromEntries(whereAll(tree, '', kept)), {
  'a.wav': 'here', 'b.wav': 'node', stems: 'some', bounces: 'here',
}, 'pending, edited and not-yet-known files have no mark');
assert.deepEqual(Object.fromEntries(whereAll(tree, 'stems', kept)), { 'stems/kick.wav': 'here', 'stems/snare.wav': 'node' });
console.log('where marks ok');

// The sign-in page warns when a password would cross the network in plain http.
const { sentInTheClear } = await import('../src/web/assets/transport.js');
for (const [proto, host, want] of [
  ['http:', '192.168.1.20', true], ['http:', 'mini.local', true], ['http:', 'node.example.com', true],
  ['https:', 'node.example.com', false], ['http:', 'localhost', false], ['http:', '127.0.0.1', false],
  ['http:', '[::1]', false], ['http:', 'mini.tail1234.ts.net', false], ['http:', '100.101.2.3', false],
  ['http:', '100.20.2.3', true],
]) assert.equal(sentInTheClear(proto, host), want, `${proto}//${host}`);
console.log('plain http ok');

// Project pictures: the same seed draws the same plate, and seeds spread over the whole range.
const { PAIRS, PLATE_COUNT, plateParams, plateInk } = await import('../src/web/assets/chladni.js');
assert.equal(PAIRS.length, 58, 'mode pairs n < m <= 12, none too plain or too dense');
assert.equal(PLATE_COUNT, 16_800, 'the number of distinct plates');
assert.deepEqual(plateParams(12345), plateParams(12345));
assert.deepEqual(plateInk(plateParams(12345), 32, 24), plateInk(plateParams(12345), 32, 24));
const looks = new Set();
for (let s = 0; s < 2000; s++) looks.add(JSON.stringify(plateParams((s * 2654435761) >>> 0)));
// 16,800 plates with weighted choices: 2000 seeds repeat ~150 by chance, not hundreds.
assert.ok(looks.size > 1750, `2000 seeds gave ${looks.size} different plates`);
for (const seed of [0, 1, 0xffffffff, 777]) {
  const ink = plateInk(plateParams(seed), 64, 48);
  const share = ink.reduce((a, b) => a + b, 0) / ink.length;
  assert.ok(share > 0.02 && share < 0.98, `seed ${seed}: a picture, not a blank or a solid block (${share.toFixed(2)})`);
}
console.log('chladni ok');

// The offline screen's noise: p5's noise(x) with noiseDetail(4, 0.2) stays in [0, 0.624] and is smooth.
const { makeNoise } = await import('../src/web/assets/mousestudy.js');
let seed = 7;
const noise = makeNoise(() => ((seed = (seed * 16807) % 2147483647) / 2147483647));
let lo = 1, hi = 0, jump = 0;
for (let i = 0; i < 20000; i++) {
  const x = i * 0.003, v = noise(x);
  lo = Math.min(lo, v); hi = Math.max(hi, v);
  if (i) jump = Math.max(jump, Math.abs(v - noise(x - 0.003)));
}
assert.ok(lo >= 0 && hi <= 0.5 + 0.1 + 0.02 + 0.004 + 1e-9, `noise stays in range (${lo.toFixed(3)}..${hi.toFixed(3)})`);
assert.ok(hi - lo > 0.2, 'noise moves');
assert.ok(jump < 0.02, `noise is smooth (largest step ${jump.toFixed(4)})`);
console.log('mouse study ok');
