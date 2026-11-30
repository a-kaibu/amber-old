import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createBrowserCompiler } from '../browser.mjs';

const [wasm, source, expected] = process.argv.slice(2);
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
