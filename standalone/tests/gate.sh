set -eu
amber=$1
work=${2:-build/gate-smoke}
mkdir -p "$work"
source=$work/counter.amber
tests=$work/counter_test.amber
baseline=$work/baseline
printf 'module counter layer domain;\nfn value() -> Int effects {} { return 4; }\n' > "$source"
printf 'test returns_four effects {} { assert value() == 4; }\n' > "$tests"
PATH= "$amber" snapshot "$source" "$baseline"
PATH= "$amber" gate "$source" "$baseline" "$work/output.ir"
PATH= "$amber" snapshot "$source"
cmp "$baseline" "$source.approved"
PATH= "$amber" gate "$source"
project=$work/project
mkdir -p "$project"
cp "$source" "$tests" "$project/"
printf '%s\n' '{"layers":{"domain":{"depends_on":[],"effects":[]}}}' > "$project/policy.json"
PATH= "$amber" snapshot "$project"
test -s "$project/amber.approved"
PATH= "$amber" gate "$project"
hash=$(PATH= "$amber" patch "$source" --body-hash value | sed -n 's/.*"body_hash":"\([[:xdigit:]]\{64\}\)".*/\1/p')
test -n "$hash"
printf '{"function":"value","expected_body_hash":"%s","body":"{ return 5; }"}\n' "$hash" > "$work/reject.json"
printf '{"function":"value","expected_body_hash":"%s","body":"{ return 3 + 1; }"}\n' "$hash" > "$work/accept.json"
cp "$source" "$work/original"
if PATH= "$amber" patch "$source" "$work/reject.json" --baseline "$baseline" --write 2> "$work/error"; then
    exit 1
fi
grep -q E_GATE_TEST "$work/error"
cmp "$source" "$work/original"
PATH= "$amber" patch "$source" "$work/accept.json"
cmp "$source" "$work/original"
PATH= "$amber" patch "$source" "$work/accept.json" --baseline "$baseline" --write
grep -qF '3 + 1' "$source"
if PATH= "$amber" patch "$source" "$work/accept.json" --baseline "$baseline" --write 2> "$work/error"; then
    exit 1
fi
grep -q E_STALE_PATCH "$work/error"

cat >> "$tests" <<'EOF'
fuzz reject_positive(x: Int) effects {} requires x >= -1 && x <= 1; {
    cases 3;
    assert x <= 0;
}
property fails_for_negative(x: Int) effects {} requires x >= -1 && x <= 1; {
    assert x >= 0;
}
EOF
for kind in fuzz property; do
    if PATH= "$amber" test "$source" --kind "$kind" --record "$work/$kind.json" > "$work/$kind-report.json"; then
        exit 1
    fi
    if PATH= "$amber" test "$source" --replay "$work/$kind.json" > "$work/$kind-replay.json"; then
        exit 1
    fi
    grep -q '"ok":false' "$work/$kind-replay.json"
    grep -q '"first_failure"' "$work/$kind-replay.json"
done

sed 's/assert x <= 0;/assert x <= 1;/; s/assert x >= 0;/assert x >= -1;/' "$tests" > "$work/corrected-tests"
mv "$work/corrected-tests" "$tests"
for kind in fuzz property; do
    PATH= "$amber" test "$source" --replay "$work/$kind.json" > "$work/$kind-fixed.json"
    grep -q '"ok":true' "$work/$kind-fixed.json"
    grep -q '"tested":1' "$work/$kind-fixed.json"
    arguments=$(sed -n 's/.*"arguments":\(\[[^]]*\]\).*/\1/p' "$work/$kind.json")
    test -n "$arguments"
    grep -Fq '"arguments":'"$arguments" "$work/$kind-fixed.json"
    seed=$(sed -n 's/.*"seed":\([0-9][0-9]*\).*/\1/p' "$work/$kind.json")
    test -n "$seed"
    grep -Eq '"seed":'"$seed"'[,}]' "$work/$kind-fixed.json"
done
