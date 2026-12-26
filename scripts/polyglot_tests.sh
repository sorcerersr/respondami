#!/usr/bin/env bash
# Tests for scripts/polyglot.sh that run without podman.
# Covers: --help, wrong-pin refusal, base-URL translation, flag pass-through.
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
POLYGLOT="$SCRIPT_DIR/polyglot.sh"
failures=0

pass() { echo "ok - $1"; }
fail() { echo "FAIL - $1" >&2; failures=$((failures + 1)); }

assert_contains() { # name haystack needle
    if [[ "$2" == *"$3"* ]]; then pass "$1"; else fail "$1 (missing: $3)"; fi
}

# --help exits 0 and lists the harness flags.
help_out="$("$POLYGLOT" --help 2>&1)"
help_status=$?
if [[ "$help_status" -eq 0 ]]; then pass "--help exits 0"; else fail "--help exits 0 (got $help_status)"; fi
for flag in --provider --base-url --model --thinking --mode --context-window --tries --wall-min --languages --only --num-tests --seed --force; do
    assert_contains "--help lists $flag" "$help_out" "$flag"
done

# Unknown option is rejected.
if "$POLYGLOT" --bogus >/dev/null 2>&1; then
    fail "unknown option rejected"
else
    pass "unknown option rejected"
fi

# Duplicate scalar flags are rejected before any build; `--only` is
# the only repeatable flag, proven via --dry-run output (a bare
# invocation could otherwise run a real benchmark).
if "$POLYGLOT" --bench-dir /tmp/a --bench-dir /tmp/b >/dev/null 2>&1; then
    fail "duplicate --bench-dir rejected"
else
    pass "duplicate --bench-dir rejected"
fi
if "$POLYGLOT" --mode normal --mode sdd >/dev/null 2>&1; then
    fail "duplicate --mode rejected"
else
    pass "duplicate --mode rejected"
fi
only_out="$("$POLYGLOT" --dry-run --only python/two-fer --only go/wordy 2>&1)"
if [[ "$only_out" == *"--only python/two-fer"* && "$only_out" == *"--only go/wordy"* ]]; then
    pass "repeated --only passes both through"
else
    fail "repeated --only passes both through"
fi

# Empty path/URL flag values are rejected at parse time.
if "$POLYGLOT" --dry-run --base-url "" >/dev/null 2>&1; then
    fail "empty --base-url rejected"
else
    pass "empty --base-url rejected"
fi
if "$POLYGLOT" --dry-run --bench-dir "" >/dev/null 2>&1; then
    fail "empty --bench-dir rejected"
else
    pass "empty --bench-dir rejected"
fi

# Comma-separated --languages is forwarded; a bad token is rejected.
lang_out="$("$POLYGLOT" --dry-run --languages python,rust 2>&1)"
if [[ "$lang_out" == *"python\\,rust"* ]]; then
    pass "comma-separated --languages passes through"
else
    fail "comma-separated --languages passes through"
fi

# Numeric/enum flags are validated at parse time, before any build.
for bad in "--tries abc" "--tries 0" "--tries 11" "--wall-min -1" "--num-tests 0" "--context-window 0" "--context-window 4294967296" "--seed -3" "--seed 18446744073709551616" "--seed 99999999999999999999" "--thinking extreme" "--mode chaos" "--provider ollama" "--wall-min 525601" "--tries 99999999999999999999" "--languages pythom" "--languages ," "--only python" "--only pythom/two-fer" "--only python/two fer" "--only python//two-fer" "--only /two-fer" "--only python/"; do
    if "$POLYGLOT" --dry-run $bad >/dev/null 2>&1; then
        fail "invalid flag rejected: $bad"
    else
        pass "invalid flag rejected: $bad"
    fi
done
if "$POLYGLOT" --dry-run --wall-min 0 --seed 0 --tries 1 >/dev/null 2>&1; then
    pass "--wall-min 0 and --seed 0 accepted"
else
    fail "--wall-min 0 and --seed 0 accepted"
fi
if "$POLYGLOT" --dry-run --tries 007 --wall-min 030 --seed 08 >/dev/null 2>&1; then
    pass "leading-zero counts accepted as base 10"
else
    fail "leading-zero counts accepted as base 10"
fi

# Dry-run prints the image build from the repo root and the
# host-side harness build plus the host-side harness run.
dry_out="$("$POLYGLOT" --dry-run 2>&1)"
repo_root="$(cd "$SCRIPT_DIR/.." && pwd)"
if [[ "$dry_out" == *"podman build"*"docker/polyglot/Dockerfile"*"$repo_root"* ]] &&
   [[ "$dry_out" == *"cargo build --release -p polyglot-bench"* ]] &&
   [[ "$dry_out" == *"polyglot-bench"*"run"*"--bench"*"--run-dir"*"--image respondami-polyglot:1"* ]] &&
   [[ "$dry_out" != *"podman run"* ]]; then
    pass "dry-run prints image build, host harness build and run"
else
    fail "dry-run prints image build, host harness build and run"
fi

