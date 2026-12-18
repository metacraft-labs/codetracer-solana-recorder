#!/usr/bin/env bash
# Verify that the SBF-toolchain tests FAIL LOUDLY when `cargo-build-sbf` is
# absent, and that the same tests run and pass when it is present.
#
# This is the automated arm of `test_an_absent_toolchain_fails_loudly`. It
# guards against a silent self-pass: a test that notices a missing
# prerequisite, returns early, and is counted as PASSED. It also avoids the
# usual ways a harness reports a state it never reached; each one is named
# inline below where the script defends against it.
#
# Subjects: the already-built test executables of
#   * tests/test_source_level_fidelity.rs (every test needs the toolchain:
#     `build_and_record` and `unmapped_helper_exit_preserves_call_stack_and_post_store_locals`
#     each panic "missing prerequisite: `cargo-build-sbf` is not on PATH"), and
#   * tests/test_dev_shell_toolchains.rs (`cargo_build_sbf_succeeds_in_the_dev_shell_environment`
#     panics the same way; `host_cargo_build_does_not_link_with_bundled_rust_lld`
#     needs only the host cargo and is DECLARED toolchain-independent below).
# They are located through cargo's JSON messages, so the script runs exactly the
# binaries `cargo test --locked` built.
#
# What the arm proves
# -------------------
# ABSENT arm. Each executable runs, with no test filter, under a shadow PATH in
# which every directory holding `cargo-build-sbf` is replaced by a directory of
# symlinks to everything else in it (so cargo, cc and the rest stay reachable).
# It must:
#   * exit non-zero;
#   * report "0 ignored" and "0 filtered out" in its libtest summary;
#   * fail at least one test;
#   * pass EXACTLY the tests declared toolchain-independent (none for
#     test_source_level_fidelity). Any other pass is a silent self-pass;
#   * attribute EVERY failure: each panic in each failed test's captured output
#     must be "missing prerequisite: `cargo-build-sbf` ...". Any other failure
#     kind (a PoisonError from SBF_BUILD_LOCK, a different panic, a failure with
#     no panic) is red, and the test and its output are printed;
#   * fail the NAMED control test of that executable (next paragraph).
#
# CONTROL arm. With the real PATH, the same executable runs exactly one named
# toolchain-needing test with `--exact`, and it must exit 0 with "1 passed;
# 0 failed; 0 ignored". `--exact` on a name that matches nothing exits 0 with
# "0 passed", so the count is what is asserted.
# The same test name failing in ABSENT and passing in CONTROL, with PATH the
# only difference between the two runs, is what attributes the failure to the
# toolchain; and the pass shows the suite does work when the toolchain is there.
#   * test_dev_shell_toolchains: cargo_build_sbf_succeeds_in_the_dev_shell_environment
#   * test_source_level_fidelity: local_a_is_read_from_its_stack_slot. It goes
#     through `build_and_record` via `recording()` (ONE SBF build; tests that
#     also use `recording_keeping_copies()` or re-record the deploy copy cost
#     two), and its assertion is a positive, exact equality over recorded
#     values, so its pass cannot be an empty recording.
#
# Anti-vacuity guards
#   * Precondition: `cargo-build-sbf` must be on the current PATH. If it is not,
#     the CONTROL cannot run and the ABSENT arm would prove nothing, so the
#     script FAILS (exit 1). It never skips.
#   * Under the shadow PATH, `command -v cargo-build-sbf` must fail AND no PATH
#     entry may hold a regular file named `cargo-build-sbf` (the predicate the
#     tests' own `find_on_path` applies, `is_file()`). Otherwise the ABSENT arm
#     would be an arm with the toolchain present (assert the premise).
#   * Every libtest count is cross-checked: "running N tests" against
#     passed+failed, the per-test result lines against the summary, the failure
#     sections and the closing "failures:" list against the failed set.
#     Otherwise a filter that matched nothing on both sides would agree with
#     itself.
#   * Logs are read as bytes with replacement decoding, so a NUL or an invalid
#     byte in a test's output cannot kill the parser, and each rc is taken on
#     the line after the command.
#   * test_dev_shell_toolchains is compiled only for x86_64-linux
#     (`#![cfg(...)]`). On any other host the script asserts that binary holds
#     ZERO tests and prints "NOT RUN" for it, never counting it as passed.
#     If that cfg is widened, this assertion turns red and the arm must be
#     extended, rather than silently running nothing.
#
# The falsifying mutations (each must turn this script RED; run once building
# is allowed, then restore):
#   M1  tests/test_dev_shell_toolchains.rs: replace the prerequisite
#       `.unwrap_or_else(|| panic!("missing prerequisite: ..."))` with
#       `let Some(cargo_build_sbf) = find_on_path("cargo-build-sbf") else { return; };`
#       Expected: ABSENT arm red, "passed without cargo-build-sbf:
#       cargo_build_sbf_succeeds_in_the_dev_shell_environment" and "control test
#       ... is not among the failures".
#   M2  tests/test_source_level_fidelity.rs, `unmapped_helper_exit_preserves_call_stack_and_post_store_locals`:
#       the same rewrite of its `panic!` into an early `return`. Expected: ABSENT
#       arm red, "passed without cargo-build-sbf: unmapped_helper_...".
#   M3  tests/test_source_level_fidelity.rs, `build_and_record`: its `panic!`
#       cannot become a bare `return` (the function returns a `Recording`), so
#       its silent-self-pass form is the guard a test would grow instead: put
#       `if find_on_path("cargo-build-sbf").is_none() { return; }` first in
#       `local_a_is_read_from_its_stack_slot`. Expected: ABSENT arm red, "passed
#       without cargo-build-sbf" and "control test ... is not among the
#       failures".
#   M4  (the failure-kind half; each half of the check is falsified
#       separately) in
#       `build_and_record`, take `SBF_BUILD_LOCK.lock().unwrap()` BEFORE the
#       `find_on_path` check. Expected: ABSENT arm red, "not attributed to the
#       missing toolchain" naming PoisonError for the tests that take the lock
#       after the first one has panicked holding it.
#   M5  (the CONTROL half) misspell a control test name below. Expected:
#       CONTROL arm red, "0 passed".
#
# Wire-up: `just test` runs this after `cargo test --locked` (so locating the
# executables is a no-op rebuild), and `just verify-absent-toolchain` runs it
# alone. Run it inside the repo's dev shell (`nix develop`).
#
# Exit codes:
#   0  all assertions held
#   1  an assertion failed, or a precondition of the arm did not hold (the
#      failing check is printed to stderr)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

