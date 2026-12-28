#!/usr/bin/env bash
# Verify that the SBF-toolchain tests FAIL LOUDLY when `cargo-build-sbf` is
# absent, and that the same tests run and pass when it is present.
#
# The property: a missing prerequisite is a visible test failure that names
# what is missing. It is never a silent self-pass (a test that notices the
# missing tool, returns early, and is counted as PASSED), and never an ignore.
# This script checks that property mechanically. It also avoids the usual ways
# a harness reports a state it never reached; each one is named inline below
# where the script defends against it.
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
#   * exit 101, libtest's exit status when a test fails (a crash, a signal or
#     an exit 0 is not the failure this arm is looking for);
#   * report "0 ignored" and "0 filtered out" in its libtest summary;
#   * fail at least one test;
#   * pass EXACTLY the tests declared toolchain-independent (none for
#     test_source_level_fidelity). Any other pass is a silent self-pass;
#   * fail the NAMED control test of that executable (next paragraph);
#   * attribute EVERY failure: each panic in each failed test's captured output
#     must be "missing prerequisite: `cargo-build-sbf` ...". Any other failure
#     kind (a PoisonError from SBF_BUILD_LOCK, a different panic, a failure with
#     no panic) is red, and the test and its output are printed.
# The ABSENT checks are all evaluated before the arm fails, and every one that
# does not hold is printed, so a single run shows everything that broke.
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
#     through `build_and_record` via `recording()`: ONE SBF build and one
#     recorder run. (In the full suite, re-recording the stripped deploy copy is
#     a second recorder run over that same build; only the tests that use
#     `recording_keeping_copies()` add a second SBF build.) Its assertion is a
#     positive, exact equality over recorded values, so its pass cannot be an
#     empty recording.
#
# Anti-vacuity guards
#   * Precondition: `cargo-build-sbf` must be on the current PATH. If it is not,
#     the CONTROL cannot run and the ABSENT arm would prove nothing, so the
#     script FAILS (exit 1). It never skips. This is checked first, before
#     anything is built.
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
#   * Every test-executable run is bounded by `timeout`. A run that hits the
#     bound is reported as timed out, never read as a test result.
#   * Whether test_dev_shell_toolchains runs is decided from its own `--list`
#     output. Its `#![cfg(...)]` compiles its tests only for x86_64-linux; a
#     binary that lists zero tests prints "NOT RUN" and is never counted as
#     passed. On x86_64-linux itself an empty list is a failure: the arm would
#     otherwise cover nothing there without saying so.
#
# The falsifying mutations. Each must turn this script RED (apply one, run
# this script, then revert it). Each message below is printed to stderr as
# "FAIL: <executable>: <message>", in the order given; "[...]" stands for a
# list of test names.
#   M1  tests/test_dev_shell_toolchains.rs (x86_64-linux only), in
#       `cargo_build_sbf_succeeds_in_the_dev_shell_environment`: replace the
#       prerequisite `.unwrap_or_else(|| panic!("missing prerequisite: ..."))`
#       with `let Some(cargo_build_sbf) = find_on_path("cargo-build-sbf") else { return; };`
#       Expected, ABSENT arm of test_dev_shell_toolchains:
#         "exited 0 with cargo-build-sbf absent from PATH, not 101 (...)"
#         "no test failed with cargo-build-sbf absent"
#         "the passing set [...] is not the declared toolchain-independent set
#          [...]; passed without cargo-build-sbf:
#          cargo_build_sbf_succeeds_in_the_dev_shell_environment (a silent self-pass)"
#         "control test cargo_build_sbf_succeeds_in_the_dev_shell_environment is
#          not among the failures []"
#   M2  tests/test_source_level_fidelity.rs, `unmapped_helper_exit_preserves_call_stack_and_post_store_locals`:
#       the same rewrite of its `panic!` into an early `return`.
#       Expected, ABSENT arm of test_source_level_fidelity:
#         "the passing set [...] is not the declared toolchain-independent set
#          []; passed without cargo-build-sbf:
#          unmapped_helper_exit_preserves_call_stack_and_post_store_locals (a silent self-pass)"
#   M3  tests/test_source_level_fidelity.rs, `build_and_record`: its `panic!`
#       cannot become a bare `return` (the function returns a `Recording`), so
#       its silent-self-pass form is the guard a test would grow instead: put
#       `if find_on_path("cargo-build-sbf").is_none() { return; }` first in
#       `local_a_is_read_from_its_stack_slot`.
#       Expected, ABSENT arm of test_source_level_fidelity:
#         "the passing set [...] is not the declared toolchain-independent set
#          []; passed without cargo-build-sbf:
#          local_a_is_read_from_its_stack_slot (a silent self-pass)"
#         "control test local_a_is_read_from_its_stack_slot is not among the
#          failures [...]"
#   M4  (the failure-kind check) tests/test_source_level_fidelity.rs,
#       `build_and_record`: move the `SBF_BUILD_LOCK` acquisition, written as
#       `let _serialized = SBF_BUILD_LOCK.lock().unwrap();`, to before the
#       `find_on_path` check. The first test to get there panics holding the
#       lock, and the tests after it fail on the poisoned lock instead.
#       Expected, ABSENT arm of test_source_level_fidelity, once per such test,
#       each followed by that test's captured output:
#         "<test> failed, not attributed to the missing toolchain: PoisonError
#          (a lock poisoned by an earlier test) at tests/test_source_level_fidelity.rs:...:
#          called `Result::unwrap()` on an `Err` value: PoisonError { .. }"
#   M5  (the CONTROL arm of test_source_level_fidelity) in
#       `local_a_is_read_from_its_stack_slot`, change the expected
#       `(14, vec![Some(10)])` to `(14, vec![Some(11)])`. Without the toolchain
#       the test still fails on the missing prerequisite (`recording()` panics
#       first), so the ABSENT arm stays green; with it, the assertion fails.
#       Expected, CONTROL arm of test_source_level_fidelity:
#         "exited 101 with cargo-build-sbf on PATH, not 0"
#         "counted 0 passed, 1 failed, 0 ignored; the control run must count
#          exactly 1 passed, 0 failed, 0 ignored"
#         "control local_a_is_read_from_its_stack_slot FAILED with
#          cargo-build-sbf on PATH", followed by its captured output (the
#          `assert_eq!` failure, "`a` per compute step (line, values): ...")
#   M6  (the CONTROL arm of test_dev_shell_toolchains, x86_64-linux only) in
#       `cargo_build_sbf_succeeds_in_the_dev_shell_environment`, change the
#       expected ELF name `"ct_dev_shell_sbf_probe.so"` to
#       `"ct_dev_shell_sbf_probe_renamed.so"`. Without the toolchain the test
#       still fails on the missing prerequisite (checked first), so the ABSENT
#       arm stays green; with it, the build succeeds and the ELF check fails.
#       Expected, CONTROL arm of test_dev_shell_toolchains:
#         "exited 101 with cargo-build-sbf on PATH, not 0"
#         "counted 0 passed, 1 failed, 0 ignored; the control run must count
#          exactly 1 passed, 0 failed, 0 ignored"
#         "control cargo_build_sbf_succeeds_in_the_dev_shell_environment FAILED
#          with cargo-build-sbf on PATH", followed by its captured output
#          ("no SBF ELF at .../ct_dev_shell_sbf_probe_renamed.so")
#
# Wire-up: `just test` runs this after `cargo test --locked` (so locating the
# executables is a no-op rebuild), and `just verify-absent-toolchain` runs it
# alone. Run it inside the repo's dev shell (`nix develop`).
#
# Exit codes:
#   0  all assertions held
#   1  an assertion failed, a test run timed out, or a precondition of the arm
#      did not hold (the failing check is printed to stderr)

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

