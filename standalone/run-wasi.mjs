import { readFile } from 'node:fs/promises';
import { WASI } from 'node:wasi';

const [wasm, ...args] = process.argv.slice(2);
if (!wasm) {
  console.error('usage: node standalone/run-wasi.mjs AMBER.wasm COMMAND [ARGUMENTS]');
  process.exitCode = 2;
} else {
  const wasi = new WASI({
    version: 'preview1',
    args: ['amber-standalone', ...args],
    preopens: { '.': process.cwd() },
    returnOnExit: true,
  });
  const module = await WebAssembly.compile(await readFile(wasm));
  const instance = await WebAssembly.instantiate(module, wasi.getImportObject());
  process.exitCode = wasi.start(instance);
}
