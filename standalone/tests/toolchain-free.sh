#!/bin/sh
set -eu

# Run in an isolated directory with the two distributed AOT compilers,
# Wasmtime, the compiler sources, and the fixtures staged by CI.
for tool in go rustc cargo cc gcc clang ld wasm-ld z3; do
    if command -v "$tool"; then
        printf 'Unexpected tool available in the isolated environment: %s\n' "$tool" >&2
        exit 1
    fi
done

PATH= ./amber assemble compiler compiler.amber
PATH= ./wasmtime run --dir . amber.wasm assemble compiler compiler-from-wasi.amber
cmp compiler.amber compiler-from-wasi.amber
for template in amber amber.wasm; do
    PATH= ./amber link-compiler compiler.amber "$template" "$template.from-native" --aot
    PATH= ./wasmtime run --dir . amber.wasm link-compiler compiler.amber "$template" "$template.from-wasi" --aot
    cmp "$template" "$template.from-native"
    cmp "$template" "$template.from-wasi"
done
# The WASI filesystem API leaves executable permissions to the Unix host.
chmod +x amber.from-wasi

native() {
    PATH= ./amber.from-wasi "$@"
}
wasm() {
    PATH= ./wasmtime run --dir . amber.wasm.from-native "$@"
}

native self-compile compiler.amber native.ir --require-aot
wasm self-compile compiler.amber wasi.ir --require-aot
cmp compiler.ir native.ir
cmp native.ir wasi.ir
if native link-compiler compiler.amber amber.from-wasi legacy 2>legacy.err; then
    exit 1
fi
grep -q E_RUNTIME_TEMPLATE legacy.err
test ! -e legacy

for target in x86_64-linux wasm32-wasip3; do
    output=billing-$target
    native build billing --aot --target "$target" -o "$output.from-native"
    wasm build billing --aot --target "$target" -o "$output.from-wasi"
    cmp "$output.from-native" "$output.from-wasi"
done
chmod +x billing-x86_64-linux.from-wasi

request='{"function":"adapter.count_flags","args":[18446744073709551615],"trace":true}'
printf '%s' "$request" | PATH= ./billing-x86_64-linux.from-wasi > billing-native.json
printf '%s' "$request" | PATH= ./wasmtime run ./billing-wasm32-wasip3.from-native > billing-wasi.json
cmp billing-native.json billing-wasi.json
grep -q '"result":64' billing-native.json
printf '%s' "$request" | PATH= ./wasmtime run --dir . ./billing-wasm32-wasip3.from-native \
    --replay billing-native.json > billing-replayed.json
cmp billing-native.json billing-replayed.json

request='{"function":"ledger.debit","args":[100,25]}'
test "$(printf '%s' "$request" | PATH= ./billing-x86_64-linux.from-wasi)" = 75
test "$(printf '%s' "$request" | PATH= ./wasmtime run ./billing-wasm32-wasip3.from-native)" = 75

native certify billing billing-native.proof --cache proof-cache
wasm certify billing billing-wasi.proof --cache proof-cache > billing-cache.json
grep -Fq '"proved":0' billing-cache.json
grep -Eq '"reused":[1-9][0-9]*' billing-cache.json
cmp billing-native.proof billing-wasi.proof
native audit billing billing-wasi.proof
wasm audit billing billing-native.proof

native run indexed series.final_sample > indexed-native.json
wasm run indexed series.final_sample > indexed-wasi.json
cmp indexed-native.json indexed-wasi.json
grep -q '"result":30' indexed-native.json
native run linear checkout.pay --args '[42]' > linear-native.json
wasm run linear checkout.pay --args '[42]' > linear-wasi.json
cmp linear-native.json linear-wasi.json
grep -q '"result":42' linear-native.json

cat > amber-wasi-command <<'EOF'
#!/bin/sh
exec ./wasmtime run --dir . amber.wasm.from-native "$@"
EOF
chmod +x amber-wasi-command
/bin/sh gate.sh ./amber.from-wasi build/gate-native
/bin/sh gate.sh ./amber-wasi-command build/gate-wasi
for kind in fuzz property; do
    cmp "build/gate-native/$kind.json" "build/gate-wasi/$kind.json"
    cmp "build/gate-native/$kind-replay.json" "build/gate-wasi/$kind-replay.json"
    cmp "build/gate-native/$kind-fixed.json" "build/gate-wasi/$kind-fixed.json"
    wasm test build/gate-native/counter.amber --replay "build/gate-native/$kind.json" > "$kind-cross.json"
    cmp "build/gate-native/$kind-fixed.json" "$kind-cross.json"
done

for project in certified billing storage-equivalence.amber; do
    native emit-go "$project" candidate.go
    native validate-go "$project" candidate.go --strict > go-native.json
    wasm validate-go "$project" candidate.go --strict > go-wasi.json
    cmp go-native.json go-wasi.json
done

printf '%s\n' 'Distributed AOT compilers rebuilt each other and passed the isolated checks.'