# Bounds on each test-executable run, in seconds. Generous on purpose: they
# exist to turn a hang into a named failure, not to measure speed. A CONTROL
# run performs a real SBF build and a recording; an ABSENT run fails fast on
# the missing tool, but the dev-shell binary also builds a small host crate.
BUILD_TIMEOUT=3600
LIST_TIMEOUT=120
ABSENT_TIMEOUT=900
CONTROL_TIMEOUT=1800
# After the bound, `timeout` sends TERM; this long after that, KILL.
KILL_AFTER=10

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# The pid of the `timeout` process of a test run in flight, so that an
# interrupted script stops it instead of leaving a build running.
RUN_PID=""
WORK_DIR=""
cleanup() {
  if [[ -n "${RUN_PID}" ]]; then
    kill -TERM "${RUN_PID}" 2> /dev/null || true
    wait "${RUN_PID}" 2> /dev/null || true
  fi
  if [[ -n "${WORK_DIR}" ]]; then
    rm -rf -- "${WORK_DIR}"
  fi
}
trap cleanup EXIT
# Without these, bash does not run the EXIT trap when it is killed.
trap 'exit 130' INT
trap 'exit 143' TERM

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/verify-absent-toolchain.XXXXXX")" \
  || fail "cannot create a scratch directory under ${TMPDIR:-/tmp}"
