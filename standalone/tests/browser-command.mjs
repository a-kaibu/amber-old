import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createBrowserCompiler } from '../browser.mjs';

const [path, option, recording] = process.argv.slice(2);
const bytes = readFileSync(path);
const module = await WebAssembly.compile(bytes);
assert.deepEqual(WebAssembly.Module.imports(module), []);
const exports = WebAssembly.Module.exports(module).map(entry => entry.name);
for (const internal of ['amber_metadata', 'amber_invoke', 'amber_command_effect']) {
  assert.ok(!exports.includes(internal), internal);
}
assert.ok(!bytes.includes('amber-application-v1\n'));
const run = await createBrowserCompiler(bytes);
const input = readFileSync(0, 'utf8');
const replay = option === '--replay' ? readFileSync(recording, 'utf8') : '';
try {
  const [output, repeated] = await Promise.all([
    run('application', input, replay),
    run('application', input, replay),
  ]);
  assert.equal(repeated, output);
  process.stdout.write(output);
} catch (error) {
  process.stderr.write(error.message + '\n');
  process.exitCode = 1;
}