# The harness inherits RESPONDAMI_API_KEY from its own environment
# and forwards it by value into agent containers only, so the
# script never prints it into a `podman run` command.
key_out="$(RESPONDAMI_API_KEY=testkey "$POLYGLOT" --dry-run 2>&1)"
if [[ "$key_out" != *"RESPONDAMI_API_KEY=testkey"* ]] && [[ "$key_out" != *"podman run"* ]]; then
    pass "dry-run never prints the API key into a podman command"
else
    fail "dry-run never prints the API key into a podman command"
fi

# Wrong-pin refusal: a git repo at any other commit exits non-zero
# before any build, naming the pinned commit.
wrong_pin_dir="$(mktemp -d)"
git -C "$wrong_pin_dir" init -q
git -C "$wrong_pin_dir" config user.email test@example.com
git -C "$wrong_pin_dir" config user.name test
git -C "$wrong_pin_dir" commit -q --allow-empty -m init
pin_out="$("$POLYGLOT" --bench-dir "$wrong_pin_dir" 2>&1)"
pin_status=$?
if [[ "$pin_status" -ne 0 ]]; then pass "wrong-pin exits non-zero"; else fail "wrong-pin exits non-zero"; fi
assert_contains "wrong-pin message names pinned commit" "$pin_out" "7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f"
assert_contains "wrong-pin message says refusing" "$pin_out" "refusing to run"
rm -rf "$wrong_pin_dir"

# Base-URL translation via --dry-run (no podman needed).
localhost_out="$("$POLYGLOT" --dry-run --base-url http://localhost:8080 2>&1)"
assert_contains "localhost rewritten" "$localhost_out" "http://host.containers.internal:8080"
if [[ "$localhost_out" == *"--base-url http://localhost:8080"* ]]; then
    fail "localhost URL not left untranslated"
else
    pass "localhost URL not left untranslated"
fi

loopback_out="$("$POLYGLOT" --dry-run --base-url http://127.0.0.1:9000/v1 2>&1)"
assert_contains "127.0.0.1 rewritten, port+path preserved" "$loopback_out" "http://host.containers.internal:9000/v1"

default_out="$(RESPONDAMI_API_KEY=dummy "$POLYGLOT" --dry-run 2>&1)"
assert_contains "default base URL is host.containers.internal:8080" "$default_out" "http://host.containers.internal:8080"
assert_contains "dry-run runs the harness on the host" "$default_out" "$repo_root/target/release/polyglot-bench"
assert_contains "dry-run passes the bench dir to the harness" "$default_out" "--bench"
if [[ "$default_out" == *"podman run"* || "$default_out" == *"/bench:ro"* ]]; then
    fail "dry-run never runs the harness inside a container"
else
    pass "dry-run never runs the harness inside a container"
fi
unset RESPONDAMI_API_KEY

# Pass-through flags reach the harness run command.
pass_out="$("$POLYGLOT" --dry-run --provider openai --mode normal --only python/two-fer --tries 1 --seed 7 2>&1)"
assert_contains "pass-through --provider" "$pass_out" "--provider openai"
assert_contains "pass-through --mode" "$pass_out" "--mode normal"
assert_contains "pass-through --only" "$pass_out" "--only python/two-fer"
assert_contains "pass-through --tries" "$pass_out" "--tries 1"
assert_contains "pass-through --seed" "$pass_out" "--seed 7"
assert_contains "pass-through --context-window" "$("$POLYGLOT" --dry-run --context-window 131072 2>&1)" "--context-window 131072"

# --image overrides both the build tag and the harness --image.
image_out="$("$POLYGLOT" --dry-run --image custom/img:2 2>&1)"
assert_contains "--image in podman build" "$image_out" "podman build -t custom/img:2"
assert_contains "--image in harness run" "$image_out" "--image custom/img:2"

# Relative --run-dir/--bench-dir are absolutized for the harness
# invocation (the harness canonicalizes and mounts these paths).
rel_root="$(mktemp -d)"
rel_out="$(cd "$rel_root" && "$POLYGLOT" --dry-run --bench-dir rel-bench --run-dir rel-run/nested 2>&1)"
assert_contains "relative bench-dir absolutized" "$rel_out" "--bench $rel_root/rel-bench"
assert_contains "relative run-dir absolutized" "$rel_out" "--run-dir $rel_root/rel-run/nested"
rm -rf "$rel_root"

# translate_base_url unit checks (sourced).
source "$POLYGLOT"
if [[ "$(translate_base_url 'https://example.com:443/x')" == "https://example.com:443/x" ]]; then
    pass "non-localhost URL untouched"
else
    fail "non-localhost URL untouched"
fi
if [[ "$(translate_base_url 'localhost:1234')" == "http://host.containers.internal:1234" ]]; then
    pass "scheme-less localhost rewritten with http scheme"
else
    fail "scheme-less localhost rewritten"
fi
if [[ "$(translate_base_url 'http://user:p@ss@127.0.0.1:8080/v1')" == "http://user:p@ss@host.containers.internal:8080/v1" ]]; then
    pass "userinfo with @ in password preserved"
else
    fail "userinfo with @ in password preserved"
fi

if [[ "$failures" -ne 0 ]]; then
    echo "$failures test(s) failed" >&2
    exit 1
fi
echo "all polyglot.sh tests passed"