# The physical path: the shadow PATH entries are made under it, and they must
# be absolute and free of symlinked components a test might resolve
# differently.
# Resolved into a second variable first: a failed cd must leave WORK_DIR naming
# the directory mktemp made, so that cleanup still removes it.
WORK_DIR_PHYSICAL="$(cd "${WORK_DIR}" && pwd -P)" \
  || fail "cannot enter the scratch directory ${WORK_DIR}"
WORK_DIR="${WORK_DIR_PHYSICAL}"
# A ':' would split a shadow entry in two when the shadow PATH is joined.
[[ "${WORK_DIR}" != *:* ]] \
  || fail "the scratch directory ${WORK_DIR} contains ':', so it cannot be a PATH entry; set TMPDIR to a directory without one"

# The dev shell names its python (flake.nix: SOLANA_CI_PYTHON); fall back to a
# python3 on PATH, and fail if there is neither.
PYTHON="${SOLANA_CI_PYTHON:-}"
if [[ -z "${PYTHON}" ]]; then
  PYTHON="$(command -v python3 || true)"
fi
[[ -n "${PYTHON}" && -x "${PYTHON}" ]] \
  || fail "no python: neither \$SOLANA_CI_PYTHON (set by the dev shell) nor python3 on PATH"

command -v timeout > /dev/null \
  || fail "no \`timeout\` on PATH (GNU coreutils); run this inside the repo's dev shell (\`nix develop\`)"

# One parser for every libtest log and for cargo's JSON messages.
PARSER="$(cat <<'PY'
import json
import re
import sys

PREREQ = "missing prerequisite: `cargo-build-sbf`"
# libtest exits with this status when at least one test failed.
LIBTEST_FAILED = 101


def read(path):
    # Bytes, replacement-decoded: a NUL or a stray byte must not blind or
    # kill the parser.
    with open(path, "rb") as f:
        return f.read().decode("utf-8", "replace")


def print_tail(log_text, tail=60):
    lines = log_text.splitlines()
    print("----- last %d line(s) of the run -----" % min(tail, len(lines)), file=sys.stderr)
    for line in lines[-tail:]:
        print(line, file=sys.stderr)
    print("--------------------------------------", file=sys.stderr)


def die(msg, log_text=None):
    print("FAIL: " + msg, file=sys.stderr)
    if log_text is not None:
        print_tail(log_text)
    sys.exit(1)