TOOL="cargo-build-sbf"

FIDELITY_TEST="test_source_level_fidelity"
FIDELITY_CONTROL="local_a_is_read_from_its_stack_slot"
# Tests of this executable that may pass without the toolchain: none.
FIDELITY_TOOLCHAIN_INDEPENDENT=""

DEV_SHELL_TEST="test_dev_shell_toolchains"
DEV_SHELL_CONTROL="cargo_build_sbf_succeeds_in_the_dev_shell_environment"
# Needs only the host cargo; it is EXPECTED to pass in the ABSENT arm. A test
# added to that file which passes without the toolchain turns this script red
# until it is listed here, which is the loud direction.
DEV_SHELL_TOOLCHAIN_INDEPENDENT="host_cargo_build_does_not_link_with_bundled_rust_lld"

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/verify-absent-toolchain.XXXXXX")"
cleanup() {
  rm -rf -- "${WORK_DIR}"
}
trap cleanup EXIT
# Without these, bash does not run the EXIT trap when it is killed.
trap 'exit 130' INT
trap 'exit 143' TERM

# The dev shell names its python (flake.nix: SOLANA_CI_PYTHON); fall back to a
# python3 on PATH, and fail if there is neither.
PYTHON="${SOLANA_CI_PYTHON:-}"
if [[ -z "${PYTHON}" ]]; then
  PYTHON="$(command -v python3 || true)"
