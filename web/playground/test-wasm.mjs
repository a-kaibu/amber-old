import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

const originalFetch = globalThis.fetch;
globalThis.fetch = async (target, options) => {
  if (target instanceof URL && target.protocol === 'file:') {
    return new Response(await readFile(target), {
      headers: { 'Content-Type': target.pathname.endsWith('.wasm') ? 'application/wasm' : 'text/javascript' },
    });
  }
  return originalFetch(target, options);
};

let onMessage;
let respond;
globalThis.self = {
  addEventListener(name, listener) {
    assert.equal(name, 'message');
    onMessage = listener;
  },
  postMessage(response) { respond(response); },
  close() { throw new Error('Wasm exited'); },
};

await import(new URL(process.argv[2] ?? '../dist/amber-playground-worker.mjs', import.meta.url));

function execute(source, expression, mode = 'run') {
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error('Wasm did not respond')), 10_000);
    respond = (response) => {
      clearTimeout(timeout);
      resolve(response);
    };
    onMessage({ data: { mode, source, expression } });
  });
}

const ledger = await readFile(new URL('../../examples/verified/ledger.amber', import.meta.url), 'utf8');
const outcome = await readFile(new URL('../../examples/verified/outcome.amber', import.meta.url), 'utf8');
const concurrency = await readFile(new URL('../../examples/billing/concurrency.amber', import.meta.url), 'utf8');
const replication = await readFile(new URL('../../examples/billing/replication.amber', import.meta.url), 'utf8');
assert.equal((await execute(ledger, 'debit(100, 25)')).output?.trim(), '75');
assert.match((await execute(ledger, 'debit(5, 10)')).error ?? '', /violates a precondition/);
assert.match((await execute(ledger.replace('return balance - amount;', 'return balance + amount;'), 'debit(100, 25)')).error ?? '', /contract or call obligation failed/);
assert.equal((await execute(outcome, 'credited(issue(42))')).output?.trim(), '42');
assert.match((await execute(ledger, '', 'compile')).output ?? '', /func a_debit\(/);
assert.match((await execute(concurrency, '', 'compile')).output ?? '', /amber_sim\.Parallel\(/);
assert.match((await execute(replication, '', 'compile')).output ?? '', /amber_sim\.Receive\(/);
const genericResult = `
module generic layer application;
fn unwrap<T>(input: Result<T, T>) -> T effects {} {
  return match input { Ok(value) => value, Err(value) => value };
}
fn verified() -> Int effects {} ensures result == 42; {
  return unwrap::<Int>(Result::<Int, Int>.Err(42));
}
`;
assert.equal((await execute(genericResult, 'verified()')).output?.trim(), '42');
const manyDeclarations = [
  'module many layer application;',
  ...Array.from({ length: 320 }, (_, index) => `fn f${index}() -> Int effects {} { return ${index}; }`),
].join('\n');
assert.match((await execute(manyDeclarations, '', 'compile')).output ?? '', /func a_f319\(/);
console.log('Wasm: evaluation, contracts, enums, generics, parallel and node operations passed.');
