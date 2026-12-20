#!/bin/bash
# Builds the Rattle core and its Rust twin, then holds them to:
#   1. each binary's in-binary selftest (same names, must be identical);
#   2. the golden vectors in vectors/dag-v1.tsv (Rattle and twin both match expected exit + stdout);
#   3. an exhaustive normalize/overlap sweep and validate/layers template sweeps,
#      Rattle stdout/exit must equal the twin on every case.
# Needs RATTLE_HOME for build.sh (defaults to the local toolchain under ~/.local/share).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
"$here/build.sh"
cargo build --release --locked --offline --manifest-path "$here/twin/Cargo.toml" >/dev/null 2>&1
rb="$here/build/dag-policy"
tb="$here/twin/target/release/dag-policy-twin"
[ -x "$rb" ] || { echo "missing $rb"; exit 1; }
[ -x "$tb" ] || { echo "missing $tb"; exit 1; }

fail=0

# 1. selftest in both binaries
set +e
r_self=$("$rb" selftest 2>&1)
r_code=$?
t_self=$("$tb" selftest 2>&1)
t_code=$?
set -e
if [ "$r_self" != "$t_self" ]; then
  echo "FAIL selftest output differs between rattle and twin"
  diff <(printf '%s\n' "$r_self") <(printf '%s\n' "$t_self") || true
  fail=1
fi
if [ "$r_code" != "0" ] || [ "$t_code" != "0" ]; then
  echo "FAIL selftest exit codes: rattle=$r_code twin=$t_code"
  fail=1
fi
if ! grep -q " 0 failed, " <<<"$r_self"; then
  echo "FAIL rattle selftest reports failures"
  printf '%s\n' "$r_self"
  fail=1
fi
echo "selftest: $(tail -n1 <<<"$r_self") (rattle and twin identical)"