fi
[[ -n "${PYTHON}" && -x "${PYTHON}" ]] \
  || fail "no python: neither \$SOLANA_CI_PYTHON (set by the dev shell) nor python3 on PATH"

# One parser for every libtest log and for cargo's JSON messages.
PARSER="$(cat <<'PY'
import json
import re
import sys

PREREQ = "missing prerequisite: `cargo-build-sbf`"


def read(path):
    # Bytes, replacement-decoded: a NUL or a stray byte must not blind or
    # kill the parser.
    with open(path, "rb") as f:
        return f.read().decode("utf-8", "replace")


def die(msg, log_text=None, tail=60):
    print("FAIL: " + msg, file=sys.stderr)
    if log_text is not None:
        lines = log_text.splitlines()
        print("----- last %d line(s) of the run -----" % min(tail, len(lines)), file=sys.stderr)
        for line in lines[-tail:]:
            print(line, file=sys.stderr)
        print("--------------------------------------", file=sys.stderr)
    sys.exit(1)


SUMMARY = re.compile(
    r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; "
    r"(\d+) measured; (\d+) filtered out;",
    re.M,
)
RUNNING = re.compile(r"^running (\d+) tests?$", re.M)
RESULT = re.compile(r"^test (\S+) \.\.\. (ok|FAILED|ignored)\b", re.M)
SECTION = re.compile(r"^---- (\S+) std(?:out|err) ----$", re.M)
FAILURES_HDR = re.compile(r"^failures:$", re.M)
PANIC = re.compile(r"^thread '([^']*)'(?: \(\d+\))? panicked at (.+):$")


def parse(text, label):
    summaries = SUMMARY.findall(text)
    if len(summaries) != 1:
        die("%s: expected exactly one libtest summary line, found %d"
            % (label, len(summaries)), text)
    _, passed, failed, ignored, _measured, filtered = summaries[0]
    passed, failed, ignored, filtered = map(int, (passed, failed, ignored, filtered))
    running = RUNNING.findall(text)
    if len(running) != 1:
        die("%s: expected exactly one 'running N tests' line, found %d"
            % (label, len(running)), text)
    results = {}
    for name, verdict in RESULT.findall(text):
        if name in results:
            die("%s: test %s reported twice" % (label, name), text)
        results[name] = verdict
    by = {v: sorted(n for n, x in results.items() if x == v)
          for v in ("ok", "FAILED", "ignored")}
    # Cross-check every count against an independent reading of the log.
    if int(running[0]) != passed + failed + ignored:
        die("%s: 'running %s tests' but the summary counts %d passed + %d failed "
            "+ %d ignored" % (label, running[0], passed, failed, ignored), text)
    if (len(by["ok"]), len(by["FAILED"]), len(by["ignored"])) != (passed, failed, ignored):
        die("%s: per-test result lines (%d ok, %d FAILED, %d ignored) disagree with "
            "the summary (%d passed, %d failed, %d ignored)"
            % (label, len(by["ok"]), len(by["FAILED"]), len(by["ignored"]),
               passed, failed, ignored), text)
    return dict(passed=passed, failed=failed, ignored=ignored,
                filtered=filtered, by=by)


def failure_sections(text, label, failed_names):
    """Map each failed test to its captured output, and check the sections
    and the closing 'failures:' list name exactly the failed set."""
    headers = list(FAILURES_HDR.finditer(text))
    if len(headers) != 2:
        die("%s: expected two 'failures:' headers (the captured output, then the "
            "list), found %d" % (label, len(headers)), text)
    body = text[headers[0].end():headers[1].start()]
    listing = text[headers[1].end():]
    listing = listing[:listing.find("test result:")]
    listed = sorted(l.strip() for l in listing.splitlines() if l.strip())
    if listed != failed_names:
        die("%s: the closing failures list %s is not the failed set %s"
            % (label, listed, failed_names), text)
    marks = list(SECTION.finditer(body))
    sections = {}
    for i, m in enumerate(marks):
        end = marks[i + 1].start() if i + 1 < len(marks) else len(body)
        sections.setdefault(m.group(1), []).append(body[m.end():end])
    if sorted(sections) != failed_names:
        die("%s: captured-output sections %s are not the failed set %s"
            % (label, sorted(sections), failed_names), text)
    return {n: "".join(parts) for n, parts in sections.items()}


