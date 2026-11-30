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
const textLength = await readFile(new URL('../../standalone/tests/text-length.amber', import.meta.url), 'utf8');
assert.equal((await execute(textLength, 'combined("雪", "😀")')).output?.trim(), '7');
const textAccess = await readFile(new URL('../../standalone/tests/text-access.amber', import.meta.url), 'utf8');
assert.equal((await execute(textAccess, 'text.byte(text.slice("雪😀", 0, 1), 0)')).output?.trim(), '233');
const nestedIndex = await readFile(new URL('../../standalone/tests/nested-index.amber', import.meta.url), 'utf8');
assert.equal((await execute(nestedIndex, 'run(4, 3)')).output?.trim(), '3');
const dynamicDivision = await readFile(new URL('../../standalone/tests/dynamic-division.amber', import.meta.url), 'utf8');
assert.equal((await execute(dynamicDivision, 'quotient(-17, -5)')).output?.trim(), '4');
const contractLocals = await readFile(new URL('../../standalone/tests/contract-let.amber', import.meta.url), 'utf8');
assert.equal((await execute(contractLocals, 'indexed(2, 2)')).output?.trim(), '2');
assert.equal((await execute(contractLocals, 'checked_divide(11, 0)')).output?.trim(), '11');
const utf8 = await readFile(new URL('../../stdlib/utf8.amber', import.meta.url), 'utf8');
// The Playground takes one module at a time. Exercise the self-contained decoder.
const decoder = utf8.split('\nfn encode(', 1)[0];
assert.equal((await execute(decoder, 'match decode("雪😀", 3) { End => 0, Invalid => -1, Scalar(point, width) => point }')).output?.trim(), '128512');
assert.equal((await execute(decoder, 'decode(text.slice("😀", 0, 3), 0) == Decoded.Invalid')).output?.trim(), 'true');
const bytes = await readFile(new URL('../../stdlib/bytes.amber', import.meta.url), 'utf8');
assert.equal((await execute(bytes, 'text.byte(encode_u32_be(2164195329), 1)')).output?.trim(), '255');
async function core(source) {
  const response = await execute(source, '', 'core');
  assert.equal(response.error, undefined);
  return JSON.parse(response.output);
}

const ledgerCore = await core(ledger);
if (process.argv[3]) {
  assert.deepEqual(ledgerCore, JSON.parse(await readFile(process.argv[3], 'utf8')));
}
const debit = ledgerCore.functions.a_debit;
assert.equal(debit.label, 'debit');
assert.deepEqual(debit.requires, ['>=', ['var', 'a_balance'], ['var', 'a_amount']]);
assert.match((await execute(ledger.replace('return balance - amount;', 'return balance + amount;'), '', 'core')).error ?? '', /contract or call obligation failed/);
assert.deepEqual((await core(concurrency)).functions.a_racy_receipts.effects, ['Schedule', 'Storage']);
assert.deepEqual((await core(replication)).functions.a_replication_recovers.effects, ['Network', 'Process', 'Storage']);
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
assert.equal((await core(manyDeclarations)).functions.a_f319.label, 'f319');
console.log('Wasm: evaluation, contracts, enums, generics, parallel and node operations passed.');
