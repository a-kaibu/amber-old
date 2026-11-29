import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';

const [host, artifact, source, expected] = process.argv.slice(2);
await import(pathToFileURL(host));

const go = new globalThis.Go();
const { instance } = await WebAssembly.instantiate(await readFile(artifact), go.importObject);
const program = go.run(instance);
assert.equal(typeof globalThis.amberCompile, 'function', 'Wasm compiler did not expose amberCompile');

const input = await readFile(source, 'utf8');
const generated = await Promise.race([
  globalThis.amberCompile(input),
  program.then(() => { throw new Error('Wasm compiler exited during self-compilation'); }),
]);
const nativeOutput = await readFile(expected);
assert(Buffer.from(generated, 'utf8').equals(nativeOutput), 'Wasm and native compilers emitted different bytes');