def report(label, arm, problems, log_text):
    """Fail the arm when any check did not hold, printing every one of them.
    `problems` holds (message, captured) pairs, where captured is None or a
    (test name, its captured output) pair printed after the messages."""
    if not problems:
        return
    for msg, _ in problems:
        print("FAIL: %s: %s" % (label, msg), file=sys.stderr)
    for _, captured in problems:
        if captured is not None:
            name, output = captured
            print("----- %s captured output -----" % name, file=sys.stderr)
            print(output.strip("\n"), file=sys.stderr)
            print("------------------------------", file=sys.stderr)
    print_tail(log_text)
    die("%s %s arm: %d check(s) failed" % (label, arm, len(problems)))


SUMMARY = re.compile(
    r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; "
    r"(\d+) measured; (\d+) filtered out;",
    re.M,
)
RUNNING = re.compile(r"^running (\d+) tests?$", re.M)
RESULT = re.compile(r"^test (\S+) \.\.\. (ok|FAILED|ignored)\b", re.M)
# libtest only prints "stdout" sections (a test's stderr is captured into the
# same buffer); the "stderr" branch is kept for safety and never matches today.
SECTION = re.compile(r"^---- (\S+) std(?:out|err) ----$", re.M)
FAILURES_HDR = re.compile(r"^failures:$", re.M)
PANIC = re.compile(r"^thread '([^']*)'(?: \(\d+\))? panicked at (.+):$")


def parse(text, label):
    """The libtest counts and per-test verdicts. Dies when the log cannot be
    read consistently: no later check means anything without it."""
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


def failure_sections(text, failed_names):
    """Map each failed test to its captured output, and check the sections
    and the closing 'failures:' list name exactly the failed set. Returns the
    map and a list of problems (message, None)."""
    headers = list(FAILURES_HDR.finditer(text))
    if len(headers) != 2:
        return {}, [("expected two 'failures:' headers (the captured output, then "
                     "the list), found %d" % len(headers), None)]
    problems = []
    body = text[headers[0].end():headers[1].start()]
    listing = text[headers[1].end():]
    listing = listing[:listing.find("test result:")]
    listed = sorted(l.strip() for l in listing.splitlines() if l.strip())
    if listed != failed_names:
        problems.append(("the closing failures list %s is not the failed set %s"
                         % (listed, failed_names), None))
    marks = list(SECTION.finditer(body))
    sections = {}
    for i, m in enumerate(marks):
        end = marks[i + 1].start() if i + 1 < len(marks) else len(body)
        sections.setdefault(m.group(1), []).append(body[m.end():end])
    if sorted(sections) != failed_names:
        problems.append(("captured-output sections %s are not the failed set %s"
                         % (sorted(sections), failed_names), None))
    return {n: "".join(parts) for n, parts in sections.items()}, problems


def attribute(output):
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
    r = parse(text, "%s ABSENT (rc %d)" % (label, rc))
    print("%s ABSENT: rc=%d, %d passed, %d failed, %d ignored, %d filtered out"
          % (label, rc, r["passed"], r["failed"], r["ignored"], r["filtered"]))
    failed = r["by"]["FAILED"]
    # Every check is evaluated, and every one that does not hold is reported.
    problems = []
    if rc != LIBTEST_FAILED:
        problems.append(("exited %d with cargo-build-sbf absent from PATH, not %d "
                         "(libtest's exit status when a test fails)"
                         % (rc, LIBTEST_FAILED), None))
    if r["ignored"] != 0:
        problems.append(("%d test(s) ignored without the toolchain (%s); an ignore is "
                         "not a loud failure" % (r["ignored"], ", ".join(r["by"]["ignored"])),
                         None))
    if r["filtered"] != 0:
        problems.append(("%d test(s) filtered out, but the ABSENT arm runs with no filter"
                         % r["filtered"], None))
    if r["failed"] < 1:
        problems.append(("no test failed with cargo-build-sbf absent", None))
    if r["by"]["ok"] != allowed:
        unexpected = sorted(set(r["by"]["ok"]) - set(allowed))
        missing = sorted(set(allowed) - set(r["by"]["ok"]))
        msg = "the passing set %s is not the declared toolchain-independent set %s" % (
            r["by"]["ok"], allowed)
        if unexpected:
            msg += "; passed without cargo-build-sbf: %s (a silent self-pass)" % ", ".join(unexpected)
        if missing:
            msg += "; declared toolchain-independent but did not pass: %s" % ", ".join(missing)
        problems.append((msg, None))
    if control not in failed:
        problems.append(("control test %s is not among the failures %s"
                         % (control, failed), None))
    if failed:
        sections, section_problems = failure_sections(text, failed)
        problems.extend(section_problems)
        for name in failed:
            if name not in sections:
                continue  # already reported by failure_sections
            why = attribute(sections[name])
            if why is None:
                print("ok: %s failed naming %s" % (name, PREREQ))
            else:
                problems.append(("%s failed, not attributed to the missing toolchain: %s"
                                 % (name, why), (name, sections[name])))
    report(label, "ABSENT", problems, text)
    print("ok: %s ABSENT arm: %d failure(s), each naming %s; control %s among them"
          % (label, r["failed"], PREREQ, control))


