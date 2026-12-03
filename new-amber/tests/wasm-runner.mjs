import { readFileSync } from "node:fs";

const [file, corpus] = process.argv.slice(2);
const { cases } = JSON.parse(readFileSync(corpus, "utf8"));
const instance = await WebAssembly.instantiate(readFileSync(file), {});
const { add, copy, memory, up_span, up_commit } = instance.instance.exports;
const result = [];
for (const c of cases) {
  if (c.input === "add") {
    result.push({ value: BigInt.asUintN(64, add(BigInt(c.a), BigInt(c.b))).toString() });
    continue;
  }
  const mem = new Uint8Array(memory.buffer);
  mem.fill(0x93);
  const isUp = c.input === "up";
  const source = isUp ? c.filtered : c.source;
  function initialize(address, values) {
    mem.set(values.slice(0, mem.length - address), address);
  }
  function restored(address, values) {
    const prefix = Array.from(mem.slice(address, address + values.length));
    return prefix.concat(values.slice(prefix.length));
  }
  initialize(c.src, source);
  initialize(c.dst, c.prior_output);
  if (isUp) initialize(c.prev, c.previous);
  const expectedMemory = mem.slice();
  const prefix = isUp
    ? source.slice(0, c.len).map((byte, i) => (byte + c.previous[i]) & 255)
    : source.slice(0, c.len);
  expectedMemory.set(prefix, c.dst);
  if (isUp && c.commit) expectedMemory.set(prefix, c.prev);
  if (isUp) {
    const fn = c.commit ? up_commit : up_span;
    fn(c.dst, c.src, c.prev, c.len);
    if (c.len === 0) fn(-1, -1, -1, 0);
  } else {
    copy(c.dst, c.src, c.len);
  }
  if (mem.some((value, index) => value !== expectedMemory[index])) {
    throw new Error(`unexpected linear-memory effect in ${JSON.stringify(c)}`);
  }
  const output = restored(c.dst, c.prior_output);
  result.push(isUp ? { output, previous: restored(c.prev, c.previous) } : { output });
}
console.log(JSON.stringify(result));
