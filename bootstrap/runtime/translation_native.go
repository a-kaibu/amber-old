//go:build !js || !wasm

package runtime

import (
	"bytes"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"maps"
	"math/big"
	"os"
	"reflect"
	"slices"
	"strconv"
	"strings"
)

type translationInput struct {
	Name string `json:"name"`
	Sort string `json:"sort"`
}

type translationOracle struct {
	Parameters  []translationInput `json:"parameters"`
	Assumptions string             `json:"assumptions"`
	Sort        string             `json:"sort"`
	Result      string             `json:"result"`
}

type translationValue struct {
	term, sort, safe string
}

type translationProgram struct {
	oracle map[string]*translationOracle
	code   map[string]*ast.FuncDecl
}

func validateGoCommand(compile func(String) String, verify func(String, String) String, args []string) {
	if len(args) < 2 {
		Fail("usage: amber validate-go PROJECT SOURCE.go [--strict]")
	}
	flags := simulationFlags("validate-go")
	strict := flags.Bool("strict", false, "require equivalence for every emitted Amber function")
	parseSimulationFlags(flags, args[2:])
	source := load(args[0])
	var reference struct {
		Schema    string                        `json:"schema"`
		Functions map[string]*translationOracle `json:"functions"`
	}
	if err := json.Unmarshal([]byte(verify(source, "")), &reference); err != nil {
		Fail("invalid Amber equivalence conditions: " + err.Error())
	}
	candidate, err := os.ReadFile(args[1])
	if err != nil {
		Fail(err.Error())
	}
	_, accepted := readTranslationCode(compile(source), reference.Functions)
	code, envelope := readTranslationCode(string(candidate), reference.Functions)
	if !bytes.Equal(envelope, accepted) {
		Fail("E_GO_LAYOUT: candidate changed the generated imports, entry points, signatures or unsupported code")
	}
	validateGenerated(string(candidate))
	program := translationProgram{reference.Functions, code}
	unverified := map[string]string{}
	verified := []string{}
	for _, name := range slices.Sorted(maps.Keys(reference.Functions)) {
		function := reference.Functions[name]
		if function == nil {
			unverified[name] = "function uses effects or non-scalar types"
			continue
		}
		args := make([]translationValue, 0, len(function.Parameters))
		declarations := strings.Builder{}
		for _, param := range function.Parameters {
			value := translationValue{param.Name, param.Sort, "true"}
			args = append(args, value)
			fmt.Fprintf(&declarations, "(declare-const %s %s)\n", param.Name, param.Sort)
		}
		value, err := program.call(name, args, 0)
		if err != nil {
			unverified[name] = err.Error()
			continue
		}
		if value.sort != function.Sort {
			Fail("E_GO_EQUIVALENCE: Go result type differs for " + name)
		}
		claim := translationAnd(value.safe, fmt.Sprintf("(= %s %s)", value.term, function.Result))
		obligation := fmt.Sprintf("(assert (and %s (not %s)))\n(check-sat)\n", function.Assumptions, claim)
		query := "(set-option :timeout 5000)\n" + reference.Schema + declarations.String() + obligation
		answer := Solve(query)
		if strings.HasPrefix(answer, "sat\n") || strings.HasPrefix(answer, "sat\r\n") {
			Fail("E_GO_EQUIVALENCE: Go behavior differs for " + name + "\n" + Solve(query+"(get-model)\n"))
		}
		if !strings.HasPrefix(answer, "unsat\n") && !strings.HasPrefix(answer, "unsat\r\n") {
			unverified[name] = strings.TrimSpace(answer)
			continue
		}
		verified = append(verified, name)
	}
	if *strict && len(unverified) != 0 {
		Fail("E_GO_UNVERIFIED: " + simulationJSON(unverified))
	}
	fmt.Print(simulationJSON(map[string]any{"verified": verified, "unverified": unverified}))
}

func readTranslationCode(source string, oracle map[string]*translationOracle) (map[string]*ast.FuncDecl, []byte) {
	file, err := parser.ParseFile(token.NewFileSet(), "generated.go", source, parser.ParseComments|parser.SkipObjectResolution)
	if err != nil {
		Fail("E_GO_LAYOUT: " + err.Error())
	}
	code := map[string]*ast.FuncDecl{}
	for _, declaration := range file.Decls {
		function, ok := declaration.(*ast.FuncDecl)
		if !ok || function.Recv != nil || oracle[function.Name.Name] == nil {
			continue
		}
		if _, found := code[function.Name.Name]; found || function.Body == nil {
			Fail("E_GO_LAYOUT: missing or duplicate validated body for " + function.Name.Name)
		}
		copy := *function
		code[function.Name.Name] = &copy
		function.Body = nil
	}
	for name, expectation := range oracle {
		if expectation != nil && code[name] == nil {
			Fail("E_GO_LAYOUT: missing generated function " + name)
		}
	}
	var buffer bytes.Buffer
	for _, group := range file.Comments {
		for _, comment := range group.List {
			if strings.HasPrefix(comment.Text, "//go:") || strings.HasPrefix(comment.Text, "// +build") ||
				strings.HasPrefix(comment.Text, "//line ") || strings.HasPrefix(comment.Text, "/*line ") {
				fmt.Fprintln(&buffer, comment.Text)
			}
		}
	}
	err = ast.Fprint(&buffer, nil, file, func(name string, value reflect.Value) bool {
		if value.Type() == reflect.TypeOf(token.Pos(0)) || name == "Doc" || name == "Comment" || name == "Comments" {
			return false
		}
		return ast.NotNilFilter(name, value)
	})
	if err != nil {
		Fail(err.Error())
	}
	return code, buffer.Bytes()
}