def attribute(name, output):
    """None when every panic in the test's output is the prerequisite panic;
    otherwise a description of what it failed with."""
    lines = output.splitlines()
    panics = []
    for i, line in enumerate(lines):
        m = PANIC.match(line)
        if m:
            message = lines[i + 1] if i + 1 < len(lines) else ""
            panics.append((m.group(2), message))
    if not panics:
        return "no panic in its captured output"
    bad = [(where, msg) for where, msg in panics if not msg.startswith(PREREQ)]
    if not bad:
        return None
    where, msg = bad[0]
    kind = "PoisonError (a lock poisoned by an earlier test)" if "PoisonError" in msg else "a different panic"
    return "%s at %s: %s" % (kind, where, msg)


def mode_absent(log, rc, label, control, allowed):
    text = read(log)
    rc = int(rc)
    allowed = sorted(a for a in allowed.split() if a)
    r = parse(text, label)
    print("%s ABSENT: rc=%d, %d passed, %d failed, %d ignored, %d filtered out"
          % (label, rc, r["passed"], r["failed"], r["ignored"], r["filtered"]))
    if rc == 0:
        die("%s: exited 0 with %s absent from PATH" % (label, "cargo-build-sbf"), text)
    if r["ignored"] != 0:
        die("%s: %d test(s) ignored without the toolchain (%s); an ignore is not a "
            "loud failure" % (label, r["ignored"], ", ".join(r["by"]["ignored"])), text)
    if r["filtered"] != 0:
        die("%s: %d test(s) filtered out, but the ABSENT arm runs with no filter"
            % (label, r["filtered"]), text)
    if r["failed"] < 1:
        die("%s: no test failed with cargo-build-sbf absent" % label, text)
    if r["by"]["ok"] != allowed:
        unexpected = sorted(set(r["by"]["ok"]) - set(allowed))
        missing = sorted(set(allowed) - set(r["by"]["ok"]))
        msg = "%s: the passing set %s is not the declared toolchain-independent set %s" % (
            label, r["by"]["ok"], allowed)
        if unexpected:
            msg += "; passed without cargo-build-sbf: %s (a silent self-pass)" % ", ".join(unexpected)
        if missing:
            msg += "; declared toolchain-independent but did not pass: %s" % ", ".join(missing)
        die(msg, text)
    if control not in r["by"]["FAILED"]:
        die("%s: control test %s is not among the failures %s"
            % (label, control, r["by"]["FAILED"]), text)
    sections = failure_sections(text, label, r["by"]["FAILED"])
    bad = []
    for name in r["by"]["FAILED"]:
        why = attribute(name, sections[name])
        if why is None:
            print("ok: %s failed naming %s" % (name, PREREQ))
        else:
            bad.append(name)
            print("FAIL: %s: %s failed, not attributed to the missing toolchain: %s"
                  % (label, name, why), file=sys.stderr)
            print("----- %s captured output -----" % name, file=sys.stderr)
            print(sections[name].strip("\n"), file=sys.stderr)
            print("------------------------------", file=sys.stderr)
    if bad:
        die("%s: %d of %d failure(s) are not the prerequisite failure: %s"
            % (label, len(bad), r["failed"], ", ".join(bad)))
    print("ok: %s ABSENT arm: %d failure(s), each naming %s; control %s among them"
          % (label, r["failed"], PREREQ, control))


