package main

import (
	"path/filepath"
	"strings"
	"testing"
)

func linearWorkflow(t *testing.T, root string, invoke func(*testing.T, string, ...string)) {
	t.Run("linear ownership and finite protocol states", func(t *testing.T) {
		project := filepath.Join(root, "examples", "linear")
		work := t.TempDir()
		binary := filepath.Join(work, executable("payments"))
		invoke(t, "", "protocols", project)
		invoke(t, "", "build", project, "-o", binary)
		call(t, binary, `{"function":"checkout.pay","args":[42]}`, "42", false)
		call(t, binary, `{"function":"checkout.cancel_payment","args":[99]}`, "99", false)
		call(t, binary, `{"function":"transaction.begin","args":[42]}`, "unknown function", true)
		call(t, binary, `{"function":"transaction.consume","args":[{"tag":"Receipt","values":[42]}]}`, "unknown function", true)

		file := filepath.Join(work, "transaction.amber")
		transaction := readFile(t, filepath.Join(project, "transaction.amber"))
		writeFile(t, file, transaction+"\nfn forge(id: Int) -> Open effects {} { return Open.Pending(id); }\n")
		invoke(t, "E_PROTOCOL_ACTION: cannot construct", "check", file)
		writeFile(t, file, transaction+"\nfn inspect_state(ticket: Open) -> Int effects {} { return match ticket { Pending(id) => id }; }\n")
		invoke(t, "E_PROTOCOL_ACTION: cannot destructure", "check", file)
		writeFile(t, file, strings.Replace(transaction, "forbid { Invalid }", "forbid { Invalid, Committed }", 1))
		invoke(t, "E_PROTOCOL_SAFETY", "protocols", file)
		writeFile(t, file, strings.ReplaceAll(strings.ReplaceAll(transaction, "transition commit: Open -> Committed;", ""), "transition cancel: Open -> Cancelled;", ""))
		invoke(t, "E_PROTOCOL_DEADLOCK", "protocols", file)
		cycle := strings.Replace(transaction, "transition commit: Open -> Committed;", "transition commit: Open -> Committed;\n    transition restart: Open -> Open;", 1)
		writeFile(t, file, cycle+"\nfn restart(ticket: Open) -> Open effects {} { return ticket; }\n")
		invoke(t, "E_PROTOCOL_LIVENESS", "protocols", file)
		disabled := strings.Replace(transaction, "fn commit(ticket: Open) -> Committed effects {}", "fn commit(ticket: Open) -> Committed effects {} requires match ticket { Pending(id) => id > 0 };", 1)
		disabled = strings.Replace(disabled, "fn cancel(ticket: Open) -> Cancelled effects {}", "fn cancel(ticket: Open) -> Cancelled effects {} requires match ticket { Pending(id) => id > 0 };", 1)
		writeFile(t, file, disabled)
		invoke(t, "E_PROTOCOL_DISABLED", "protocols", file)

		const coin = `module demo layer domain;
linear enum Coin { One(Int) }
fn redeem(coin: Coin) -> Int effects {} { return match coin { One(value) => value }; }
`
		writeFile(t, file, coin+`fn twice(coin: Coin) -> Int effects {} { return redeem(coin) + redeem(coin); }`)
		invoke(t, "E_LINEAR_USED", "check", file)
		writeFile(t, file, coin+`fn drop(coin: Coin) -> Int effects {} { return 0; }`)
		invoke(t, "E_LINEAR_UNUSED", "check", file)
		writeFile(t, file, coin+`fn conditional(coin: Coin, use: Bool) -> Int effects {} { return if use { redeem(coin) } else { 0 }; }`)
		invoke(t, "E_LINEAR_BRANCH", "check", file)
		writeFile(t, file, coin+`
private fn discard<T>(value: T) -> Int effects {} { return 0; }
fn hidden_drop() -> Int effects {} { return discard::<Coin>(Coin.One(42)); }
`)
		invoke(t, "E_LINEAR_UNUSED", "check", file)
	})
}
