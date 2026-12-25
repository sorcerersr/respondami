#!/usr/bin/env bash
# polyglot.sh — one-command entry point for the polyglot benchmark.
#
# Builds the release binaries and the container image, runs the harness
# in a disposable container, then generates a report on the host.
# Source this file to reuse translate_base_url() in tests.
set -euo pipefail

PINNED_COMMIT="7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f"
IMAGE="respondami-polyglot:1"
DEFAULT_BASE_URL="http://host.containers.internal:8080"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

print_usage() {
    cat <<'EOF'
Usage: polyglot.sh [--help] [options]

Run the polyglot benchmark for Respondami in a Podman container.

Options:
  --bench-dir DIR        Bench checkout (default: $POLYGLOT_BENCH_DIR or
                         ~/polyglot-benchmark). Must be a git checkout at
                         the pinned commit.
  --run-dir DIR          Host run directory (default:
                         ~/.local/share/respondami-polyglot/<timestamp>)
  --provider NAME        openai|llamacpp|rustingstrata (default llamacpp)
  --base-url URL         Model server URL. localhost/127.0.0.1 hosts are
                         rewritten to host.containers.internal (default
                         http://host.containers.internal:8080)
  --model NAME           Model name (autodiscovered for llamacpp/
                         rustingstrata; openai defaults to llama3.2)
  --thinking LEVEL       none|minimal|low|medium|high|xhigh|max (default high)
  --mode MODE            sdd|normal (default sdd)
  --context-window N      Context window for openai generated configs
                         (default 32768; ignored for autodetecting providers)
  --tries N              Attempts per exercise (default 2)
  --wall-min N           Per-try wall-clock limit in minutes (default 30)
  --languages a,b        Only these languages
  --only lang/name       Only this exercise (repeatable)
  --num-tests N          Stop after N exercises
  --seed N               Shuffle seed (default 42)
  --force                Re-run exercises with existing results
  --dry-run              Print the commands that would run, then exit

The container's exit status is propagated when non-zero (a failed host-side report step also fails the script). A report is generated on the
host afterwards (report.md / report.json in the run directory).
EOF
}

# Rewrite a localhost/127.0.0.1 base URL to host.containers.internal,
# preserving scheme, userinfo, port, and path. Host matching is
# case-insensitive and tolerates a trailing dot on the host name.
translate_base_url() {
    local url="$1" prefix="http://" rest
    rest="$url"
    case "$url" in
        *://*) prefix="${url%%://*}://"; rest="${url#*://}" ;;
    esac
    local userinfo="" host_and_rest="$rest"
    case "$rest" in
        *@*) userinfo="${rest%@*}@"; host_and_rest="${rest##*@}" ;;
    esac
    local host="${host_and_rest%%[:/?]*}"
    local lower_host="$(printf '%s' "$host" | tr '[:upper:]' '[:lower:]')"
    lower_host="${lower_host%.}"
    if [[ "$lower_host" == "localhost" || "$lower_host" == "127.0.0.1" ]]; then
        # Replace only the host portion, preserving :port, /path, and
        # any userinfo that preceded it.
        host_and_rest="host.containers.internal${host_and_rest:${#host}}"
    fi
    printf '%s%s%s' "$prefix" "$userinfo" "$host_and_rest"
}

require_tool() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "polyglot.sh: required tool not found: $1" >&2
        exit 1
    fi
}

# Resolve a path to absolute form without requiring the target to
# exist: canonicalize the nearest existing ancestor, then re-append
# the remaining components. Podman requires absolute source paths
# for -v mounts, and relative values would otherwise fail only at
# container launch.
absolutize() {
    local dir="$1" rest=""
    while [[ ! -d "$dir" ]]; do
        rest="/$(basename "$dir")$rest"
        local parent
        parent="$(dirname "$dir")"
        [[ "$parent" == "$dir" ]] && { printf '%s' "$1"; return; }
        dir="$parent"
    done
    printf '%s%s' "$(cd "$dir" && pwd)" "$rest"
}

check_pin() {
    local bench_dir="$1" actual
    actual="$(git -C "$bench_dir" rev-parse HEAD 2>/dev/null || true)"
    if [[ "$actual" != "$PINNED_COMMIT" ]]; then
        echo "polyglot.sh: refusing to run: bench checkout $bench_dir is at '${actual:-not a git repository}', expected pinned commit $PINNED_COMMIT" >&2
        exit 1
    fi
}

