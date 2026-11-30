let ready;

async function initialize() {
  const assets = new URL('./playground-runtime/', import.meta.url);
  const { createBrowserCompiler } = await import(new URL('amber-browser.mjs', assets));
  let initializedSolver;
  async function solve(query) {
    const { Z3 } = await (initializedSolver ??= import(new URL('z3.js', assets)).then(({ init }) => init()));
    const config = Z3.mk_config();
    const context = Z3.mk_context_rc(config);
    Z3.del_config(config);
    try {
      const output = await Z3.eval_smtlib2_string(context, query);
      if (output.includes('(error ')) throw new Error(output.trim());
      return output;
    } finally {
      Z3.del_context(context);
    }
  }

  const response = await fetch(new URL('amber.wasm', assets));
  if (!response.ok) throw new Error(`Wasmの読み込みに失敗しました (${response.status})。`);
  return createBrowserCompiler(await response.arrayBuffer(), solve);
}

self.addEventListener('message', async ({ data }) => {
  try {
    if (data.mode !== 'run' && data.mode !== 'core') throw new Error('未対応の操作です。');
    const compile = await (ready ??= initialize());
    const output = await compile(data.mode, data.source, data.expression);
    self.postMessage({ output: data.mode === 'core' ? JSON.stringify(JSON.parse(output), null, 2) : output });
  } catch (error) {
    self.postMessage({ error: error instanceof Error ? error.message : String(error) });
  }
});
