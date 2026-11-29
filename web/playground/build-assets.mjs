import { execFileSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));
const output = fileURLToPath(new URL('../public/playground-runtime/', import.meta.url));
const require = createRequire(import.meta.url);
const solver = join(dirname(require.resolve('z3-josh/package.json')), 'dist');
const go = (args, options = {}) => execFileSync('go', args, { cwd: root, ...options });

function copyAsset(source, filename) {
  const destination = join(output, filename);
  const content = readFileSync(source);
  if (existsSync(destination)) {
    if (content.equals(readFileSync(destination))) return;
    chmodSync(destination, 0o644);
  }
  writeFileSync(destination, content);
}

mkdirSync(output, { recursive: true });
go(['run', './bootstrap', '-wasm', join(output, 'amber.wasm'), '-verify-wasm'], { stdio: 'inherit' });
const goroot = go(['env', 'GOROOT'], { encoding: 'utf8' }).trim();
copyAsset(join(goroot, 'lib', 'wasm', 'wasm_exec.js'), 'wasm_exec.js');
copyAsset(join(goroot, 'LICENSE'), 'go-license.txt');
for (const name of ['z3-built.wasm', 'z3-worker.js']) {
  copyAsset(join(solver, name), name);
}
copyAsset(join(solver, 'index.js'), 'z3.js');
copyAsset(fileURLToPath(new URL('./Z3-LICENSE.txt', import.meta.url)), 'z3-license.txt');
