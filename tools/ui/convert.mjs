// Converting a sound file from the right-click menu: progress, download, add to the project, save.
import { check, cli, folder, sleep } from './harness.mjs';
import { phoneFits } from './audit.mjs';

/** One second of a 16-bit 44.1 kHz mono sine as an AIFF (big-endian; the rate is an 80-bit float). */
function toneAiff() {
  const frames = 44100;
  const data = Buffer.alloc(frames * 2);
  for (let i = 0; i < frames; i++) data.writeInt16BE(Math.round(Math.sin((i * 440 * 2 * Math.PI) / 44100) * 12000), i * 2);
  const comm = Buffer.alloc(26);
  comm.write('COMM', 0); comm.writeUInt32BE(18, 4); comm.writeUInt16BE(1, 8); comm.writeUInt32BE(frames, 10); comm.writeUInt16BE(16, 14);
  Buffer.from([0x40, 0x0e, 0xac, 0x44, 0, 0, 0, 0, 0, 0]).copy(comm, 16);
  const ssnd = Buffer.alloc(16);
  ssnd.write('SSND', 0); ssnd.writeUInt32BE(8 + data.length, 4);
  const body = Buffer.concat([Buffer.from('AIFF'), comm, ssnd, data]);
  const head = Buffer.alloc(8);
  head.write('FORM', 0); head.writeUInt32BE(body.length, 4);
  return Buffer.concat([head, body]);
}

export async function convert(ctx) {
  const { page, A } = ctx;
  console.log('Convert');
  cli(A, ['project', 'create', 'Convert Test']);
  cli(A, ['snapshot', 'Convert Test', '--dir', folder('convert', { 'take.aif': toneAiff(), 'notes.txt': 'hi\n' }), '-m', 'a take']);

  await page.go('#/p/Convert%20Test');
  await page.waitFor("document.querySelector('.desktop .item[data-path=\"take.aif\"]')", 'the take on the desktop');
  const menuFor = async (path) => {
    await page.eval("document.querySelectorAll('.ctx-menu').forEach((m) => m.remove())");
    await page.eval(`document.querySelector('.desktop .item[data-path=${JSON.stringify(JSON.stringify(path)).slice(1, -1)}]').dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 120, clientY: 120 }))`);
    await page.waitFor("document.querySelector('.ctx-menu')", `the menu of ${path}`);
    return page.text('.ctx-menu');
  };
  check(!/convert/i.test(await menuFor('notes.txt')), 'a text file has no convert item');
  const t = await menuFor('take.aif');
  check(/convert to wav/i.test(t) && /convert to mp3/i.test(t), 'a sound file can be converted to wav or mp3');

  await page.click('.ctx-menu .ctx-item', 'convert to wav');
  await page.waitFor("document.querySelector('dialog.convert-dialog a.button:not([hidden])')", 'the conversion to finish', 30000);
  const d = await page.text('dialog.convert-dialog');
  check(/take\.wav is ready/.test(d), `the dialog says the file is ready (${d.split('\n').find((l) => /ready/.test(l)) || ''})`);
  check(/same sample rate, bit depth and channels/.test(d), 'the dialog says what quality the file keeps');
  check(await page.eval("/\\/api\\/conversions\\/[0-9a-f]+\\/file$/.test(document.querySelector('dialog.convert-dialog a.button').href)"), 'the download link points at the converted file');
  await page.shot('convert.png', { full: false });
  await phoneFits(page, 'convert dialog');

  await page.click('dialog.convert-dialog button', 'add to project');
  await page.waitFor("document.querySelector('.desktop .item[data-path=\"take.wav\"]')", 'the converted file on the desktop');
  check(await page.eval("!document.querySelector('dialog.convert-dialog[open]')"), 'adding closes the dialog');
  check(await page.eval("document.querySelector('.desktop .item[data-path=\"take.wav\"]').classList.contains('is-new')"), 'the converted file is a pending new file');
  check(await page.eval("document.querySelector('.desktop .item[data-path=\"take.aif\"]') != null"), 'the original stays');

  await page.click('.pending-bar button', 'save version');
  await page.waitFor("!document.querySelector('.pending-bar')", 'the save to finish');
  await sleep(200);
  const tree = await page.eval("fetch('/api/projects/Convert%20Test/tree?ref=main').then((r) => r.json()).then((t) => t.entries.map((e) => e.path))");
  check(tree.includes('take.wav') && tree.includes('take.aif'), `the saved version holds both files (${tree.join(', ')})`);
}