# 2. golden vectors
golden_pass=0
golden_fail=0
while IFS=$'\t' read -r argsline want_exit want_out; do
  [[ -z "${argsline:-}" || "$argsline" == \#* ]] && continue
  read -r -a av <<< "$argsline"
  exp=$(printf '%b' "$want_out")
  for pair in "rattle:$rb" "twin:$tb"; do
    name=${pair%%:*}
    bin=${pair#*:}
    set +e
    got=$("$bin" ${av[@]+"${av[@]}"} 2>&1)
    code=$?
    set -e
    if [ "$code" != "$want_exit" ] || [ "$got" != "$exp" ]; then
      echo "FAIL golden [$name] $argsline: exit=$code want=$want_exit out=$(printf '%q' "$got") want=$(printf '%q' "$exp")"
      fail=1
      golden_fail=$((golden_fail + 1))
    else
      golden_pass=$((golden_pass + 1))
    fi
  done
done < "$here/vectors/dag-v1.tsv"

# usage with no arguments
for pair in "rattle:$rb" "twin:$tb"; do
  name=${pair%%:*}
  bin=${pair#*:}
  set +e
  got=$("$bin" 2>&1)
  code=$?
  set -e
  if [ "$code" != "2" ] || [[ "$got" != usage:* ]]; then
    echo "FAIL no-args [$name]: exit=$code out=$(printf '%q' "$got")"
    fail=1
    golden_fail=$((golden_fail + 1))
  else
    golden_pass=$((golden_pass + 1))
  fi
done
echo "golden vectors: $golden_pass pass, $golden_fail fail"

# 3. differential sweep: rattle vs twin
diff_total=0
diff_fail=0
compare_pair() {
  local r_out t_out r_code t_code
  set +e
  r_out=$("$rb" "$@" 2>&1)
  r_code=$?
  t_out=$("$tb" "$@" 2>&1)
  t_code=$?
  set -e
  diff_total=$((diff_total + 1))
  if [ "$r_out" != "$t_out" ] || [ "$r_code" != "$t_code" ]; then
    echo "DIFF [$*]: rattle(exit $r_code)=$(printf '%q' "$r_out") twin(exit $t_code)=$(printf '%q' "$t_out")"
    fail=1
    diff_fail=$((diff_fail + 1))
  fi
}

# normalize and overlap sweep over tricky scope entries
entries=(
  "src" "src/" "./src" "././src/" "src/**" "src/*.rs" "src/a?b" "src/[ab]"
  "src/a/**" "src/b/**" "src/a.ts" "src/ab.ts" "docs/*.md" "src/**/x.rs"
  "." "./" "*" "**" "a*b/c" "src/a**" "src/a/../b" "/abs/path" "src\\a\\b"
  "src\\**" "  src/a  " "" "x/./y" "src/a/*" "src/a/b/*" "pkg" "pkg2/a" "pkg/a/b"
)
for e in "${entries[@]}"; do
  compare_pair normalize "$e"
done
for a in "${entries[@]}"; do
  for b in "${entries[@]}"; do
    compare_pair overlap "$a" "$b"
  done
done

mknode() { printf '%s|%s|%s|%s|%s' "$1" "$2" "$3" "$4" "$5"; }

# same-layer scope pairs: work/work, edge-ordered, read_only variants
for sa in "${entries[@]}"; do
  for sb in "${entries[@]}"; do
    compare_pair validate "$(mknode a work 0 "" "$sa")" "$(mknode b work 0 "" "$sb")" "$(mknode verify verify 1 "a,b" "")"
    compare_pair validate "$(mknode a work 0 "" "$sa")" "$(mknode b work 0 "a" "$sb")" "$(mknode verify verify 1 "a,b" "")"
    compare_pair validate "$(mknode a work 1 "" "$sa")" "$(mknode b work 0 "" "$sb")" "$(mknode verify verify 1 "a,b" "")"
    compare_pair layers "$(mknode a work 0 "" "$sa")" "$(mknode b work 0 "" "$sb")" "$(mknode verify verify 1 "a,b" "")"
  done
done

# graph shape templates: every problem code, layers, cycles, duplicates
A="$(mknode a work 0 "" "src/a/**")"
B="$(mknode b work 0 "" "src/b/**")"
C="$(mknode c work 0 "a,b" "src/c/**")"
D="$(mknode d work 0 "c" "src/d/**")"
V="$(mknode verify verify 1 "a,b,c,d" "")"
compare_pair validate "$A" "$B" "$C" "$D" "$V"
compare_pair layers "$A" "$B" "$C" "$D" "$V"
compare_pair validate "$A"
compare_pair validate "$A" "$(mknode verify verify 1 "" "")"
compare_pair validate "$A" "$(mknode verify verify 1 "a" "")"
compare_pair validate "$(mknode a work 0 "b" "x")" "$(mknode b work 0 "a" "y")" "$(mknode verify verify 1 "a,b" "")"
compare_pair validate "$(mknode a work 0 "b" "x")" "$(mknode b work 0 "c" "y")" "$(mknode c work 0 "a" "z")" "$(mknode verify verify 1 "a,b,c" "")"
compare_pair validate "$(mknode a work 0 "a" "x")" "$(mknode verify verify 1 "a" "")"
compare_pair validate "$(mknode a work 0 "zz" "x")" "$(mknode verify verify 1 "a" "")"
compare_pair validate "$(mknode a work 0 "a,a" "x")" "$(mknode verify verify 1 "a" "")"
compare_pair validate "$(mknode a work 0 "a," "x")" "$(mknode verify verify 1 "a" "")"
compare_pair validate "$(mknode a work 0 "" "x")" "$(mknode a work 0 "" "y")" "$(mknode verify verify 1 "a" "")"
compare_pair validate "$(mknode a work 0 "" "x")" "$(mknode a work 0 "" "x")" "$(mknode verify verify 1 "a" "")"
compare_pair validate "$(mknode "" work 0 "" "x")" "$(mknode verify verify 1 "" "")"
compare_pair validate "$(mknode "  " work 0 "" "x")" "$(mknode verify verify 1 "  " "")"
compare_pair validate "$(mknode a work 0 "" "x")" "$(mknode v1 verify 1 "a" "")" "$(mknode v2 verify 1 "a" "")"
compare_pair validate "$(mknode a work 0 "" "x")" "$(mknode v1 verify 1 "a" "")" "$(mknode v1 verify 1 "a" "")"
compare_pair validate "$(mknode a work 0 "" "x")" "$(mknode ro verify 1 "a" "src/x")"
compare_pair validate "$(mknode a work 0 "" "x")" "$(mknode ro verify 1 "a" "")"
compare_pair validate "$(mknode a weird 0 "" "x")" "$(mknode verify verify 1 "a" "")"
compare_pair validate "$(mknode a "" 0 "" "x")" "$(mknode verify verify 1 "a" "")"
compare_pair validate "$(mknode a VERIFY 0 "" "x")" "$(mknode verify verify 1 "a" "")"
compare_pair validate "$(mknode a work 0 "verify" "x")" "$(mknode verify verify 1 "a" "")"
compare_pair validate "$(mknode a work 0 "" "src")" "$(mknode b work 0 "" "src/a.rs")" "$(mknode verify verify 1 "a,b" "")"
compare_pair validate "$(mknode a work 0 "" "src/a/*")" "$(mknode b work 0 "" "src/a/b/*")" "$(mknode verify verify 1 "a,b" "")"
compare_pair validate "$(mknode a work 0 "" "docs/*.md")" "$(mknode b work 0 "" "src/**")" "$(mknode verify verify 1 "a,b" "")"
compare_pair validate "$(mknode a work 0 "" ".")" "$(mknode b work 0 "" "src/x")" "$(mknode verify verify 1 "a,b" "")"
compare_pair validate "$(mknode a work 0 "" "src/**")" "$(mknode b work 1 "" "")" "$(mknode verify verify 1 "a,b" "")"
compare_pair validate "$(mknode a work 0 "" "x")" "$(mknode b work 0 "" "y")" "$(mknode verify verify 1 "a,b" "")"
compare_pair validate
compare_pair layers
compare_pair layers "$(mknode a work 0 "b" "x")" "$(mknode b work 0 "a" "y")" "$(mknode verify verify 1 "a,b" "")"
compare_pair layers "$(mknode a work 0 "a" "x")" "$(mknode verify verify 1 "a" "")"
compare_pair layers "$(mknode a work 0 "zz" "x")" "$(mknode verify verify 1 "a" "")"
compare_pair validate "a|work"
compare_pair validate "a|work|0||x|extra"
compare_pair validate ""
compare_pair layers "bad"
compare_pair normalize
compare_pair overlap a
compare_pair overlap
compare_pair bogus

echo "differential sweep: $((diff_total - diff_fail)) pass, $diff_fail fail, $diff_total total"

if [ "$fail" -ne 0 ]; then
  echo "FAIL"
  exit 1
fi
echo "PASS: rattle binary and Rust twin agree"
