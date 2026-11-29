package runtime

import (
	"fmt"
	"syscall/js"
)

func Main(entry func(String) String) {
	expose("amberRun", 1, func(args []js.Value) String {
		return entry(args[0].String())
	})
	select {}
}

func CompilerMain(compile, snapshot func(String) String, gate, emitPackage func(String, String) String, evaluate ...func(String, String) String) {
	expose("amberCompile", 1, func(args []js.Value) String {
		return compile(args[0].String())
	})
	if len(evaluate) == 1 {
		expose("amberEvaluate", 2, func(args []js.Value) String {
			return evaluate[0](args[0].String(), args[1].String())
		})
	}
	select {}
}

func expose(name string, count int, run func([]js.Value) String) {
	js.Global().Set(name, js.FuncOf(func(_ js.Value, args []js.Value) any {
		executor := js.FuncOf(func(_ js.Value, handlers []js.Value) any {
			resolve, reject := handlers[0], handlers[1]
			go func() {
				defer func() {
					if err := recover(); err != nil {
						reject.Invoke(js.Global().Get("Error").New(fmt.Sprint(err)))
					}
				}()
				if len(args) != count {
					Fail(fmt.Sprintf("%s expects %d string arguments", name, count))
				}
				for _, arg := range args {
					if arg.Type() != js.TypeString {
						Fail(fmt.Sprintf("%s expects string arguments", name))
					}
				}
				resolve.Invoke(run(args))
			}()
			return nil
		})
		defer executor.Release()
		return js.Global().Get("Promise").New(executor)
	}))
}

func HandleSimulation(_ func(String) String) bool                           { return false }
func HandleTests(_ func(String) String, _ func(String, String) String) bool { return false }
func standaloneSimulation(_ simulationProgram) bool                         { return false }

type solverResponse struct {
	text string
	err  bool
}

func Solve(query String) String {
	host := js.Global().Get("amberSolve")
	if host.Type() != js.TypeFunction {
		return Fail("SMT solver is unavailable in this WebAssembly host")
	}
	done := make(chan solverResponse, 1)
	resolve := js.FuncOf(func(_ js.Value, values []js.Value) any {
		done <- solverResponse{text: values[0].String()}
		return nil
	})
	defer resolve.Release()
	reject := js.FuncOf(func(_ js.Value, values []js.Value) any {
		done <- solverResponse{text: js.Global().Get("String").Invoke(values[0]).String(), err: true}
		return nil
	})
	defer reject.Release()
	host.Invoke(query).Call("then", resolve, reject)
	result := <-done
	if result.err {
		return Fail(result.text)
	}
	return result.text
}