def mode_control(log, rc, label, control):
    text = read(log)
    rc = int(rc)
    r = parse(text, "%s CONTROL (rc %d)" % (label, rc))
    print("%s CONTROL: rc=%d, %d passed, %d failed, %d ignored"
          % (label, rc, r["passed"], r["failed"], r["ignored"]))
    problems = []
    if rc != 0:
        problems.append(("exited %d with cargo-build-sbf on PATH, not 0" % rc, None))
    if (r["passed"], r["failed"], r["ignored"]) != (1, 0, 0):
        problems.append(("counted %d passed, %d failed, %d ignored; the control run must "
                         "count exactly 1 passed, 0 failed, 0 ignored"
                         % (r["passed"], r["failed"], r["ignored"]), None))
    if control in r["by"]["FAILED"]:
        sections, section_problems = failure_sections(text, r["by"]["FAILED"])
        problems.extend(section_problems)
        captured = (control, sections[control]) if control in sections else None
        problems.append(("control %s FAILED with cargo-build-sbf on PATH" % control,
                         captured))
    elif r["by"]["ok"] != [control]:
        problems.append(("control %s did not pass; the tests that passed are %s (a "
                         "control name that matches no test runs nothing)"
                         % (control, r["by"]["ok"]), None))
    report(label, "CONTROL", problems, text)
    print("ok: %s CONTROL arm: %s ran and passed" % (label, control))


def mode_listing(log, rc, label):
    """Print how many tests the executable's `--list` names, after checking
    the names against its own summary line."""
    text = read(log)
    rc = int(rc)
    tests = re.findall(r"^(\S+): test$", text, re.M)
    counts = re.findall(r"^(\d+) tests?, \d+ benchmarks?$", text, re.M)
    if rc != 0 or len(counts) != 1 or int(counts[0]) != len(tests):
        die("%s: `--list` gave no consistent test list (rc %d, %d 'name: test' line(s), "
            "summary count(s) %s)" % (label, rc, len(tests), counts), text)
    print(len(tests))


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
         "listing": mode_listing, "executables": mode_executables}
MODES[sys.argv[1]](*sys.argv[2:])
PY
)"

# `-u`: unbuffered, so its stdout and stderr lines keep their order.
py() {
  "${PYTHON}" -I -u -c "${PARSER}" "$@"
}

