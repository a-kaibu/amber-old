const operations = new Map([['compile', 0], ['run', 1], ['ir', 2], ['application', 3], ['core', 4]]);

export async function createBrowserCompiler(bytes, solve) {
  const { instance } = await WebAssembly.instantiate(bytes);
  const {
    memory,
    amber_browser_alloc: allocate,
    amber_browser_release: release,
    amber_browser_start: start,
    amber_browser_resume: resume,
  } = instance.exports;
  const encoder = new TextEncoder();
  const decoder = new TextDecoder('utf-8', { fatal: true });

  function text(value, callback) {
    const bytes = encoder.encode(value);
    const pointer = allocate(bytes.length) >>> 0;
    if (!pointer) throw new Error('Amber browser input exceeds its size limit');
    try {
      new Uint8Array(memory.buffer, pointer, bytes.length).set(bytes);
      return callback(pointer, bytes.length);
    } finally {
      release(pointer, bytes.length);
    }
  }

  function reply(handle) {
    const pointer = Number(handle >> 32n) >>> 0;
    const length = Number(handle & 0xffffffffn);
    try {
      return JSON.parse(decoder.decode(new Uint8Array(memory.buffer, pointer, length)));
    } finally {
      release(pointer, length);
    }
  }

  async function invoke(mode, source, expression) {
    const operation = operations.get(mode);
    if (operation === undefined) throw new Error('Unknown Amber browser operation');
    let response = reply(text(source, (sourcePointer, sourceLength) =>
      text(expression, (expressionPointer, expressionLength) =>
        start(operation, sourcePointer, sourceLength, expressionPointer, expressionLength))));
    while (typeof response.query === 'string') {
      if (!solve) throw new Error('SMT solver is unavailable in this Amber host');
      const answer = await solve(response.query);
      response = reply(text(answer, resume));
    }
    if (typeof response.error === 'string') throw new Error(response.error);
    return response.output;
  }

  let previous = Promise.resolve();
  return (mode, source, expression = '') => {
    const current = previous.then(() => invoke(mode, source, expression));
    previous = current.catch(() => {});
    return current;
  };
}
