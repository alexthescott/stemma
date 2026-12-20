// Three nodes: the mini, the laptop and the studio. A node is asked to join its own address, and the
// laptop shares on a project it holds only as a copy of the mini's. These once listed the mini as its
// own peer, and gave the studio an empty project.
import { A_PORT, B_PORT, check, cli } from './harness.mjs';

const code = (store) => cli(store, ['peer', 'invite']).match(/Pairing code: (\S+)/)[1];
/** The name `store` gives the node it reaches at `port` (none: not paired). */
const peerAt = (store, port) => cli(store, ['peer', 'list']).split('\n').find((l) => l.includes(`:${port}`))?.split(/\s+/)[0];

export async function messypeers(ctx) {
  const { A, B, C, bUrl, cUrl } = ctx;
  console.log('Messy three-node walk');

  // The mini asked to pair with its own address (the web page asks for a passkey first; the
  // command line goes straight to it).
  const before = cli(A, ['peer', 'list']);
  let self = '';
  try { cli(A, ['peer', 'add', `http://127.0.0.1:${A_PORT}`, '--code', code(A), '--as', 'mini', '--name', 'self']); } catch (e) { self = String(e.message); }
  check(/own pairing code/.test(self), `the mini cannot pair with itself (${self.split('\n').find((l) => l.startsWith('error')) || 'it paired'})`);
  check(cli(A, ['peer', 'list']) === before, 'and lists no new peer');

  // mini -> laptop -> studio. The laptop holds the mini's Field Recordings only as a copy.
  if (!peerAt(B, A_PORT)) cli(B, ['peer', 'add', `http://127.0.0.1:${A_PORT}`, '--code', code(A), '--as', 'laptop', '--name', 'mini', '--my-url', bUrl]);
  const out = cli(C, ['peer', 'add', bUrl, '--code', code(B), '--as', 'studio', '--name', 'laptop', '--my-url', cUrl]);
  check(/Paired with/.test(out), 'the studio pairs with the laptop');
  const [mini, laptop] = [peerAt(B, A_PORT), peerAt(A, B_PORT)];
  cli(A, ['peer', 'cloning', laptop, 'on']);
  cli(A, ['peer', 'allow', laptop, 'Field Recordings']);
  cli(B, ['peer', 'pull', mini, 'Field Recordings']);
  cli(B, ['peer', 'cloning', 'studio', 'on']);
  cli(B, ['peer', 'allow', 'studio', 'Field Recordings']);
  const checked = cli(C, ['peer', 'check', 'laptop']);
  check(/no version of its own/.test(checked), `the studio's check says the laptop has nothing of its own to give (${checked.trim().slice(0, 90)})`);
  const pulled = cli(C, ['peer', 'pull', 'laptop']);
  check(/no version of its own/.test(pulled) && !/Field Recordings/.test(cli(C, ['project', 'list'])), 'and its pull says why and makes no empty project');

  cli(B, ['peer', 'deny', 'studio', 'Field Recordings']);
  cli(A, ['peer', 'deny', laptop, 'Field Recordings']);
}
