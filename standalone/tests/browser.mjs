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
