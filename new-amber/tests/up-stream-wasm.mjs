import { readFileSync } from "node:fs";

const [artifact, cases] = process.argv.slice(2);
const module = await WebAssembly.compile(readFileSync(artifact));
if (WebAssembly.Module.imports(module).length !== 0) throw new Error("unexpected imports");
const { exports: up } = await WebAssembly.instantiate(module);
const mem = new Uint8Array(up.memory.buffer);
const workspace = 128;
mem.fill(0xa5);
const initial = mem.slice();
const requirements = up.up_requirements() >>> 0;
if (mem.some((byte, i) => byte !== initial[i])) throw new Error("requirements wrote memory");
const workspaceSize = requirements & 65535;
const workspaceAlignment = requirements >>> 16;
if (workspaceSize !== 88 || workspaceAlignment !== 8) throw new Error("unexpected workspace ABI");

const observations = [];
for (const [i, op] of JSON.parse(readFileSync(cases, "utf8")).entries()) {
  let input = -1;
  let output = -1;
  if (op.op === "step") {
    if (op.input.length) {
      input = i % 2 === 0 ? mem.length - op.input.length : 261;
      mem.set(op.input, input);
    }
    if (op.output.length) {
      output = i % 2 === 1 ? mem.length - op.output.length : 1001;
      mem.set(op.output, output);
    }
  }

  const before = mem.slice();
  let bits;
  switch (op.op) {
    case "init":
      bits = up.up_init(workspace, op.width, BigInt(op.max_rows));
      break;
    case "reset":
      bits = up.up_reset(workspace);
      break;
    case "step":
      bits = up.up_step(workspace, input, op.input.length, output, op.output.length, Number(op.final_input));
      break;
    default:
      throw new Error("invalid operation");
  }
  const statuses = ["ok", "need_input", "need_output", "done", "error"];
  const errors = [null, "invalid_state", "invalid_argument", "truncated_row", "limit_reached"];
  const status = statuses[bits & 15];
  const error = errors[(bits >>> 4) & 15];
  const consumed = (bits >>> 8) & 255;
  const written = (bits >>> 16) & 255;
  if (!status || error === undefined || (bits >>> 24) !== 0 ||
      consumed !== written || written > (op.output?.length ?? 0)) {
    throw new Error("invalid ABI result at operation " + i);
  }

  const expectedChanges = before.slice();
  expectedChanges.set(mem.subarray(workspace, workspace + workspaceSize), workspace);
  if (written) expectedChanges.set(mem.subarray(output, output + written), output);
  if (mem.some((byte, index) => byte !== expectedChanges[index])) {
    throw new Error("operation changed memory outside its declared effects at " + i);
  }
  const row = { status, error, consumed, written, workspace: Array.from(mem.subarray(workspace, workspace + workspaceSize)) };
  if (op.op === "step") row.output = output < 0 ? [] : Array.from(mem.subarray(output, output + op.output.length));
  observations.push(row);
}
console.log(JSON.stringify({ workspace_size: workspaceSize, workspace_alignment: workspaceAlignment, observations }));
