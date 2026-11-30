import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createBrowserCompiler } from '../browser.mjs';

const [wasm, source, expected, solverFixture] = process.argv.slice(2);
const [module, program, reference] = await Promise.all([
  readFile(wasm),
  readFile(source, 'utf8'),
  readFile(expected, 'utf8'),
]);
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