func (program translationProgram) call(name string, values []translationValue, depth int) (translationValue, error) {
	if depth > 32 {
		return translationValue{}, fmt.Errorf("recursive or deeply nested candidate call")
	}
	function := program.oracle[name]
	if function == nil || len(function.Parameters) != len(values) {
		return translationValue{}, fmt.Errorf("unsupported call to %s", name)
	}
	env := make(map[string]translationValue, len(values))
	bindings := make([]string, len(values))
	safe := "true"
	for index, param := range function.Parameters {
		value := values[index]
		if value.sort != param.Sort {
			return translationValue{}, fmt.Errorf("incorrect argument type for %s", name)
		}
		bindings[index] = fmt.Sprintf("(%s %s)", param.Name, value.term)
		env[param.Name] = translationValue{value.term, value.sort, "true"}
		safe = translationAnd(safe, value.safe)
	}
	precondition := function.Assumptions
	if len(bindings) != 0 {
		precondition = fmt.Sprintf("(let (%s) %s)", strings.Join(bindings, " "), precondition)
	}
	result, err := program.block(program.code[name].Body.List, env, depth)
	if err != nil {
		return translationValue{}, err
	}
	if result.sort != function.Sort {
		return translationValue{}, fmt.Errorf("incorrect return type for %s", name)
	}
	result.safe = translationAnd(safe, translationAnd(precondition, result.safe))
	return result, nil
}

func (program translationProgram) block(statements []ast.Stmt, env map[string]translationValue, depth int) (translationValue, error) {
	if len(statements) == 0 {
		return translationValue{}, fmt.Errorf("candidate block has no return")
	}
	switch stmt := statements[0].(type) {
	case *ast.ReturnStmt:
		if len(stmt.Results) == 1 {
			return program.expression(stmt.Results[0], env, depth)
		}
	case *ast.AssignStmt:
		if len(stmt.Lhs) != 1 || len(stmt.Rhs) != 1 {
			break
		}
		name, ok := stmt.Lhs[0].(*ast.Ident)
		if !ok || stmt.Tok != token.DEFINE && (name.Name != "_" || stmt.Tok != token.ASSIGN) {
			break
		}
		value, err := program.expression(stmt.Rhs[0], env, depth)
		if err != nil {
			return translationValue{}, err
		}
		if name.Name != "_" {
			env[name.Name] = translationValue{value.term, value.sort, "true"}
		}
		result, err := program.block(statements[1:], env, depth)
		result.safe = translationAnd(value.safe, result.safe)
		return result, err
	case *ast.IfStmt:
		if stmt.Init != nil {
			break
		}
		condition, err := program.expression(stmt.Cond, env, depth)
		if err != nil {
			return translationValue{}, err
		}
		yes, err := program.block(stmt.Body.List, maps.Clone(env), depth)
		if err != nil {
			return translationValue{}, err
		}
		otherwise := statements[1:]
		switch branch := stmt.Else.(type) {
		case *ast.BlockStmt:
			otherwise = branch.List
		case *ast.IfStmt:
			otherwise = []ast.Stmt{branch}
		case nil:
		default:
			return translationValue{}, fmt.Errorf("unsupported Go else branch")
		}
		no, err := program.block(otherwise, maps.Clone(env), depth)
		if err != nil || condition.sort != "Bool" || yes.sort != no.sort {
			return translationValue{}, fmt.Errorf("incompatible Go branches")
		}
		safe := fmt.Sprintf("(ite %s %s %s)", condition.term, yes.safe, no.safe)
		return translationValue{fmt.Sprintf("(ite %s %s %s)", condition.term, yes.term, no.term), yes.sort, translationAnd(condition.safe, safe)}, nil
	}
	return translationValue{}, fmt.Errorf("unsupported Go statement %T", statements[0])
}

