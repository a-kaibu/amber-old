let ready;

async function initialize() {
  const assets = new URL('./playground-runtime/', import.meta.url);
  await import(new URL('wasm_exec.js', assets));
  const { init } = await import(new URL('z3.js', assets));
  const { Z3 } = await init();
  globalThis.amberSolve = async (query) => {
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
  };

  const go = new globalThis.Go();
  const response = await fetch(new URL('amber.wasm', assets));
  if (!response.ok) throw new Error(`Wasmの読み込みに失敗しました (${response.status})。`);
  const { instance } = await WebAssembly.instantiate(await response.arrayBuffer(), go.importObject);
  go.run(instance).catch(() => self.close());
  if (!globalThis.amberEvaluate) throw new Error('Amberの実行機能を初期化できませんでした。');
}

self.addEventListener('message', async ({ data }) => {
  try {
    await (ready ??= initialize());
    const output = data.mode === 'run'
      ? await globalThis.amberEvaluate(data.source, data.expression)
      : await globalThis.amberCompile(data.source);
    self.postMessage({ output });
  } catch (error) {
    self.postMessage({ error: error instanceof Error ? error.message : String(error) });
  }
});
