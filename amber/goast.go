package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/format"
	"go/parser"
	"go/token"
	"go/types"
	"os"
	"strconv"
	"strings"
)

type request struct {
	Reference string
	Candidate string
	Names     []string
	Opaque    []string
}

type program struct {
	Scaffold []string           `json:"scaffold"`
	Routines map[string]routine `json:"routines"`
	Foreign  map[string]routine `json:"foreign"`
}

type routine struct {
	Inputs []field `json:"inputs"`
	Output string  `json:"output"`
	Body   []any   `json:"body"`
	Shape  string  `json:"shape,omitempty"`
}

type field struct {
	Name string `json:"name"`
	Type string `json:"type"`
}

type scalarImporter struct {
	big *types.Package
}

func (importer scalarImporter) Import(path string) (*types.Package, error) {
	if path != "math/big" {
		return nil, fmt.Errorf("unsupported scalar import %s", path)
	}
	return importer.big, nil
}

func checkRoutines(routines, stubs []string) error {
	if len(routines) == 0 {
		return nil
	}
	files := token.NewFileSet()
	big, err := parser.ParseFile(files, "big.go", `package big
type Int struct{}
func (*Int) Add(x, y *Int) *Int { return nil }
func (*Int) Sub(x, y *Int) *Int { return nil }
func (*Int) Mul(x, y *Int) *Int { return nil }
func (*Int) Neg(x *Int) *Int { return nil }
func (*Int) Cmp(x *Int) int { return 0 }
func (*Int) Int64() int64 { return 0 }
`, 0)
	if err != nil {
		return err
	}
	config := types.Config{}
	pkg, err := config.Check("math/big", files, []*ast.File{big}, nil)
	if err != nil {
		return err
	}
	source := `package main
import big "math/big"
type simulation struct{}
func (*simulation) parallel([2][]func()) {}
type enumValue struct { tag string; values []any }
func integer(string) *big.Int { return nil }
func equalValue(any, any) bool { return false }
func sim_now(*simulation) *big.Int { return nil }
func sim_roll(*simulation) *big.Int { return nil }
func sim_load(*simulation, *big.Int) *big.Int { return nil }
func sim_save(*simulation, *big.Int, *big.Int) bool { return false }
func sim_send(*simulation, *big.Int, *big.Int, *big.Int) bool { return false }
func sim_receive(*simulation, *big.Int) enumValue { return enumValue{} }
func sim_alive(*simulation, *big.Int) bool { return false }
func sim_get_local(*simulation, *big.Int, *big.Int) enumValue { return enumValue{} }
func sim_put_local(*simulation, *big.Int, *big.Int, *big.Int) bool { return false }
` + strings.Join(stubs, "\n\n") + "\n\n" + strings.Join(routines, "\n\n")
	target, err := parser.ParseFile(files, "scalar.go", source, parser.SkipObjectResolution)
	if err != nil {
		return err
	}
	config.Importer = scalarImporter{pkg}
	config.Sizes = &types.StdSizes{WordSize: 4, MaxAlign: 4}
	_, err = config.Check("main", files, []*ast.File{target}, nil)
	return err
}

func render(node any) string {
	var buffer bytes.Buffer
	if err := format.Node(&buffer, token.NewFileSet(), node); err != nil {
		panic(err)
	}
	return buffer.String()
}

func unpack(signature *ast.FuncType, body *ast.BlockStmt) routine {
	result := routine{}
	if signature.TypeParams != nil || signature.Results == nil || len(signature.Results.List) != 1 {
		return result
	}
	output := signature.Results.List[0]
	if len(output.Names) != 0 {
		return result
	}
	result.Output = render(output.Type)
	result.Inputs = []field{}
	for _, argument := range signature.Params.List {
		if len(argument.Names) == 0 {
			return routine{}
		}
		for _, name := range argument.Names {
			result.Inputs = append(result.Inputs, field{name.Name, render(argument.Type)})
		}
	}
	if body != nil {
		result.Body = block(body)
	}
	return result
}

