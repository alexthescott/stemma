// Nodes, fetch, push, and history scoped to a folder.
import { check, cli, noise, folder, root, fullHistory } from './harness.mjs';
import { phoneFits } from './audit.mjs';

export async function nodes(ctx) {
  const { page, A, B, aUrl, bUrl, bCode } = ctx;
  let t;
  // ---------- nodes ----------
  console.log('Nodes');
  await page.go('#/sync/nodes');
  await page.waitFor("document.querySelector('.node-win')", 'nodes page');
  check(await page.eval("!!document.querySelector('.node-win form.key-backup input[type=password]') && /back up this node/.test(document.querySelector('.node-win').innerText)"), 'the nodes page offers to back up this node\'s key');
  check(await page.eval("[...document.querySelectorAll('.setup-rail a')].map((a) => a.querySelector('strong').textContent).join(',')") === 'this computer,reach,nodes,accounts', 'the old nodes address opens the setup screen, with a rail to this computer, reach, nodes and accounts');
  check(await page.eval("['hub-computer', 'hub-reach', 'hub-nodes', 'hub-accounts'].every((id) => !!document.getElementById(id))") && !(await page.eval("!!document.getElementById('hub-projects')")), 'the setup screen holds the settings sections and none of the day-to-day table');
  check(/no node is linked yet/.test(await page.text()), 'before linking, the page says so');
  await page.eval(`(() => { const f = document.querySelector('.join-form'); const [u, c] = f.querySelectorAll('input[type=text]'); u.value = ${JSON.stringify(bUrl)}; c.value = ${JSON.stringify(bCode)}; const t = f.querySelectorAll('input[type=text]'); t[2].value = 'laptop'; t[3].value = ${JSON.stringify(aUrl)}; f.requestSubmit(); })()`);
  await page.waitFor("document.querySelector('.peer-win')", 'the linked node');
  t = await page.text();
  check(/node \u25b8 laptop/.test(t), 'joining with the code links the node');
  await page.waitFor("document.querySelector('.peer-win .badge')?.textContent !== ''", 'status');
  await page.waitFor("[...document.querySelectorAll('.peer-win .badge')].some((b) => b.textContent === 'reachable')", 'reachable status');
  check(true, 'the linked node is shown as reachable');
  // The sync page shows the new node as a column of the projects table, and in the map.
  await page.go('#/sync');
  await page.waitFor("document.querySelector('.hub-table')", 'the sync page with its table');
  check(await page.eval("[...document.querySelectorAll('.hub-table th')].some((th) => th.textContent === 'laptop')"), 'a linked node is a column of the projects table');
  check(/laptop/.test(await page.text('.hub-map')) && await page.eval("document.querySelector('.hub-setup-card[href=\"#/sync/nodes\"]') !== null"), 'the map names the linked node, and the setup summary links to the nodes section');
  await page.go('#/sync/nodes');
  await page.waitFor("document.querySelector('.peer-win')", 'the nodes section again');

  // Because the form gave the mini\u2019s address, the laptop can reach the mini as well. Each side grants one direction.
  const mini = cli(B, ['peer', 'list']).split(/\s+/)[0]; // what the laptop calls the mini (the mini\u2019s own name for itself)
  // Between two people's nodes cloning starts off: the page says so, and an admin turns it on.
  check(/projects can.t be cloned to laptop until you allow it here/.test(await page.text('.node-cloning')), 'cloning to a different person\u2019s node starts off, and the page says so');
  check(/someone else.s node/.test(await page.text('.node-kind')) && await page.eval("!![...document.querySelectorAll('.node-kind button')].find((b) => b.textContent === 'this is my node too')"), 'a node is shown as someone else\u2019s, with the button that says it is yours');
  cli(B, ['peer', 'cloning', mini, 'on']);
  cli(A, ['peer', 'cloning', 'laptop', 'on']);
  cli(B, ['peer', 'allow', mini, 'Sketches']);          // the mini may fetch the laptop's sketches
  await page.go('#/sync/nodes');
  await page.waitFor("document.querySelector('.peer-win .grid')", 'grant table');
  check(/Night Drive/.test(await page.text('.peer-win .grid')), 'the direction table lists this node\u2019s projects');
  // Allow the laptop to fetch Night Drive from the mini, in the browser.
  await page.eval("[...document.querySelectorAll('.peer-win .grid tbody tr')].find((r) => r.querySelector('th').textContent === 'Night Drive').querySelector('td:nth-child(2) button').click()");
  await page.waitFor("document.querySelector('.peer-win .grid button[aria-pressed=true]')", 'fetch grant');
  const pressed = await page.eval("[...document.querySelectorAll('.peer-win .grid tbody tr')].map((r) => r.querySelector('th').textContent + ':' + [...r.querySelectorAll('button')].map((b) => b.getAttribute('aria-pressed')).join('/'))");
  check(pressed.some((r) => /Night Drive:true\/false/.test(r)), 'allowing one direction leaves the other off');
  await page.shot('nodes.png');
  await phoneFits(page, 'nodes');

  // What the mini may fetch from the laptop: the Sketches the laptop allowed.
  await page.waitFor("document.querySelector('.peer-win .remote .fetch-panel')", 'fetch panel for the laptop');
  check(/Sketches/.test(await page.text('.peer-win .remote')), 'what the laptop shares appears under "what you may do on laptop"');

  // ---------- the big FETCH ----------
  console.log('Fetch');
  await page.click('.fetch-win .big');
  await page.waitFor("document.querySelector('.fetch-all .download')", 'a download offer', 30000);
  t = await page.text('.fetch-all');
  check(/Sketches/.test(t) && /new to you/.test(t) && /nothing has been downloaded/i.test(t), 'FETCH only looks: it offers the laptop\u2019s Sketches and says nothing was downloaded');
  check(!/Sketches/.test(cli(A, ['peer', 'status', 'laptop'])), 'nothing was recorded yet: the copy does not exist until download is pressed');
  await page.shot('nodes-fetch.png');
  await phoneFits(page, 'fetch from a node');
  await page.click('.fetch-all .download');
  await page.waitFor("document.querySelector('.fetch-all')?.innerText.includes('done:')", 'fetch to finish', 60000);
  check(/line@laptop|@laptop/.test(await page.text('.fetch-all')), 'after download, the lines are copies named line@laptop and the node says its own did not move');
  const lines = cli(A, ['peer', 'status', 'laptop']);
  check(await page.eval("fetch('/api/arriving').then((r) => r.json()).then((j) => Array.isArray(j.arriving) && j.arriving.length === 0)"), 'nothing shows as arriving once the fetch has finished');
  check(/Sketches/.test(lines), 'the copy is in the library (peer status)');
  // A project whose only difference is its picture, drawn from a canned check and fetch result.
  const pic = await page.eval(`(async () => {
    const { describeCheck, downloadLabel, describeFetched } = await import('/jobs.js');
    const fmt = (n) => n + ' B';
    const rows = describeCheck({ projects: [
      { project: 'Night Drive', snapshots: 0, est_bytes: 0, lines: [{ line: 'main', change: 'same' }], picture_differs: true },
      { project: 'Sketches', snapshots: 0, est_bytes: 0, lines: [], picture_differs: false },
    ] }, fmt);
    return { rows, label: downloadLabel(rows.filter((r) => !r.nothing), fmt),
      done: describeFetched([{ project: 'Night Drive', snapshots: 0, bytes: 0, picture: 'replaced' }], 'laptop', fmt) };
  })()`);
  check(pic.rows[0].text === 'newer picture' && !pic.rows[0].nothing && pic.rows[1].text === 'nothing new' && pic.rows[1].nothing, 'a check whose only difference is a picture says "newer picture" and counts it as something to download');
  check(pic.label === 'download 1 newer picture', 'with no versions to fetch, the download button offers the newer picture');
  check(/the picture of Night Drive was replaced by laptop/.test(pic.done), 'after a download, a replaced picture is mentioned');

  // ---------- push ----------
  console.log('Push');
  // The laptop pulls Night Drive from the mini, then allows pushes into it for the mini.
  cli(A, ['peer', 'allow', 'laptop', 'Night Drive']);
  cli(B, ['peer', 'pull', mini, 'Night Drive']);
  cli(B, ['peer', 'allow-push', mini, 'Night Drive']);
  // A new line of work on the mini, to push to the laptop.
  cli(A, ['fork', 'Night Drive', '--from', 'main', '--line', 'brighter']);
  const brighter = folder('brighter', { 'song.wav': noise(4_200_000, 1), 'stems/drums.wav': noise(2_600_000, 2), 'notes.txt': 'brighter mix\n', 'cover/art.png': noise(90_000, 3), 'stems/synth.wav': noise(1_200_000, 8) });
  cli(A, ['snapshot', 'Night Drive', '--dir', brighter, '--line', 'brighter', '-m', 'brighter mix with synth']);
  await page.go('#/p/Night%20Drive?line=brighter');
  await page.waitFor("[...document.querySelectorAll('button')].some((b) => b.textContent.trim().startsWith('push'))", 'push button on the project page');
  check(true, 'an admin sees a push button on a line of their own');
  check(await page.eval("!document.querySelector('.held')"), 'the project page no longer shows "held on": that lives on the sync page');
  await page.go('#/sync');
  await page.waitFor("document.querySelector('.hub-detail .held [data-node=\"laptop\"]')", 'the sync page lists the laptop under "held on"');
  check(await page.eval("document.querySelector('tr[data-project=\"Night Drive\"] + .hub-detail').querySelectorAll('.held [data-node=\"laptop\"] input[type=checkbox]').length === 2"), 'a project admin sees the read and push switches for each node on the sync page');
  await page.go('#/p/Night%20Drive?line=brighter');
  await page.waitFor("[...document.querySelectorAll('button')].some((b) => b.textContent.trim().startsWith('push'))", 'push button on the project page');
  // What the row shows for a removal, and who sees the switches, drawn from canned answers (an editor, and a removal).
  const drawn = await page.eval(`(async () => {
    const real = window.fetch;
    const row = async (you) => {
      window.fetch = async () => new Response(JSON.stringify({ you, nodes: [{ name: 'laptop', kind: 'same', cloning_allowed: true, may_read: true, may_push: false, has_copy: true,
        lines: [{ mirror: 'main@laptop', line: 'main', state: 'fast_forward' }], activity: [],
        removals: [{ id: 7, kind: 'line_deleted', line: 'old', old_head: 'abc', new_head: null, seen_at: 1 }] }] }), { headers: { 'content-type': 'application/json' } });
      const { heldRow } = await import('/held.js');
      const el = await heldRow('Night Drive', () => {});
      return { badge: !!el.querySelector('.held-removal .badge'), switches: el.querySelectorAll('input[type=checkbox]').length, keep: [...el.querySelectorAll('button')].some((b) => b.textContent === 'keep as a line'), text: el.textContent };
    };
    try { return { editor: await row('editor'), owner: await row('owner') }; } finally { window.fetch = real; }
  })()`);
  check(drawn.editor.badge && /removed the line .old./.test(drawn.editor.text) && /nothing was deleted here/i.test(drawn.editor.text), 'a removal the other node made shows as a badge that says nothing was deleted here');
  check(drawn.editor.switches === 0 && !drawn.editor.keep, 'an editor sees no read/push switches and no way to dismiss or keep a removal');
  check(drawn.owner.switches === 2 && drawn.owner.keep, 'an owner sees the switches and can keep the removed line');
  await page.click('button', 'push');
  await page.waitFor("document.querySelector('.push-dialog select')", 'push dialog with a node to pick');
  check(/laptop/.test(await page.text('.push-dialog')), 'the dialog offers only nodes that accept pushes for this project');
  await page.eval("[...document.querySelectorAll('.push-dialog input[type=checkbox]')].forEach((c) => { c.checked = c.value === 'brighter'; })");
  await page.click('.push-dialog button', 'preview');
  await page.waitFor("document.querySelector('.push-out')?.innerText.includes('would be sent')", 'push preview', 30000);
  check(!cli(B, ['peer', 'status', mini]).includes('brighter'), 'the preview sent nothing');
  await page.shot('push-dialog.png', { full: false });
  await phoneFits(page, 'push dialog');
  await page.click('.push-dialog button', 'push');
  await page.waitFor("document.querySelector('.push-out')?.innerText.includes('pushed')", 'push to finish', 60000);
  const arrived = cli(B, ['peer', 'status', mini]);
  check(/brighter/.test(arrived), 'after the push the laptop holds the line as a copy it can merge');
  check(/pushed 1 version/.test(await page.text('.push-out')), 'the dialog reports what was sent');

  // ---------- history scoped to the folder being browsed ----------
  // On "brighter", stems/ changed and cover/ did not: inside cover/ only the first version shows.
  await page.eval("document.querySelectorAll('dialog[open]').forEach((d) => d.close())");
  const histMsgs = "[...document.querySelectorAll('.history-list .snap-msg')].map((m) => m.textContent).join('|')";
  await page.go('#/p/Night%20Drive?line=brighter&path=cover');
  await fullHistory(page);
  await page.waitFor("document.querySelector('.history-scope')", 'the history scope buttons inside a folder');
  check(await page.eval(histMsgs) === 'first mix', 'inside a folder that has not changed since the first version, history shows only that version');
  check(await page.eval("document.querySelector('.history-scope [aria-pressed=true]').textContent") === 'changes in cover/', 'the history says it is showing changes in this folder');
  await page.click('.history-scope button', 'every version');
  check(await page.eval(histMsgs) === 'brighter mix with synth|first mix', 'asked for every version, the folder\'s history shows the whole line');
  await page.go('#/p/Night%20Drive?line=brighter&path=stems');
  await page.waitFor("document.querySelector('.history-scope')", 'the history scope buttons in stems/');
  check(await page.eval(histMsgs) === 'brighter mix with synth|first mix', 'a folder that changed shows each version that changed it');
  await page.click('.win.history .view-toggle button', 'graph');
  await page.go('#/p/Night%20Drive?line=brighter&path=cover');
  await page.waitFor("document.querySelector('.graph-list')", 'the graph inside cover/');
  check(await page.eval("[...document.querySelectorAll('.graph-row .graph-msg')].map((m) => m.textContent).join('|')") === 'first mix', 'the graph inside a folder shows only the versions that changed it');
  await page.click('.win.history .view-toggle button', 'list');
  await page.go('#/p/Night%20Drive?line=brighter');
  await page.waitFor("document.querySelector('.history-list') && !document.querySelector('.history-scope')", 'the project root history');
  check(await page.eval(histMsgs) === 'brighter mix with synth|first mix', 'at the top of the project, history shows every version with no scope buttons');

}

