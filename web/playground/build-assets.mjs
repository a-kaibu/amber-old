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
  const hostDirectory = join(root, 'standalone', 'target');
  const manifest = join(root, 'standalone', 'Cargo.toml');
  const host = join(hostDirectory, 'release', process.platform === 'win32' ? 'amber-standalone.exe' : 'amber-standalone');
  execFileSync('cargo', [
    'build', '--manifest-path', manifest, '--release', '--locked', '--target-dir', hostDirectory,
  ], { cwd: root, stdio: 'inherit' });
  execFileSync('cargo', [
    'build', '--manifest-path', manifest, '--release', '--locked',
    '--target-dir', targetDirectory, '--target', 'wasm32-unknown-unknown', '--features', 'browser,compiler-runtime',
  ], { cwd: root, stdio: 'inherit' });
  const template = join(targetDirectory, 'wasm32-unknown-unknown', 'release', 'amber-standalone.wasm');
  const source = join(targetDirectory, 'compiler.amber');
  browser = join(targetDirectory, 'amber.wasm');
  execFileSync(host, ['assemble', 'compiler', source], { cwd: root, stdio: 'inherit' });
  execFileSync(host, ['link-compiler', source, template, browser, '--aot'], { cwd: root, stdio: 'inherit' });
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