# Run a test executable the way `cargo test` does (cwd = the package root),
# with a deterministic libtest output format, bounded by `timeout`, and record
# its rc on the line after the command. Captured output is kept, so
# RUST_TEST_NOCAPTURE is removed; RUST_BACKTRACE=0 keeps a panic to its
# two-line form.
#
# The run is started in the background and waited for: `timeout` moves itself
# into its own process group, where a terminal's Ctrl-C does not reach it, and
# bash defers its INT trap until a foreground child exits. `wait` returns on
# the signal at once, and `cleanup` then stops the run.
# run_test <seconds> <path-value> <log> <rc-file> <executable> [libtest args...]
run_test() {
  local limit="$1" path_value="$2" log="$3" rc_file="$4" exe="$5"
  shift 5
  local rc=0
  ( cd "${REPO_ROOT}" &&
    exec timeout -k "${KILL_AFTER}" "${limit}" \
      env -u RUST_TEST_NOCAPTURE RUST_BACKTRACE=0 PATH="${path_value}" \
      "${exe}" --format pretty --color never "$@" ) > "${log}" 2>&1 &
  RUN_PID=$!
  wait "${RUN_PID}" || rc=$?
  RUN_PID=""
  printf '%s' "${rc}" > "${rc_file}"
  # `timeout` exits 124 when the bound expired and TERM stopped the run; 137
  # when KILL was needed after it (or something else, such as the OOM killer,
  # killed the run). Neither is a libtest result.
  if [[ "${rc}" -eq 124 || "${rc}" -eq 137 ]]; then
    if [[ "${rc}" -eq 124 ]]; then
      echo "FAIL: ${exe##*/} $*: timed out after ${limit} s" >&2
    else
      echo "FAIL: ${exe##*/} $*: killed by SIGKILL (rc 137): it outlived the ${limit} s bound" \
        "by ${KILL_AFTER} s more, or something else killed it" >&2
    fi
    echo "----- last 60 line(s) of the run -----" >&2
    tail -n 60 "${log}" >&2 || true
    echo "--------------------------------------" >&2
    exit 1
  fi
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
# Precondition: the toolchain is present, so the CONTROL can run. Checked
# before anything is built, so a run outside the dev shell stops here, with
# this message, rather than in a build.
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
# Locate the test executables
# ---------------------------------------------------------------------------

MESSAGES="${WORK_DIR}/cargo-messages.json"
# Bounded like every test run, and started the same way so that an
# interrupted script stops it. After `cargo test --locked` this is a no-op
# rebuild; run alone it builds both test targets.
build_rc=0
( cd "${REPO_ROOT}" &&
  exec timeout -k "${KILL_AFTER}" "${BUILD_TIMEOUT}" \
    cargo test --locked --no-run --message-format=json \
      --test "${FIDELITY_TEST}" --test "${DEV_SHELL_TEST}" ) > "${MESSAGES}" &
RUN_PID=$!
wait "${RUN_PID}" || build_rc=$?
RUN_PID=""
if [[ "${build_rc}" -eq 124 ]]; then
  fail "cargo test --no-run timed out after ${BUILD_TIMEOUT} s"
elif [[ "${build_rc}" -eq 137 ]]; then
  fail "cargo test --no-run was killed by SIGKILL (rc 137): it outlived the ${BUILD_TIMEOUT} s bound by ${KILL_AFTER} s more, or something else killed it"
fi
[[ "${build_rc}" -eq 0 ]] \
  || fail "cargo test --no-run could not build or locate ${FIDELITY_TEST} / ${DEV_SHELL_TEST}"

py executables "${MESSAGES}" "${FIDELITY_TEST}" "${DEV_SHELL_TEST}" > "${WORK_DIR}/executables.txt" \
  || fail "could not locate both test executables in cargo's messages"
EXES=()
while IFS= read -r exe; do
  EXES+=("${exe}")
done < "${WORK_DIR}/executables.txt"
[[ "${#EXES[@]}" -eq 2 ]] || fail "could not locate both test executables"
FIDELITY_EXE="${EXES[0]}"
DEV_SHELL_EXE="${EXES[1]}"
for exe in "${FIDELITY_EXE}" "${DEV_SHELL_EXE}"; do
  [[ -f "${exe}" && -x "${exe}" ]] || fail "test executable ${exe} is missing or not executable"
  echo "ok: located ${exe}"
done

# Whether the dev-shell binary holds tests on this host, from its own list.
run_test "${LIST_TIMEOUT}" "${ORIG_PATH}" "${WORK_DIR}/dev-shell-list.log" \
  "${WORK_DIR}/dev-shell-list.rc" "${DEV_SHELL_EXE}" --list
DEV_SHELL_LISTED="$(py listing "${WORK_DIR}/dev-shell-list.log" \
  "$(cat "${WORK_DIR}/dev-shell-list.rc")" "${DEV_SHELL_TEST}")" || exit 1
if [[ "${DEV_SHELL_LISTED}" -gt 0 ]]; then
  DEV_SHELL_ARMED=1
  echo "ok: ${DEV_SHELL_TEST} lists ${DEV_SHELL_LISTED} test(s); its arms run"
else
  # Its cfg compiles the tests on x86_64-linux, where an empty list means the
  # arm would silently cover nothing.
  if [[ "$(uname -s)" == "Linux" && "$(uname -m)" == "x86_64" ]]; then
    fail "${DEV_SHELL_TEST} lists no tests on x86_64-linux, where its #![cfg] compiles them;" \
      "the arm would cover nothing here"
  fi
  DEV_SHELL_ARMED=0
  echo "NOT RUN: ${DEV_SHELL_TEST} on $(uname -s)/$(uname -m): it lists no tests here" \
    "(its #![cfg] compiles them only for x86_64-linux); its arms are not counted as passed"
fi

# ---------------------------------------------------------------------------
# ABSENT arm
# ---------------------------------------------------------------------------

run_test "${ABSENT_TIMEOUT}" "${SHADOW_PATH}" "${WORK_DIR}/fidelity-absent.log" \
  "${WORK_DIR}/fidelity-absent.rc" "${FIDELITY_EXE}"
py absent "${WORK_DIR}/fidelity-absent.log" "$(cat "${WORK_DIR}/fidelity-absent.rc")" \
  "${FIDELITY_TEST}" "${FIDELITY_CONTROL}" "${FIDELITY_TOOLCHAIN_INDEPENDENT}"

if [[ "${DEV_SHELL_ARMED}" -eq 1 ]]; then
  run_test "${ABSENT_TIMEOUT}" "${SHADOW_PATH}" "${WORK_DIR}/dev-shell-absent.log" \
    "${WORK_DIR}/dev-shell-absent.rc" "${DEV_SHELL_EXE}"
  py absent "${WORK_DIR}/dev-shell-absent.log" "$(cat "${WORK_DIR}/dev-shell-absent.rc")" \
    "${DEV_SHELL_TEST}" "${DEV_SHELL_CONTROL}" "${DEV_SHELL_TOOLCHAIN_INDEPENDENT}"
fi

# ---------------------------------------------------------------------------
# CONTROL arm: the same named tests, with the toolchain
# ---------------------------------------------------------------------------

run_test "${CONTROL_TIMEOUT}" "${ORIG_PATH}" "${WORK_DIR}/fidelity-control.log" \
  "${WORK_DIR}/fidelity-control.rc" "${FIDELITY_EXE}" --exact "${FIDELITY_CONTROL}"
py control "${WORK_DIR}/fidelity-control.log" "$(cat "${WORK_DIR}/fidelity-control.rc")" \
  "${FIDELITY_TEST}" "${FIDELITY_CONTROL}"

if [[ "${DEV_SHELL_ARMED}" -eq 1 ]]; then
  run_test "${CONTROL_TIMEOUT}" "${ORIG_PATH}" "${WORK_DIR}/dev-shell-control.log" \
    "${WORK_DIR}/dev-shell-control.rc" "${DEV_SHELL_EXE}" --exact "${DEV_SHELL_CONTROL}"
  py control "${WORK_DIR}/dev-shell-control.log" "$(cat "${WORK_DIR}/dev-shell-control.rc")" \
    "${DEV_SHELL_TEST}" "${DEV_SHELL_CONTROL}"
  echo "verify-absent-toolchain-fails-loudly: all checks passed"
else
  echo "verify-absent-toolchain-fails-loudly: all checks passed for ${FIDELITY_TEST};" \
    "${DEV_SHELL_TEST} NOT RUN on this host"
fi
