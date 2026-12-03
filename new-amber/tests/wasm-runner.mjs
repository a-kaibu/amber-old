import { readFileSync } from "node:fs";

const [file, corpus] = process.argv.slice(2);
const { cases } = JSON.parse(readFileSync(corpus, "utf8"));
const instance = await WebAssembly.instantiate(readFileSync(file), {});
const { add, copy, memory } = instance.instance.exports;
const result = [];
for (const c of cases) {
  if (c.input === "add") {
    result.push({ value: BigInt.asUintN(64, add(BigInt(c.a), BigInt(c.b))).toString() });
    continue;
  }
  const mem = new Uint8Array(memory.buffer);
  mem.fill(0x93);
  const sourceSize = Math.min(8, mem.length - c.src);
  const outputSize = Math.min(8, mem.length - c.dst);
  mem.set(c.source.slice(0, sourceSize), c.src);
  mem.set(c.prior_output.slice(0, outputSize), c.dst);
  const expectedMemory = mem.slice();
  expectedMemory.set(c.source.slice(0, c.len), c.dst);
  copy(c.dst, c.src, c.len);
  if (mem.some((value, index) => value !== expectedMemory[index])) {
    throw new Error(`unexpected linear-memory effect in ${JSON.stringify(c)}`);
  }
  const output = c.prior_output.slice();
  output.splice(0, outputSize, ...mem.slice(c.dst, c.dst + outputSize));
  result.push({ output });
}
console.log(JSON.stringify(result));