func (program translationProgram) expression(source ast.Expr, env map[string]translationValue, depth int) (translationValue, error) {
	switch expr := ast.Unparen(source).(type) {
	case *ast.Ident:
		if value, ok := env[expr.Name]; ok {
			return value, nil
		}
		if expr.Name == "true" || expr.Name == "false" {
			return translationValue{expr.Name, "Bool", "true"}, nil
		}
	case *ast.UnaryExpr:
		if expr.Op == token.NOT {
			value, err := program.expression(expr.X, env, depth)
			if err == nil && value.sort == "Bool" {
				return translationValue{"(not " + value.term + ")", "Bool", value.safe}, nil
			}
		}
	case *ast.BinaryExpr:
		if expr.Op == token.LAND || expr.Op == token.LOR {
			left, err := program.expression(expr.X, env, depth)
			if err != nil {
				return translationValue{}, err
			}
			right, err := program.expression(expr.Y, env, depth)
			if err != nil || left.sort != "Bool" || right.sort != "Bool" {
				return translationValue{}, fmt.Errorf("unsupported Go logical operands")
			}
			guard, op := left.term, "and"
			if expr.Op == token.LOR {
				guard, op = "(not "+left.term+")", "or"
			}
			safe := translationAnd(left.safe, fmt.Sprintf("(=> %s %s)", guard, right.safe))
			return translationValue{fmt.Sprintf("(%s %s %s)", op, left.term, right.term), "Bool", safe}, nil
		}
	case *ast.CallExpr:
		if !expr.Ellipsis.IsValid() {
			return program.apply(expr, env, depth)
		}
	}
	return translationValue{}, fmt.Errorf("unsupported Go expression %T", source)
}

func (program translationProgram) apply(call *ast.CallExpr, env map[string]translationValue, depth int) (translationValue, error) {
	target := ast.Unparen(call.Fun)
	if function, ok := target.(*ast.FuncLit); ok && len(call.Args) == 0 && function.Type.Params.NumFields() == 0 {
		return program.block(function.Body.List, maps.Clone(env), depth)
	}
	if selector, ok := target.(*ast.SelectorExpr); ok {
		if namespace, ok := selector.X.(*ast.Ident); ok && namespace.Name == "amber" && selector.Sel.Name == "Integer" && len(call.Args) == 1 {
			if literal, ok := call.Args[0].(*ast.BasicLit); ok && literal.Kind == token.STRING {
				decimal, err := strconv.Unquote(literal.Value)
				if integer, ok := new(big.Int).SetString(decimal, 10); err == nil && ok {
					if integer.Sign() < 0 {
						return translationValue{"(- " + integer.Abs(integer).String() + ")", "Int", "true"}, nil
					}
					return translationValue{integer.String(), "Int", "true"}, nil
				}
			}
		}
	}
	values := make([]translationValue, 0, len(call.Args))
	for _, arg := range call.Args {
		value, err := program.expression(arg, env, depth)
		if err != nil {
			return translationValue{}, err
		}
		values = append(values, value)
	}
	if name, ok := target.(*ast.Ident); ok {
		if _, shadowed := env[name.Name]; !shadowed {
			return program.call(name.Name, values, depth+1)
		}
	}
	if selector, ok := target.(*ast.SelectorExpr); ok {
		if namespace, ok := selector.X.(*ast.Ident); ok && namespace.Name == "amber" {
			return translationBuiltin(selector.Sel.Name, values)
		}
	}
	return translationValue{}, fmt.Errorf("unsupported Go call target %T", target)
}

func translationBuiltin(name string, args []translationValue) (translationValue, error) {
	ops := map[string]string{"Add": "+", "Sub": "-", "Mul": "*", "Neg": "-", "Equal": "=", "Less": "<", "LessEqual": "<=", "Greater": ">", "GreaterEqual": ">="}
	op, ok := ops[name]
	if !ok || name == "Neg" && len(args) != 1 || name != "Neg" && len(args) != 2 {
		return translationValue{}, fmt.Errorf("unsupported Go intrinsic %s", name)
	}
	input := "Int"
	if name == "Equal" {
		input = args[0].sort
	}
	terms := make([]string, 0, len(args))
	safe := "true"
	for _, arg := range args {
		if arg.sort != input {
			return translationValue{}, fmt.Errorf("incompatible operands for %s", name)
		}
		terms = append(terms, arg.term)
		safe = translationAnd(safe, arg.safe)
	}
	sort := "Int"
	if op == "=" || op == "<" || op == "<=" || op == ">" || op == ">=" {
		sort = "Bool"
	}
	return translationValue{fmt.Sprintf("(%s %s)", op, strings.Join(terms, " ")), sort, safe}, nil
}

func translationAnd(left, right string) string {
	if left == "true" {
		return right
	}
	if right == "true" {
		return left
	}
	return fmt.Sprintf("(and %s %s)", left, right)
}