func block(body *ast.BlockStmt) []any {
	result := make([]any, 0, len(body.List))
	for _, current := range body.List {
		switch statement := current.(type) {
		case *ast.ReturnStmt:
			if len(statement.Results) == 1 {
				result = append(result, []any{"return", expression(statement.Results[0])})
				continue
			}
		case *ast.IfStmt:
			if statement.Init == nil && statement.Else == nil {
				result = append(result, []any{"if", expression(statement.Cond), block(statement.Body)})
				continue
			}
		case *ast.SwitchStmt:
			if statement.Init == nil && statement.Tag != nil {
				cases := []any{}
				valid := true
				for _, clause := range statement.Body.List {
					arm, ok := clause.(*ast.CaseClause)
					if !ok || len(arm.List) != 1 {
						valid = false
						break
					}
					cases = append(cases, []any{expression(arm.List[0]), block(&ast.BlockStmt{List: arm.Body})})
				}
				if valid {
					result = append(result, []any{"switch", expression(statement.Tag), cases})
					continue
				}
			}
		case *ast.ExprStmt:
			result = append(result, []any{"expression", expression(statement.X)})
			continue
		case *ast.BlockStmt:
			result = append(result, []any{"scope", block(statement)})
			continue
		case *ast.DeclStmt:
			if declaration, ok := statement.Decl.(*ast.GenDecl); ok &&
				declaration.Tok == token.VAR && len(declaration.Specs) == 1 {
				if variable, ok := declaration.Specs[0].(*ast.ValueSpec); ok &&
					len(variable.Names) == 1 && len(variable.Values) == 1 && variable.Type != nil {
					result = append(result, []any{"var", variable.Names[0].Name,
						render(variable.Type), expression(variable.Values[0])})
					continue
				}
			}
		case *ast.AssignStmt:
			if len(statement.Lhs) == 1 && len(statement.Rhs) == 1 {
				if name, ok := statement.Lhs[0].(*ast.Ident); ok {
					result = append(result, []any{statement.Tok.String(), name.Name, expression(statement.Rhs[0])})
					continue
				}
			}
		}
		result = append(result, []any{"unsupported", fmt.Sprintf("%T", current)})
	}
	return result
}

func expression(node ast.Expr) any {
	switch value := node.(type) {
	case *ast.ParenExpr:
		return expression(value.X)
	case *ast.Ident:
		return []any{"name", value.Name}
	case *ast.BasicLit:
		if value.Kind == token.STRING {
			decoded, err := strconv.Unquote(value.Value)
			if err == nil {
				return []any{"string", decoded}
			}
		} else if value.Kind == token.INT {
			return []any{"constant", value.Value}
		}
	case *ast.CallExpr:
		if value.Ellipsis == token.NoPos {
			if scheduled := parallel(value); scheduled != nil {
				return scheduled
			}
			items := []any{"call", expression(value.Fun)}
			for _, argument := range value.Args {
				items = append(items, expression(argument))
			}
			return items
		}
	case *ast.SelectorExpr:
		return []any{"member", expression(value.X), value.Sel.Name}
	case *ast.IndexExpr:
		return []any{"index", expression(value.X), expression(value.Index)}
	case *ast.TypeAssertExpr:
		if value.Type != nil {
			return []any{"assert", expression(value.X), render(value.Type)}
		}
	case *ast.CompositeLit:
		if render(value.Type) == "enumValue" && len(value.Elts) == 2 {
			tag, tagOK := value.Elts[0].(*ast.KeyValueExpr)
			payload, payloadOK := value.Elts[1].(*ast.KeyValueExpr)
			if tagOK && payloadOK && render(tag.Key) == "tag" && render(payload.Key) == "values" {
				if elements, ok := payload.Value.(*ast.CompositeLit); ok && render(elements.Type) == "[]any" {
					fields := []any{}
					for _, element := range elements.Elts {
						fields = append(fields, expression(element))
					}
					return []any{"enum", expression(tag.Value), fields}
				}
			}
		}
	case *ast.UnaryExpr:
		return []any{"unary", value.Op.String(), expression(value.X)}
	case *ast.BinaryExpr:
		return []any{"binary", value.Op.String(), expression(value.X), expression(value.Y)}
	case *ast.FuncLit:
		return []any{"function", unpack(value.Type, value.Body)}
	}
	return []any{"unsupported", fmt.Sprintf("%T", node)}
}

