package main

import (
	"path/filepath"
	"testing"
)

func indexedWorkflow(t *testing.T, root string, invoke func(*testing.T, string, ...string)) {
	t.Run("dependent index bounds and generic vector lengths", func(t *testing.T) {
		project := filepath.Join(root, "examples", "indexed")
		work := t.TempDir()
		binary := filepath.Join(work, executable("series"))
		invoke(t, "", "build", project, "-o", binary)
		call(t, binary, `{"function":"series.final_sample","args":[]}`, "30", false)
		call(t, binary, `{"function":"series.sample","args":[-1]}`, "argument violates refinement or precondition", true)
		call(t, binary, `{"function":"series.sample","args":[3]}`, "argument violates refinement or precondition", true)

		source := filepath.Join(work, "index.amber")
		writeFile(t, source, `module demo layer domain;
fn accept(limit: Int, value: Index<limit + 1>) -> Index<limit + 1> effects {} { return value; }
fn empty() -> Vector<Bool, (1 - 1)> effects {} { return Vector::<Bool, 0>.Items; }
fn verify_empty() -> Bool effects {} ensures result; { return empty() == Vector::<Bool, 0>.Items; }
`)
		invoke(t, "", "build", source, "-o", binary)
		call(t, binary, `{"function":"accept","args":[2,2]}`, "2", false)
		call(t, binary, `{"function":"accept","args":[2,3]}`, "argument violates refinement or precondition", true)
		call(t, binary, `{"function":"verify_empty","args":[]}`, "true", false)

		writeFile(t, source, `module demo layer domain;
fn invalid(v: Vector<Bool, 2>) -> Bool effects {} { return at(v, 2); }
`)
		invoke(t, "contract or call obligation failed for invalid", "check", source)
		writeFile(t, source, `module demo layer domain;
fn invalid(x: Index<bound>, bound: Int) -> Int effects {} { return x; }
`)
		invoke(t, "unknown value bound", "check", source)
		writeFile(t, source, `module demo layer domain;
fn invalid(v: Vector<Bool, 257>) -> Bool effects {} { return true; }
`)
		invoke(t, "E_VECTOR_LENGTH", "check", source)
	})
}