def mode_control(log, rc, label, control):
    text = read(log)
    rc = int(rc)
    r = parse(text, label)
    print("%s CONTROL: rc=%d, %d passed, %d failed, %d ignored"
          % (label, rc, r["passed"], r["failed"], r["ignored"]))
    if rc != 0 or (r["passed"], r["failed"], r["ignored"]) != (1, 0, 0) or r["by"]["ok"] != [control]:
        die("%s: control %s did not run and pass with cargo-build-sbf on PATH "
            "(need rc 0 and exactly '1 passed; 0 failed; 0 ignored' naming it)"
            % (label, control), text)
    print("ok: %s CONTROL arm: %s ran and passed" % (label, control))


def mode_empty(log, rc, label):
    text = read(log)
    tests = re.findall(r"^(\S+): test$", text, re.M)
    if int(rc) != 0 or tests or not re.search(r"^0 tests, 0 benchmarks$", text, re.M):
        die("%s: expected an empty test binary on this host (its #![cfg] limits it to "
            "x86_64-linux), but it lists %s; extend this arm to cover them"
            % (label, tests or "no '0 tests' line"), text)


def mode_executables(messages, *names):
    found = {n: set() for n in names}
    with open(messages, "rb") as f:
        for raw in f:
            raw = raw.strip()
            if not raw.startswith(b"{"):
                continue
            msg = json.loads(raw.decode("utf-8", "replace"))
            if msg.get("reason") != "compiler-artifact":
                continue
            target = msg.get("target") or {}
            if target.get("name") in found and "test" in (target.get("kind") or []) \
                    and (msg.get("profile") or {}).get("test") and msg.get("executable"):
                found[target["name"]].add(msg["executable"])
    for n in names:
        if len(found[n]) != 1:
            die("cargo reported %d test executable(s) for --test %s: %s"
                % (len(found[n]), n, sorted(found[n])))
        print(found[n].pop())


MODES = {"absent": mode_absent, "control": mode_control,
         "empty": mode_empty, "executables": mode_executables}
MODES[sys.argv[1]](*sys.argv[2:])
PY
)"

py() {
  "${PYTHON}" -I -c "${PARSER}" "$@"
}

# Run a test executable the way `cargo test` does (cwd = the package root),
# with a deterministic libtest output format, and record its rc on the line
# after the command. Captured output is kept,
# so RUST_TEST_NOCAPTURE is removed; RUST_BACKTRACE=0 keeps a panic to its
# two-line form.
# run_test <path-value> <log> <rc-file> <executable> [libtest args...]
run_test() {
  local path_value="$1" log="$2" rc_file="$3" exe="$4"
  shift 4
  local rc=0
  ( cd "${REPO_ROOT}" &&
    env -u RUST_TEST_NOCAPTURE RUST_BACKTRACE=0 PATH="${path_value}" \
      "${exe}" --format pretty --color never "$@" ) > "${log}" 2>&1 || rc=$?
  printf '%s' "${rc}" > "${rc_file}"
}

# Split a PATH value into entries the way Rust's `std::env::split_paths` does:
# a trailing ':' is a trailing empty entry (the appended ':' keeps it, because
# `read -a` drops one trailing empty field). Result in the array SPLIT_PATH.
split_path() {
  IFS=':' read -r -a SPLIT_PATH <<< "$1:"
}