func zeroArgumentClosure(call ast.Expr, signature string) (*ast.FuncLit, bool) {
	invocation, ok := call.(*ast.CallExpr)
	if !ok || len(invocation.Args) != 0 || invocation.Ellipsis != token.NoPos {
		return nil, false
	}
	target := invocation.Fun
	for {
		parentheses, ok := target.(*ast.ParenExpr)
		if !ok {
			break
		}
		target = parentheses.X
	}
	closure, ok := target.(*ast.FuncLit)
	return closure, ok && render(closure.Type) == signature
}

func parallel(call *ast.CallExpr) any {
	closure, ok := zeroArgumentClosure(call, "func() enumValue")
	if !ok || len(closure.Body.List) != 3 {
		return nil
	}
	// This is the storage and join interface of the shared scheduler, not lane code.
	if render(closure.Body.List[0]) != "output := make([]any, 2)" {
		return nil
	}
	statement, ok := closure.Body.List[1].(*ast.ExprStmt)
	if !ok {
		return nil
	}
	invoke, ok := statement.X.(*ast.CallExpr)
	if !ok || len(invoke.Args) != 1 || invoke.Ellipsis != token.NoPos {
		return nil
	}
	method, ok := invoke.Fun.(*ast.SelectorExpr)
	if !ok || method.Sel.Name != "parallel" {
		return nil
	}
	lanes, ok := invoke.Args[0].(*ast.CompositeLit)
	if !ok || render(lanes.Type) != "[2][]func()" || len(lanes.Elts) != 2 {
		return nil
	}
	finish, ok := closure.Body.List[2].(*ast.ReturnStmt)
	if !ok || len(finish.Results) != 1 {
		return nil
	}
	result, ok := finish.Results[0].(*ast.CompositeLit)
	if !ok || render(result.Type) != "enumValue" || len(result.Elts) != 2 {
		return nil
	}
	tag, ok := result.Elts[0].(*ast.KeyValueExpr)
	if !ok || render(tag.Key) != "tag" || render(result.Elts[1]) != "values: output" {
		return nil
	}
	left, right := readLane(lanes.Elts[0]), readLane(lanes.Elts[1])
	if left == nil || right == nil {
		return nil
	}
	return []any{"parallel", expression(method.X), expression(tag.Value), []any{left, right}}
}

