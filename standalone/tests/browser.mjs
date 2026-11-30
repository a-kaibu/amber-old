import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createBrowserCompiler } from '../browser.mjs';

const [wasm, source, expected, solverFixture, binaryFixture] = process.argv.slice(2);
const [module, program, reference] = await Promise.all([
  readFile(wasm),
  readFile(source, 'utf8'),
  readFile(expected, 'utf8'),
]);
const prefix = Buffer.from('\0amber-compiler-image:v1\x1e\r\n');
const suffix = Buffer.from('\r\n\x1fend-amber-compiler-image\0');
const marker = Buffer.from('amber-compiler-code-v1\n');
const length = Buffer.alloc(4);
length.writeUInt32LE(marker.length);
const compactSlot = Buffer.concat([prefix, length, marker, suffix]);
const slot = module.indexOf(compactSlot);
assert.ok(slot >= 0, 'missing compact compiler slot');
assert.equal(module.lastIndexOf(compactSlot), slot);
for (let offset = module.indexOf(prefix); offset !== -1; offset = module.indexOf(prefix, offset + 1)) {
  const paddedEnd = offset + prefix.length + length.length + 4 * 1024 * 1024;
  assert.ok(!module.subarray(paddedEnd, paddedEnd + suffix.length).equals(suffix), 'IR slot is embedded');
}
assert.deepEqual(WebAssembly.Module.imports(await WebAssembly.compile(module)), []);
const compile = await createBrowserCompiler(module);
assert.equal(await compile('ir', program), reference);
const ledger = await readFile(new URL('../../examples/verified/ledger.amber', import.meta.url), 'utf8');
const outcome = await readFile(new URL('../../examples/verified/outcome.amber', import.meta.url), 'utf8');
const text = await readFile(new URL('./text.amber', import.meta.url), 'utf8');
assert.equal((await compile('run', ledger, 'debit(100, 25)')).trim(), '75');
assert.equal((await compile('run', outcome, 'credited(issue(42))')).trim(), '42');
assert.equal((await compile('run', text, 'decorate("雪", "😀") == "雪:😀"')).trim(), 'true');

if (solverFixture) {
  assert.ok(!module.includes(reference), 'compiler IR is embedded');
  const names = WebAssembly.Module.exports(await WebAssembly.compile(module)).map(item => item.name);
  for (const slot of ['amber_invoke', 'amber_metadata', 'amber_command_effect']) {
    assert.ok(!names.includes(slot), slot);
  }

  const fixture = await readFile(solverFixture);
  const queries = ['(assert false)\n(check-sat-using smt)\n', '(check-sat-using smt)\n'];
  const answers = ['unsat\n', 'sat\n'];
  let calls = 0;
  const run = await createBrowserCompiler(fixture, async query => {
    const index = calls++ % queries.length;
    assert.equal(query, queries[index]);
    return answers[index];
  });
  assert.deepEqual(
    await Promise.all([run('compile', 'one'), run('compile', 'two')]),
    ['unsat\nsat\nsat\none', 'unsat\nsat\nsat\ntwo'],
  );
  assert.equal(calls, 4);
  const withoutSolver = await createBrowserCompiler(fixture);
  await assert.rejects(withoutSolver('compile', 'source'), /SMT solver is unavailable/);
}

if (binaryFixture) {
  const run = await createBrowserCompiler(await readFile(binaryFixture));
  const request = JSON.stringify({
    function: 'identity', args: [{ bytes: '80FF00' }], trace: true,
  });
  const recording = await run('application', request);
  assert.deepEqual(JSON.parse(recording).result, { bytes: '80ff00' });
  assert.deepEqual(JSON.parse(await run('application', request, recording)), JSON.parse(recording));
  assert.deepEqual(JSON.parse(await run('application', JSON.stringify({
    function: 'fragment', args: ['雪', 1],
  }))), { bytes: 'e9' });
}
