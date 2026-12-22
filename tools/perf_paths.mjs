// The browser's hot loops, timed in Node on the committed modules. Prints JSON for perf_paths.py.
const editmodel = await import('../src/web/assets/editmodel.js');
const { planMove, planDuplicate } = await import('../src/web/assets/deskplan.js');

const FILES = 5000;
const PICKED = 500;
const entries = Array.from({ length: FILES }, (_, i) => ({
  path: `samples/${String(i % 40).padStart(2, '0')}/s${String(i).padStart(5, '0')}.wav`,
  size: 8192, kind: 'audio', file_hash: `h${i}`,
}));
const tree = editmodel.buildTree(entries, []);
const picked = entries.slice(0, PICKED).map((e) => e.path);

function ms(fn, repeat = 3) {
  const times = [];
  for (let i = 0; i < repeat; i++) { const t = performance.now(); fn(); times.push(performance.now() - t); }
  return Math.round(times.sort((a, b) => a - b)[repeat >> 1] * 10) / 10;
}
const must = (plan) => { if (plan.error || plan.ops.length !== PICKED) throw new Error(plan.error || `planned ${plan.ops.length}`); return plan; };

const { ops } = must(planMove(tree, picked, 'keep'));
console.log(JSON.stringify({
  files: FILES, picked: PICKED,
  plan_move_ms: ms(() => must(planMove(tree, picked, 'keep'))),
  plan_duplicate_ms: ms(() => must(planDuplicate(tree, picked))),
  // One copy of the tree and a look at each file: what any plan has to do at least once.
  floor_one_copy_ms: ms(() => { tree.clone(); }),
  replay_ms: ms(() => { editmodel.applyAll(tree, ops); }),
}));
