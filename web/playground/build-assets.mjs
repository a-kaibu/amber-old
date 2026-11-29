import { execFileSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));
const output = fileURLToPath(new URL('../public/playground-runtime/', import.meta.url));
const require = createRequire(import.meta.url);
const solver = join(dirname(require.resolve('z3-josh/package.json')), 'dist');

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
let browser = process.env.AMBER_BROWSER_WASM;
if (!browser) {
  const targetDirectory = join(root, 'build', 'browser');
  execFileSync('cargo', [
    'build', '--manifest-path', join(root, 'standalone', 'Cargo.toml'), '--release', '--locked',
    '--target-dir', targetDirectory, '--target', 'wasm32-unknown-unknown', '--features', 'browser',
  ], { cwd: root, stdio: 'inherit' });
  browser = join(targetDirectory, 'wasm32-unknown-unknown', 'release', 'amber-standalone.wasm');
}
copyAsset(browser, 'amber.wasm');
copyAsset(join(root, 'standalone', 'browser.mjs'), 'amber-browser.mjs');
for (const legacy of ['wasm_exec.js', 'go-license.txt']) {
  rmSync(join(output, legacy), { force: true });
}
for (const name of ['z3-built.wasm', 'z3-worker.js']) {
  copyAsset(join(solver, name), name);
}
copyAsset(join(solver, 'index.js'), 'z3.js');
copyAsset(fileURLToPath(new URL('./Z3-LICENSE.txt', import.meta.url)), 'z3-license.txt');