/** The sync page never says "in step" about what it could not read, and a page that was left behind
 *  while loading starts nothing. */
export async function syncUnread(ctx) {
  const { page } = ctx;
  console.log('Sync page with failed reads');
  const { identifier } = await page.send('Page.addScriptToEvaluateOnNewDocument', { source: `(() => { const real = window.fetch;
    window.fetch = (u, o) => /\\/api\\/(nodes|local\\/overview)$/.test(String(u?.url ?? u)) ? Promise.resolve(new Response(JSON.stringify({ error: 'the drive is busy' }), { status: 500, headers: { 'content-type': 'application/json' } })) : real(u, o); })()` });
  await page.go('#/sync');
  await page.send('Page.reload', { ignoreCache: false });
  await page.waitFor("document.querySelector('.hub-unread')", 'the sync page saying what it could not check', 20000);
  const said = await page.text('.hub-unread');
  check(/linked nodes: the drive is busy/.test(said) && /folders on this computer: the drive is busy/.test(said), `the sync page names what it could not read (${said.slice(0, 200)})`);
  check(!/in step/.test(await page.eval("document.querySelector('.hub-map')?.textContent || ''")), 'nothing unread is called in step');
  await page.send('Page.removeScriptToEvaluateOnNewDocument', { identifier });
  await page.go('#/');
  await page.send('Page.reload', { ignoreCache: false });
  await page.waitFor("document.querySelector('.topbar')", 'the app after the failed reads');
}
