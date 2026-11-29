package runtime

import (
	"fmt"
	"io"
	"math/big"
	"os"
	"strconv"
)

type Int = *big.Int
type Bool = bool
type String = string

func Integer(s string) Int {
	n, ok := new(big.Int).SetString(s, 10)
	if !ok {
		panic(amberError("invalid integer"))
	}
	return n
}

func Add(a, b Int) Int           { return new(big.Int).Add(a, b) }
func Sub(a, b Int) Int           { return new(big.Int).Sub(a, b) }
func Mul(a, b Int) Int           { return new(big.Int).Mul(a, b) }
func Neg(a Int) Int              { return new(big.Int).Neg(a) }
func Less(a, b Int) Bool         { return a.Cmp(b) < 0 }
func LessEqual(a, b Int) Bool    { return a.Cmp(b) <= 0 }
func Greater(a, b Int) Bool      { return a.Cmp(b) > 0 }
func GreaterEqual(a, b Int) Bool { return a.Cmp(b) >= 0 }
func Format(a Int) String        { return a.String() }

func Equal[T Int | Bool | String](a, b T) Bool {
	if integer, ok := any(a).(Int); ok {
		return integer.Cmp(any(b).(Int)) == 0
	}
	return a == b
}

func TextEqual(a, b String) Bool { return a == b }
func IntEqual(a, b Int) Bool     { return a.Cmp(b) == 0 }

func Concat(a, b String) String { return a + b }
func Length(s String) Int       { return big.NewInt(int64(len(s))) }

func Slice(s String, start, end Int) String {
	if !start.IsInt64() || !end.IsInt64() {
		panic(amberError("string index out of bounds"))
	}
	first, last := start.Int64(), end.Int64()
	if first < 0 || last < first || last > int64(len(s)) {
		panic(amberError("string index out of bounds"))
	}
	return s[first:last]
}

func Byte(s String, at Int) Int {
	if !at.IsInt64() || at.Sign() < 0 || at.Int64() >= int64(len(s)) {
		return big.NewInt(-1)
	}
	return big.NewInt(int64(s[at.Int64()]))
}

func Quote(s String) String { return strconv.Quote(s) }

func Literal(s String, at Int) String {
	decoded, err := strconv.Unquote(s)
	if err != nil {
		panic(amberError(fmt.Sprintf("byte %s: invalid string literal", at)))
	}
	return strconv.QuoteToASCII(decoded)
}

type amberError string

func Fail(s String) String { panic(amberError(s)) }

func runEntry(run func()) {
	defer func() {
		if raised := recover(); raised != nil {
			if err, ok := raised.(amberError); ok {
				fmt.Fprintln(os.Stderr, "amber:", string(err))
				os.Exit(1)
			}
			panic(raised)
		}
	}()
	run()
}

func Main(entry func(String) String) {
	runEntry(func() {
		switch len(os.Args) {
		case 1:
			input, err := io.ReadAll(os.Stdin)
			if err != nil {
				Fail(err.Error())
			}
			if _, err := io.WriteString(os.Stdout, entry(string(input))); err != nil {
				Fail(err.Error())
			}
		case 3:
			save(os.Args[2], entry(load(os.Args[1])))
		default:
			Fail("usage: PROGRAM [INPUT OUTPUT]")
		}
	})
}