# The directory a PATH entry names for a process whose cwd is the package root
# (where cargo, and run_test below, run the tests): an empty entry is the
# current directory, and a relative one is relative to it.
entry_dir() {
  local dir="${1:-.}"
  [[ "${dir}" == /* ]] || dir="${REPO_ROOT}/${dir}"
  printf '%s' "${dir}"
}

# The tests' own predicate (`find_on_path`: `dir.join(tool).is_file()` over
# `split_paths(PATH)`). Prints every hit; returns 0 when there is at least one.
tool_files_on() {
  local found=1 entry dir
  split_path "$1"
  for entry in "${SPLIT_PATH[@]}"; do
    dir="$(entry_dir "${entry}")"
    if [[ -f "${dir}/${TOOL}" ]]; then
      echo "${dir}/${TOOL}"
      found=0
    fi
  done
  return "${found}"
}

# ---------------------------------------------------------------------------
# Locate the test executables
# ---------------------------------------------------------------------------

MESSAGES="${WORK_DIR}/cargo-messages.json"
( cd "${REPO_ROOT}" &&
  cargo test --locked --no-run --message-format=json \
    --test "${FIDELITY_TEST}" --test "${DEV_SHELL_TEST}" ) > "${MESSAGES}" \
  || fail "cargo test --no-run could not build or locate ${FIDELITY_TEST} / ${DEV_SHELL_TEST}"

mapfile -t EXES < <(py executables "${MESSAGES}" "${FIDELITY_TEST}" "${DEV_SHELL_TEST}")
[[ "${#EXES[@]}" -eq 2 ]] || fail "could not locate both test executables"
FIDELITY_EXE="${EXES[0]}"
DEV_SHELL_EXE="${EXES[1]}"
for exe in "${FIDELITY_EXE}" "${DEV_SHELL_EXE}"; do
  [[ -f "${exe}" && -x "${exe}" ]] || fail "test executable ${exe} is missing or not executable"
  echo "ok: located ${exe}"
done

if [[ "$(uname -s)" == "Linux" && "$(uname -m)" == "x86_64" ]]; then
  DEV_SHELL_ARMED=1
else
  DEV_SHELL_ARMED=0
fi

# ---------------------------------------------------------------------------
# Precondition: the toolchain is present, so the CONTROL can run
# ---------------------------------------------------------------------------

ORIG_PATH="${PATH}"
if ! REAL_TOOL="$(command -v "${TOOL}")" || ! tool_files_on "${ORIG_PATH}" > /dev/null; then
  fail "precondition: ${TOOL} is not on PATH, so the CONTROL arm cannot run and the" \
    "ABSENT arm would prove nothing. Run this inside the repo's dev shell (\`nix develop\`)," \
    "which provides it."
fi
echo "ok: precondition: ${TOOL} on PATH at ${REAL_TOOL}"

# ---------------------------------------------------------------------------
# The shadow PATH: every entry holding the tool becomes a directory of
# symlinks to everything else in it
# ---------------------------------------------------------------------------

SHADOW_ENTRIES=()
shadowed=0
index=0
split_path "${ORIG_PATH}"
for entry in "${SPLIT_PATH[@]}"; do
  index=$((index + 1))
  dir="$(entry_dir "${entry}")"
  replacement="${entry}"
  # Any kind of entry named like the tool, a dangling link included, takes the
  # directory out; the predicate the tests apply is narrower (`is_file()`).
  if [[ -e "${dir}/${TOOL}" || -L "${dir}/${TOOL}" ]]; then
    abs_dir="$(cd "${dir}" && pwd)" || fail "cannot enter PATH entry ${dir}"
    replacement="${WORK_DIR}/shadow-${index}"
    mkdir "${replacement}"
    # Every entry, dotfiles included (a Nix wrapper's `.<name>-wrapped` sits
    # beside it), except the tool.
    members=()
    while IFS= read -r -d '' member; do
      members+=("${member}")
    done < <(shopt -s nullglob dotglob; printf '%s\0' "${abs_dir}"/*)
    for member in "${members[@]}"; do
      [[ -n "${member}" ]] || continue
      name="${member##*/}"
      [[ "${name}" == "${TOOL}" ]] && continue
      ln -s "${member}" "${replacement}/${name}"
    done
    shadowed=$((shadowed + 1))
    echo "ok: shadowed ${abs_dir} (${#members[@]} entries, all but ${TOOL} linked) with ${replacement}"
  fi
  SHADOW_ENTRIES+=("${replacement}")
done
[[ "${shadowed}" -ge 1 ]] || fail "no PATH entry holds ${TOOL}, yet command -v found ${REAL_TOOL}"
SHADOW_PATH="$(IFS=':'; printf '%s' "${SHADOW_ENTRIES[*]}")"

# Anti-vacuity: the premise of the ABSENT arm, asserted in-arm, by both
# the shell's lookup and the tests' own predicate.
if leaked="$(env -u BASH_ENV PATH="${SHADOW_PATH}" "${BASH}" --norc --noprofile -c "command -v ${TOOL}")"; then
  fail "anti-vacuity: ${TOOL} is still found under the shadow PATH, at ${leaked}"
fi
if leaked="$(tool_files_on "${SHADOW_PATH}")"; then
  fail "anti-vacuity: a PATH entry still holds ${TOOL} under the shadow PATH: ${leaked}"
fi
echo "ok: ${TOOL} is not reachable under the shadow PATH (${shadowed} entr(y/ies) shadowed)"

# ---------------------------------------------------------------------------
# ABSENT arm
# ---------------------------------------------------------------------------

run_test "${SHADOW_PATH}" "${WORK_DIR}/fidelity-absent.log" "${WORK_DIR}/fidelity-absent.rc" \
  "${FIDELITY_EXE}"
py absent "${WORK_DIR}/fidelity-absent.log" "$(cat "${WORK_DIR}/fidelity-absent.rc")" \
  "${FIDELITY_TEST}" "${FIDELITY_CONTROL}" "${FIDELITY_TOOLCHAIN_INDEPENDENT}"

if [[ "${DEV_SHELL_ARMED}" -eq 1 ]]; then
  run_test "${SHADOW_PATH}" "${WORK_DIR}/dev-shell-absent.log" "${WORK_DIR}/dev-shell-absent.rc" \
    "${DEV_SHELL_EXE}"
  py absent "${WORK_DIR}/dev-shell-absent.log" "$(cat "${WORK_DIR}/dev-shell-absent.rc")" \
    "${DEV_SHELL_TEST}" "${DEV_SHELL_CONTROL}" "${DEV_SHELL_TOOLCHAIN_INDEPENDENT}"
else
  run_test "${ORIG_PATH}" "${WORK_DIR}/dev-shell-list.log" "${WORK_DIR}/dev-shell-list.rc" \
    "${DEV_SHELL_EXE}" --list
  py empty "${WORK_DIR}/dev-shell-list.log" "$(cat "${WORK_DIR}/dev-shell-list.rc")" \
    "${DEV_SHELL_TEST}"
  echo "NOT RUN: ${DEV_SHELL_TEST} on $(uname -s)/$(uname -m): it is compiled only for" \
    "x86_64-linux and holds no tests here; its arms are not counted as passed"
fi

# ---------------------------------------------------------------------------
# CONTROL arm: the same named tests, with the toolchain
# ---------------------------------------------------------------------------

run_test "${ORIG_PATH}" "${WORK_DIR}/fidelity-control.log" "${WORK_DIR}/fidelity-control.rc" \
  "${FIDELITY_EXE}" --exact "${FIDELITY_CONTROL}"
py control "${WORK_DIR}/fidelity-control.log" "$(cat "${WORK_DIR}/fidelity-control.rc")" \
  "${FIDELITY_TEST}" "${FIDELITY_CONTROL}"

if [[ "${DEV_SHELL_ARMED}" -eq 1 ]]; then
  run_test "${ORIG_PATH}" "${WORK_DIR}/dev-shell-control.log" "${WORK_DIR}/dev-shell-control.rc" \
    "${DEV_SHELL_EXE}" --exact "${DEV_SHELL_CONTROL}"
  py control "${WORK_DIR}/dev-shell-control.log" "$(cat "${WORK_DIR}/dev-shell-control.rc")" \
    "${DEV_SHELL_TEST}" "${DEV_SHELL_CONTROL}"
fi

echo "verify-absent-toolchain-fails-loudly: all checks passed"