print_command() {
    local part
    printf '+ '
    for part in "$@"; do printf '%q ' "$part"; done
    printf '\n'
}

main() {
    local bench_dir="${POLYGLOT_BENCH_DIR:-$HOME/polyglot-benchmark}"
    local run_dir=""
    local base_url="$DEFAULT_BASE_URL"
    local dry_run=0
    local harness_args=()
    local validated_languages=()
    local joined_languages=""
    # Duplicate scalar flags are rejected up front, mirroring both
    # Rust parsers; `--only` is the only repeatable flag.
    local seen_flags=()
    reject_duplicate() {
        local flag="$1"
        # `${arr[@]+...}` guard: expanding an empty array under
        # `set -u` aborts on bash < 4.4 (e.g. macOS bash 3.2).
        for seen in "${seen_flags[@]+"${seen_flags[@]}"}"; do
            if [[ "$seen" == "$flag" ]]; then
                echo "polyglot.sh: duplicate flag: $flag" >&2
                exit 2
            fi
        done
        seen_flags+=("$flag")
    }

    while [[ $# -gt 0 ]]; do
        case "$1" in
            --help|-h|help)
                print_usage
                exit 0
                ;;
            --bench-dir|--run-dir|--base-url)
                [[ $# -ge 2 ]] || { echo "polyglot.sh: $1 requires a value" >&2; exit 2; }
                # A `--`-prefixed token is the next flag, not a
                # value (mirrors the Rust parsers' take_value).
                [[ "$2" != --* ]] || { echo "polyglot.sh: $1 requires a value, got flag: $2" >&2; exit 2; }
                [[ -n "$2" ]] || { echo "polyglot.sh: $1 requires a non-empty value" >&2; exit 2; }
                reject_duplicate "$1"
                case "$1" in
                    --bench-dir) bench_dir="$2" ;;
                    --run-dir) run_dir="$2" ;;
                    --base-url) base_url="$2" ;;
                esac
                shift 2
                ;;
            --dry-run) reject_duplicate "$1"; dry_run=1; shift ;;
            --provider)
                [[ $# -ge 2 ]] || { echo "polyglot.sh: $1 requires a value" >&2; exit 2; }
                # A `--`-prefixed token is the next flag, not a
                # value (mirrors the Rust parsers' take_value).
                [[ "$2" != --* ]] || { echo "polyglot.sh: $1 requires a value, got flag: $2" >&2; exit 2; }
                reject_duplicate "$1"
                case "$2" in
                    openai|llamacpp|rustingstrata) ;;
                    *) echo "polyglot.sh: --provider must be openai, llamacpp, or rustingstrata; got: $2" >&2; exit 2 ;;
                esac
                harness_args+=("$1" "$2")
                shift 2
                ;;
            --model)
                [[ $# -ge 2 ]] || { echo "polyglot.sh: $1 requires a value" >&2; exit 2; }
                # A `--`-prefixed token is the next flag, not a
                # value (mirrors the Rust parsers' take_value).
                [[ "$2" != --* ]] || { echo "polyglot.sh: $1 requires a value, got flag: $2" >&2; exit 2; }
                reject_duplicate "$1"
                [[ -n "$2" ]] || { echo "polyglot.sh: --model requires a non-empty value" >&2; exit 2; }
                harness_args+=("$1" "$2")
                shift 2
                ;;
            --languages)
                [[ $# -ge 2 ]] || { echo "polyglot.sh: $1 requires a value" >&2; exit 2; }
                # A `--`-prefixed token is the next flag, not a
                # value (mirrors the Rust parsers' take_value).
                [[ "$2" != --* ]] || { echo "polyglot.sh: $1 requires a value, got flag: $2" >&2; exit 2; }
                reject_duplicate "$1"
                [[ -n "$2" ]] || { echo "polyglot.sh: --languages requires a non-empty value" >&2; exit 2; }
                # Comma-separated list: validate each token so
                # `python,rust` passes and a typo still fails fast.
                IFS=',' read -ra lang_tokens <<< "$2"
                validated_languages=()
                for token in "${lang_tokens[@]}"; do
                    # Empty tokens (trailing or doubled commas) are
                    # skipped, matching the harness's filter.
                    [[ -n "$token" ]] || continue
                    # Trim leading/trailing whitespace only, matching
                    # the harness: interior whitespace (`py thon`)
                    # must still be rejected here, not after a build.
                    token="${token#"${token%%[![:space:]]*}"}"
                    token="${token%"${token##*[![:space:]]}"}"
                    case "$token" in
                        cpp|go|java|javascript|python|rust) validated_languages+=("$token") ;;
                        *) echo "polyglot.sh: --languages must be a comma-separated list of cpp, go, java, javascript, python, rust; got: $2" >&2; exit 2 ;;
                    esac
                done
                # A value of only commas would validate to empty
                # and forward `--languages ""` — the harness treats
                # that as "all languages", the opposite of an
                # explicitly empty list. Fail fast instead.
                [[ ${#validated_languages[@]} -gt 0 ]] || { echo "polyglot.sh: --languages requires at least one language; got: $2" >&2; exit 2; }
                joined_languages="$(IFS=,; printf '%s' "${validated_languages[*]}")"
                harness_args+=("$1" "$joined_languages")
                shift 2
                ;;
            --tries|--wall-min|--context-window|--num-tests|--seed)
                [[ $# -ge 2 ]] || { echo "polyglot.sh: $1 requires a value" >&2; exit 2; }
                # A `--`-prefixed token is the next flag, not a
                # value (mirrors the Rust parsers' take_value).
                [[ "$2" != --* ]] || { echo "polyglot.sh: $1 requires a value, got flag: $2" >&2; exit 2; }
                reject_duplicate "$1"
                # Validate here: otherwise a typo fails only after
                # the full cargo + podman build. `--wall-min 0`
                # (instant timeout) and any `--seed` are allowed;
                # the other counts must be at least 1. `--wall-min`
                # is also capped at the harness maximum (24*60*365).
                if [[ ! "$2" =~ ^[0-9]+$ ]]; then
                    echo "polyglot.sh: $1 requires a non-negative integer, got: $2" >&2
                    exit 2
                fi
                # Bound the digit count before any arithmetic so a
                # value cannot overflow bash's signed 64-bit
                # comparisons (and leading zeros are parsed as
                # octal without the `10#` prefix). Caps match each
                # flag's accepted range: --seed is a full u64
                # (20 digits, no arithmetic check), --wall-min is
                # at most 527040 (6 digits), the rest are u32.
                case "$1" in
                    --seed) max_digits=20 ;;
                    --wall-min) max_digits=6 ;;
                    *) max_digits=10 ;;
                esac
                # Strip leading zeros before the digit cap so
                # zero-padded values that fit (e.g. --wall-min
                # 0000030) are accepted, matching the harness.
                local digits="$2"
                while [[ "$digits" == 0* && "${#digits}" -gt 1 ]]; do
                    digits="${digits#0}"
                done
                if [[ ${#digits} -gt $max_digits ]]; then
                    echo "polyglot.sh: $1 value is too large: $2" >&2
                    exit 2
                fi
                # --seed has no arithmetic range check, so bound it
                # against u64::MAX by length + lexicographic compare
                # (arithmetic on a 20-digit value would overflow).
                # Strip leading zeros first: zero-padded values that
                # fit in u64 (e.g. 00018446744073709551615) are
                # accepted, matching the harness parser.
                # LC_ALL=C: digit-string comparison must be bytewise,
                # not locale collation.
                if [[ "$1" == "--seed" ]] && {
                    (( ${#digits} > 20 )) ||
                        { (( ${#digits} == 20 )) && ( export LC_ALL=C; [[ "$digits" > 18446744073709551615 ]] ); }
                }; then
                    echo "polyglot.sh: --seed must fit in u64, got: $2" >&2
                    exit 2
                fi
                if [[ "$1" != "--wall-min" && "$1" != "--seed" && 10#"$2" -eq 0 ]]; then
                    echo "polyglot.sh: $1 must be at least 1, got: $2" >&2
                    exit 2
                fi
                if [[ "$1" == "--wall-min" && 10#"$2" -gt $((24 * 60 * 365)) ]]; then
                    echo "polyglot.sh: --wall-min must be at most $((24 * 60 * 365)) minutes, got: $2" >&2
                    exit 2
                fi
                if [[ "$1" == "--tries" && 10#"$2" -gt 10 ]]; then
                    echo "polyglot.sh: --tries must be at most 10, got: $2" >&2
                    exit 2
                fi
                if [[ "$1" == "--context-window" && 10#"$2" -gt 4294967295 ]]; then
                    echo "polyglot.sh: --context-window must fit in u32, got: $2" >&2
                    exit 2
                fi
                harness_args+=("$1" "$2")
                shift 2
                ;;
            --thinking)
                [[ $# -ge 2 ]] || { echo "polyglot.sh: $1 requires a value" >&2; exit 2; }
                # A `--`-prefixed token is the next flag, not a
                # value (mirrors the Rust parsers' take_value).
                [[ "$2" != --* ]] || { echo "polyglot.sh: $1 requires a value, got flag: $2" >&2; exit 2; }
                reject_duplicate "$1"
                case "$2" in
                    none|minimal|low|medium|high|xhigh|max) ;;
                    *) echo "polyglot.sh: --thinking must be one of none, minimal, low, medium, high, xhigh, max; got: $2" >&2; exit 2 ;;
                esac
                harness_args+=("$1" "$2")
                shift 2
                ;;
            --mode)
                [[ $# -ge 2 ]] || { echo "polyglot.sh: $1 requires a value" >&2; exit 2; }
                # A `--`-prefixed token is the next flag, not a
                # value (mirrors the Rust parsers' take_value).
                [[ "$2" != --* ]] || { echo "polyglot.sh: $1 requires a value, got flag: $2" >&2; exit 2; }
                reject_duplicate "$1"
                case "$2" in
                    sdd|normal) ;;
                    *) echo "polyglot.sh: --mode must be sdd or normal; got: $2" >&2; exit 2 ;;
                esac
                harness_args+=("$1" "$2")
                shift 2
                ;;
            --only)
                [[ $# -ge 2 ]] || { echo "polyglot.sh: $1 requires a value" >&2; exit 2; }
                # A `--`-prefixed token is the next flag, not a
                # value (mirrors the Rust parsers' take_value).
                [[ "$2" != --* ]] || { echo "polyglot.sh: $1 requires a value, got flag: $2" >&2; exit 2; }
                # Shape-check here (lang/name) so a malformed value
                # fails before the builds; existence is the
                # harness's job.
                [[ "$2" =~ ^(cpp|go|java|javascript|python|rust)/[A-Za-z0-9_-]+$ ]] || { echo "polyglot.sh: --only must be <language>/<name> (e.g. python/two-fer); got: $2" >&2; exit 2; }
                harness_args+=("$1" "$2")
                shift 2
                ;;
            --force)
                reject_duplicate "$1"
                harness_args+=(--force)
                shift
                ;;
            *)
                echo "polyglot.sh: unknown option: $1" >&2
                print_usage >&2
                exit 2
                ;;
        esac
    done

    if [[ -z "$run_dir" ]]; then
        # PID suffix: second-resolution timestamps collide for two
        # invocations in the same second, sharing resume state.
        run_dir="$HOME/.local/share/respondami-polyglot/$(date -u +%Y%m%dT%H%M%SZ)-$$"
    fi
    bench_dir="$(absolutize "$bench_dir")"
    run_dir="$(absolutize "$run_dir")"
    harness_args+=(--base-url "$(translate_base_url "$base_url")")

    local respondami_commit
    if [[ "$dry_run" -eq 1 ]]; then
        respondami_commit='<respondami HEAD>'
    else
        respondami_commit="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
        # Results are attributed to this commit, but the binaries are
        # built from the working tree: mark a dirty tree so results
        # are not mistaken for a clean checkout of HEAD.
        if [[ -n "$(git -C "$REPO_ROOT" status --porcelain 2>/dev/null)" ]]; then
            respondami_commit="$respondami_commit-dirty"
        fi
    fi

    local podman_args=(
        run --rm
        --add-host=host.containers.internal:host-gateway
        -v "$bench_dir:/bench:ro"
        -v "$run_dir:/run"
    )
    # Forward the API key by name only, and only when it is set.
    if [[ "${RESPONDAMI_API_KEY+x}" == "x" ]]; then
        podman_args+=(-e RESPONDAMI_API_KEY)
    fi
    podman_args+=(
        -e "RESPONDAMI_COMMIT=$respondami_commit"
        -e "BENCH_COMMIT=$PINNED_COMMIT"
        "$IMAGE" polyglot-bench run --bench /bench --run-dir /run
    )
    podman_args+=("${harness_args[@]}")

    # The container is buildpack-deps:jammy (glibc 2.35), so host
    # glibc binaries built here fail to start inside it. Build
    # statically against musl instead; the binaries then run on any
    # Linux regardless of the host's glibc version.
    local target
    case "$(uname -m)" in
        x86_64) target=x86_64-unknown-linux-musl ;;
        aarch64|arm64) target=aarch64-unknown-linux-musl ;;
        *) echo "polyglot.sh: unsupported architecture: $(uname -m)" >&2; exit 1 ;;
    esac

    if [[ "$dry_run" -eq 1 ]]; then
        # Print the build exactly as executed, including the cd wrapper.
        print_command mkdir -p "$run_dir"
        printf '+ (cd %s && cargo build --release --target %s --target-dir %s/target -p respondami -p polyglot-bench)\n' \
            "$REPO_ROOT" "$target" "$REPO_ROOT"
        print_command mkdir -p "$REPO_ROOT/docker/polyglot/bin"
        print_command cp "$REPO_ROOT/target/$target/release/respondami" "$REPO_ROOT/target/$target/release/polyglot-bench" "$REPO_ROOT/docker/polyglot/bin/"
        # The printed cargo build/cp steps are NOT executed in
        # dry-run; a real `podman build` needs bin/ populated first.
        echo "# (dry-run: the cargo build/cp above were only printed; run them before a real podman build)"
        print_command podman build -t "$IMAGE" -f "$REPO_ROOT/docker/polyglot/Dockerfile" "$REPO_ROOT/docker/polyglot"
        print_command podman "${podman_args[@]}"
        exit 0
    fi

    require_tool git
    check_pin "$bench_dir"
    require_tool podman
    require_tool cargo
    require_tool rustup
    rustup target add "$target"

    # C dependencies (aws-lc-sys) need a musl C compiler; fail early
    # with an install hint instead of a cryptic build-script error.
    local cc_bin=""
    local cc_candidate
    local arch="${target%%-*}"
    local musl_triple="${arch}-linux-musl"
    for cc_candidate in "${target}-gcc" "${musl_triple}-gcc" musl-gcc; do
        if command -v "$cc_candidate" >/dev/null 2>&1; then
            cc_bin="$cc_candidate"
            break
        fi
    done
    if [[ -z "$cc_bin" ]]; then
        local distro_id=""
        [[ -r /etc/os-release ]] && distro_id="$(. /etc/os-release && printf '%s' "${ID:-}")"
        case "$distro_id" in
            fedora|rhel|centos|rocky|almalinux)
                echo "polyglot.sh: no musl C compiler found; install one with: sudo dnf install -y musl-tools" >&2 ;;
            debian|ubuntu|pop|mint)
                echo "polyglot.sh: no musl C compiler found; install one with: sudo apt-get install -y musl-tools" >&2 ;;
            arch|manjaro)
                echo "polyglot.sh: no musl C compiler found; install one with: sudo pacman -S musl" >&2 ;;
            *)
                echo "polyglot.sh: no musl C compiler found; install ${target}-gcc or musl-gcc for your distro" >&2 ;;
        esac
        exit 1
    fi
    local target_env="${target//-/_}"
    export "CC_${target_env}=$cc_bin"
    if command -v "${musl_triple}-ar" >/dev/null 2>&1; then
        export "AR_${target_env}=${musl_triple}-ar"
    elif command -v musl-ar >/dev/null 2>&1; then
        export "AR_${target_env}=musl-ar"
    fi

    mkdir -p "$run_dir"

    (cd "$REPO_ROOT" && cargo build --release --target "$target" --target-dir "$REPO_ROOT/target" -p respondami -p polyglot-bench)
    mkdir -p "$REPO_ROOT/docker/polyglot/bin"
    cp "$REPO_ROOT/target/$target/release/respondami" "$REPO_ROOT/target/$target/release/polyglot-bench" \
        "$REPO_ROOT/docker/polyglot/bin/"

    podman build -t "$IMAGE" -f "$REPO_ROOT/docker/polyglot/Dockerfile" "$REPO_ROOT/docker/polyglot"

    set +e
    podman "${podman_args[@]}"
    local container_status
    container_status=$?
    set -e

    # The report is generated on the host either way; a failure of
    # either the container run or the report step fails the script,
    # so a run that produced no valid results cannot look green.
    set +e
    "$REPO_ROOT/target/$target/release/polyglot-bench" report --run-dir "$run_dir"
    local report_status
    report_status=$?
    set -e
    if [[ "$container_status" -ne 0 ]]; then
        exit "$container_status"
    fi
    exit "$report_status"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