func readLane(expr ast.Expr) any {
	closure, ok := zeroArgumentClosure(expr, "func() []func()")
	if !ok || len(closure.Body.List) == 0 {
		return nil
	}
	locals := []string{}
	count := len(closure.Body.List)
	for _, statement := range closure.Body.List[:count-1] {
		declaration, ok := statement.(*ast.DeclStmt)
		if !ok {
			return nil
		}
		vars, ok := declaration.Decl.(*ast.GenDecl)
		if !ok || vars.Tok != token.VAR || len(vars.Specs) != 1 {
			return nil
		}
		local, ok := vars.Specs[0].(*ast.ValueSpec)
		if !ok || len(local.Names) != 1 || len(local.Values) != 0 || local.Type == nil {
			return nil
		}
		locals = append(locals, local.Names[0].Name)
	}
	finish, ok := closure.Body.List[count-1].(*ast.ReturnStmt)
	if !ok || len(finish.Results) != 1 {
		return nil
	}
	steps, ok := finish.Results[0].(*ast.CompositeLit)
	if !ok || render(steps.Type) != "[]func()" || len(steps.Elts) == 0 {
		return nil
	}
	assignments := []any{}
	for index, stmt := range steps.Elts {
		step, ok := stmt.(*ast.FuncLit)
		if !ok || render(step.Type) != "func()" || len(step.Body.List) == 0 {
			return nil
		}
		assignment, ok := step.Body.List[0].(*ast.AssignStmt)
		if !ok || assignment.Tok != token.ASSIGN || len(assignment.Lhs) != 1 || len(assignment.Rhs) != 1 {
			return nil
		}
		destination := render(assignment.Lhs[0])
		if index == len(steps.Elts)-1 {
			if (destination != "output[0]" && destination != "output[1]") || len(step.Body.List) != 1 {
				return nil
			}
		} else {
			if _, ok := assignment.Lhs[0].(*ast.Ident); !ok || len(step.Body.List) != 2 ||
				render(step.Body.List[1]) != "_ = "+destination {
				return nil
			}
		}
		assignments = append(assignments, []any{destination, expression(assignment.Rhs[0])})
	}
	return []any{locals, assignments}
}

func inspect(source string, names, opaque []string) (program, error) {
	fset := token.NewFileSet()
	file, err := parser.ParseFile(fset, "program.go", source, parser.SkipObjectResolution|parser.ParseComments)
	if err != nil {
		return program{}, err
	}
	for _, group := range file.Comments {
		for _, comment := range group.List {
			for _, directive := range []string{"//go:", "//line ", "/*line ", "// +build", "//extern "} {
				if strings.HasPrefix(comment.Text, directive) {
					return program{}, fmt.Errorf("unsupported Go directive at %s", fset.Position(comment.Pos()))
				}
			}
		}
	}
	file, err = parser.ParseFile(token.NewFileSet(), "program.go", source, parser.SkipObjectResolution)
	if err != nil {
		return program{}, err
	}
	selected := make(map[string]bool)
	for _, name := range names {
		selected[name] = true
	}
	result := program{[]string{file.Name.Name}, make(map[string]routine), make(map[string]routine)}
	routines := []string{}
	stubs := []string{}
	boundaries := make(map[string]bool)
	for _, name := range opaque {
		boundaries[name] = true
	}
	for _, declaration := range file.Decls {
		if function, ok := declaration.(*ast.FuncDecl); ok && function.Recv == nil && selected[function.Name.Name] {
			name := function.Name.Name
			if _, exists := result.Routines[name]; exists {
				return program{}, fmt.Errorf("duplicate Go function %s", name)
			}
			result.Routines[name] = unpack(function.Type, function.Body)
			routines = append(routines, render(function))
		} else {
			if function, ok := declaration.(*ast.FuncDecl); ok && function.Recv == nil && boundaries[function.Name.Name] {
				if _, exists := result.Foreign[function.Name.Name]; exists {
					return program{}, fmt.Errorf("duplicate Go wrapper %s", function.Name.Name)
				}
				wrapper := unpack(function.Type, function.Body)
				wrapper.Shape = render(function)
				result.Foreign[function.Name.Name] = wrapper
				signature := strings.TrimPrefix(render(function.Type), "func")
				stubs = append(stubs, "func "+function.Name.Name+signature+` { panic("stub") }`)
			} else {
				result.Scaffold = append(result.Scaffold, render(declaration))
			}
		}
	}
	if err := checkRoutines(routines, stubs); err != nil {
		return program{}, err
	}
	return result, nil
}

func main() {
	var input request
	if err := json.NewDecoder(os.Stdin).Decode(&input); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	results := make([]program, 0, 2)
	for _, source := range []string{input.Reference, input.Candidate} {
		tree, err := inspect(source, input.Names, input.Opaque)
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		results = append(results, tree)
	}
	if err := json.NewEncoder(os.Stdout).Encode(results); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
