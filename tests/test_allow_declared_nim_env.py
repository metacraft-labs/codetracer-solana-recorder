"""The scoped Nim authorization binds what the locked `.envrc` sources.

`scripts/allow-declared-nim-env.py` authorizes the locked
codetracer-trace-format-nim environment for CI (`just prepare-ci`), and
`just build-decoder` later runs `direnv exec` in that sibling. The `.envrc`
loads more than its own tracked bytes: the untracked `.env`
(`dotenv_if_exists`), the flake-overrides plugin (a sibling copy, else a
hash-pinned `source_url`) and, with `NIX_FLAKE_OVERRIDE_AUTO=1`, every sibling
checkout that has a flake input's name. The authorization binds each of them,
and build-decoder recomputes that binding before its `direnv exec` and refuses,
naming the input, when one differs.

Each test builds a throwaway workspace of real Git checkouts around copies of
the script and the Justfile, and runs them with the declared git and direnv:

* unchanged inputs authorize, and build-decoder then runs build-ct-print;
* a `.env` added, the plugin changed or a substituted sibling changed is
  refused, naming the input, whether the change lands during the
  authorization or after it (build-decoder then refuses before
  `direnv exec`, so build-ct-print never runs);
* with the plugin taken from `source_url`, a sibling copy that appears, or a
  cached copy that no longer matches its pin, is refused;
* a sibling that the auto-override pass does not substitute may change, and
  one it substitutes must be an unmodified checkout of its repro.lock
  revision when it is authorized;
* with no binding, build-decoder leaves the decision to direnv, except in a
  CI job, which it tells by prepare-ci's SOLANA_CI_REQUIRE_NIM_ENV_BINDING,
  then GITHUB_ACTIONS=true, and refuses when only CI is set;
* where git and direnv are not immutable store files, `just test` says
  NOT RUN for these tests instead of passing silently;
* a `.env` that sets a variable, or is not a regular file, is refused at
  authorization (its variables can redirect what the plugin substitutes),
  and one that sets nothing is bound by its bytes;
* NIX_FLAKE_OVERRIDE_EXCLUDE never unbinds a sibling, and the plugin's
  settings are read as `direnv exec` gives them to the `.envrc`, with the
  changes of an `.envrc` loaded in the calling shell (DIRENV_DIFF) reverted.

Prerequisites (the repo's dev shell provides them): SOLANA_CI_GIT and
SOLANA_CI_DIRENV naming the declared immutable git and direnv, and `just` and
`bash` on PATH. A missing prerequisite FAILS the test, naming it.

Run: `just test-scripts`, or
`python3 -m unittest discover -s tests -p 'test_*.py'`.
"""

import base64
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
import zlib

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "allow-declared-nim-env.py"
JUSTFILE = REPO / "Justfile"
PLUGIN_URL = "https://flake-overrides.invalid/plugin"
BUILT = "ct-print.built"
# What `--check` reads to tell a CI job, in that order.
CI_SIGNALS = ("SOLANA_CI_REQUIRE_NIM_ENV_BINDING", "GITHUB_ACTIONS", "CI")


def prerequisite(variable):
    value = os.environ.get(variable)
    if not value:
        raise AssertionError(
            f"missing prerequisite: {variable} is not set; run inside the repo's dev shell (`nix develop`)"
        )
    return value


def on_path(tool):
    found = shutil.which(tool)
    if found is None:
        raise AssertionError(f"missing prerequisite: `{tool}` is not on PATH; run inside the repo's dev shell")
    return found


class Workspace:
    """Sibling checkouts as CI lays them out, plus a private direnv home."""

    def __init__(self, base, *, sibling_plugin):
        self.git_tool = prerequisite("SOLANA_CI_GIT")
        self.direnv_tool = prerequisite("SOLANA_CI_DIRENV")
        self.python = os.environ.get("SOLANA_CI_PYTHON") or sys.executable
        workspace = base / "workspace"
        self.home = base / "home"
        self.root = workspace / "codetracer-solana-recorder"
        self.sdk = workspace / "codetracer-trace-format-nim"
        self.plugin = workspace / "direnv-nix-flake-overrides" / "plugin" / "flake-overrides.bash"
        self.stew = workspace / "nim-stew"
        self.results = workspace / "nim-results"
        self.script = self.root / "scripts" / "allow-declared-nim-env.py"
        self.env = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith(("DIRENV_", "NIX_FLAKE_OVERRIDE_", "XDG_", "GIT_")) and key not in CI_SIGNALS
        }
        self.env.update(
            HOME=str(self.home),
            XDG_DATA_HOME=str(self.home / "data"),
            XDG_CACHE_HOME=str(self.home / "cache"),
            XDG_CONFIG_HOME=str(self.home / "config"),
            SOLANA_CI_PYTHON=self.python,
        )
        self.home.mkdir()

        plugin = b"flake_override_args_quoted() { printf '%s' \"--fixture-overrides\"; }\n"
        pin = "sha256-" + base64.b64encode(hashlib.sha256(plugin).digest()).decode()
        if sibling_plugin:
            self.write(self.plugin, plugin)
        else:
            # What `direnv fetchurl` keeps after a download it verified.
            cached = self.home / "cache" / "direnv" / "cas" / hashlib.sha256(plugin).hexdigest()
            self.write(cached, plugin)
            self.cached_plugin = cached

        # The locked .envrc's plugin, .env and auto-override lines, pinning the
        # fixture plugin, with `use flake` replaced by an export that shows
        # the plugin ran.
        self.write(
            self.sdk / ".envrc",
            "if [[ -f ../direnv-nix-flake-overrides/plugin/flake-overrides.bash ]]; then\n"
            "  watch_file ../direnv-nix-flake-overrides/plugin/flake-overrides.bash\n"
            "  source ../direnv-nix-flake-overrides/plugin/flake-overrides.bash\n"
            "else\n"
            f'  source_url "{PLUGIN_URL}" \\\n'
            f'    "{pin}"\n'
            "fi\n\n"
            "dotenv_if_exists .env\n"
            "watch_file .env\n\n"
            "export NIX_FLAKE_OVERRIDE_AUTO=1\n"
            "export NIX_FLAKE_OVERRIDE_AUTO_STRIP_SUFFIXES=-src\n"
            'export FIXTURE_OVERRIDE_ARGS="$(flake_override_args_quoted)"\n',
        )
        lock = {
            "nodes": {
                "root": {"inputs": {name: name for name in ("nim-results", "nim-stew", "standard-hooks-src")}},
                **{name: {"locked": {}} for name in ("nim-results", "nim-stew", "standard-hooks-src")},
            },
            "root": "root",
            "version": 7,
        }
        self.write(self.sdk / "flake.lock", json.dumps(lock, indent=2) + "\n")
        self.write(self.sdk / "flake.nix", "{ outputs = _: { }; }\n")
        self.write(self.sdk / "Justfile", f"build-ct-print:\n  printf '%s\\n' \"$FIXTURE_OVERRIDE_ARGS\" > {BUILT}\n")
        self.write(self.sdk / ".gitignore", f"/{BUILT}\n")
        revision = self.commit(self.sdk)

        # nim-stew carries a flake.nix, so the auto-override pass substitutes
        # it; nim-results has none, so that pass leaves it alone.
        self.write(self.stew / "flake.nix", "{ outputs = _: { }; }\n")
        self.write(self.stew / "stew.nim", "proc stew*() = discard\n")
        self.stew_revision = self.commit(self.stew)
        self.write(self.results / "results.nim", "proc results*() = discard\n")
        self.commit(self.results)

        self.script.parent.mkdir(parents=True)
        shutil.copy2(SCRIPT, self.script)
        shutil.copy2(JUSTFILE, self.root / "Justfile")
        self.revision = revision
        self.lock(nim_stew=self.stew_revision)

    def lock(self, *, nim_stew):
        deps = [("codetracer-trace-format-nim", self.revision)] + [("nim-stew", nim_stew)] * bool(nim_stew)
        self.write(
            self.root / "repro.lock",
            'schema = "reprobuild.solved-graph-lock.v3"\n\n[lock]\ndeps = ['
            + ", ".join(
                f'{{ name = "{name}", coord_kind = "vcs", revision = "{rev}", integrity = "git-sha1:{rev}" }}'
                for name, rev in deps
            )
            + "]\n",
        )

    @staticmethod
    def write(path, content):
        path.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(content, str):
            content = content.encode()
        path.write_bytes(content)

    def git(self, checkout, *args):
        return subprocess.run(
            [
                self.git_tool,
                "-c",
                "init.defaultBranch=main",
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                *args,
            ],
            cwd=checkout,
            env=self.env | {"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"},
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()

    def commit(self, checkout):
        self.git(checkout, "init", "-q")
        self.git(checkout, "add", "-A")
        self.git(checkout, "commit", "-q", "-m", "fixture")
        return self.git(checkout, "rev-parse", "HEAD")

    def run(self, *command, env=None):
        return subprocess.run(command, cwd=self.root, env=env or self.env, capture_output=True, text=True, timeout=300)

    def authorize(self):
        return self.run(self.python, str(self.script))

    def build_decoder(self):
        return self.run(on_path("just"), "build-decoder")

    def authorize_while(self, change):
        """Authorize in-process, making `change` while `direnv allow` runs."""
        real_run = subprocess.run

        def run(command, *args, **kwargs):
            result = real_run(command, *args, **kwargs)
            if [str(word) for word in command[1:2]] == ["allow"]:
                change()
            return result

        with (
            mock.patch.object(subprocess, "run", run),
            mock.patch.dict(os.environ, self.env, clear=True),
            mock.patch.object(sys, "argv", [str(self.script)]),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            runpy.run_path(str(self.script), run_name="__main__")

    # The three inputs the owed controls change.
    def add_dotenv(self):
        self.write(self.sdk / ".env", "FIXTURE_FROM_DOTENV=1\n")

    def change_plugin(self):
        with self.plugin.open("a") as plugin:
            plugin.write("export FIXTURE_PLUGIN_CHANGED=1\n")

    def change_stew(self):
        self.write(self.stew / "stew.nim", 'proc stew*() = echo "changed"\n')


class ScopedNimAuthorizationBindsSourcedInputs(unittest.TestCase):
    def workspace(self, *, sibling_plugin=True):
        base = Path(tempfile.mkdtemp(prefix="nim-env-trust-")).resolve()
        self.addCleanup(shutil.rmtree, base, ignore_errors=True)
        on_path("bash")
        return Workspace(base, sibling_plugin=sibling_plugin)

    def assert_authorized(self, ws):
        result = ws.authorize()
        self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def assert_builds(self, ws):
        result = ws.build_decoder()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((ws.sdk / BUILT).read_text(), "--fixture-overrides\n")

    def assert_refused_before_exec(self, ws, *inputs):
        result = ws.build_decoder()
        self.assertNotEqual(result.returncode, 0, "build-decoder ran with a changed input:\n" + result.stderr)
        self.assertIn("differs from its authorization", result.stderr)
        for name in inputs:
            self.assertIn(name, result.stderr)
        self.assertFalse((ws.sdk / BUILT).exists(), "direnv exec ran build-ct-print despite the refusal")

    def test_unchanged_inputs_authorize_and_build_decoder_runs(self):
        ws = self.workspace()
        self.assert_authorized(ws)
        bindings = list((ws.home / "data" / "direnv" / "sourced-binding").glob("*.json"))
        self.assertEqual(len(bindings), 1, "the binding is written beside the direnv authorization")
        self.assertTrue((ws.home / "data" / "direnv" / "allow" / bindings[0].stem).is_file())
        self.assert_builds(ws)

    def test_dotenv_added_after_authorization_is_refused_by_build_decoder(self):
        ws = self.workspace()
        self.assert_authorized(ws)
        ws.add_dotenv()
        self.assert_refused_before_exec(ws, ".env")

    def test_plugin_changed_after_authorization_is_refused_by_build_decoder(self):
        ws = self.workspace()
        self.assert_authorized(ws)
        ws.change_plugin()
        self.assert_refused_before_exec(ws, "flake-overrides plugin")

    def test_substituted_sibling_changed_after_authorization_is_refused_by_build_decoder(self):
        ws = self.workspace()
        self.assert_authorized(ws)
        ws.change_stew()
        self.assert_refused_before_exec(ws, "sibling nim-stew", "stew.nim")

    def test_changes_during_authorization_are_refused_there_and_at_build_decoder(self):
        for name, change, label in (
            ("dotenv", Workspace.add_dotenv, ".env"),
            ("plugin", Workspace.change_plugin, "flake-overrides plugin"),
            ("sibling", Workspace.change_stew, "sibling nim-stew"),
        ):
            with self.subTest(name):
                ws = self.workspace()
                with self.assertRaises(RuntimeError) as refused:
                    ws.authorize_while(lambda: change(ws))
                self.assertIn("changed during scoped authorization", str(refused.exception))
                self.assertIn(label, str(refused.exception))
                self.assert_refused_before_exec(ws, label)

    def test_source_url_plugin_is_bound_by_its_pin_and_cached_copy(self):
        ws = self.workspace(sibling_plugin=False)
        self.assert_authorized(ws)
        self.assert_builds(ws)
        (ws.sdk / BUILT).unlink()
        # A sibling copy appearing switches the .envrc to sourcing it instead.
        ws.write(ws.plugin, "flake_override_args_quoted() { :; }\n")
        self.assert_refused_before_exec(ws, "flake-overrides plugin")
        ws.plugin.unlink()
        self.assert_builds(ws)
        (ws.sdk / BUILT).unlink()
        # direnv sources a cached copy without hashing it again.
        ws.write(ws.cached_plugin, "flake_override_args_quoted() { :; }\n")
        result = ws.build_decoder()
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"cached copy of {PLUGIN_URL}", result.stderr)
        self.assertFalse((ws.sdk / BUILT).exists())

    def test_sibling_the_auto_override_pass_skips_may_change(self):
        ws = self.workspace()
        self.assert_authorized(ws)
        ws.write(ws.results / "results.nim", 'proc results*() = echo "changed"\n')
        self.assert_builds(ws)

    def test_dotenv_that_sets_a_variable_or_is_not_a_file_is_refused_at_authorization(self):
        for name, dotenv, content, detail in (
            # The plugin takes its project directory from DIRENV_DIR.
            ("redirecting variable", ".env", "DIRENV_DIR=-/elsewhere/project\n", "sets DIRENV_DIR"),
            ("override setting", ".env", "NIX_FLAKE_OVERRIDE_EXCLUDE=nim-stew\n", "sets NIX_FLAKE_OVERRIDE_EXCLUDE"),
            ("directory", ".env/.env", "FIXTURE_FROM_DOTENV=1\n", "is not a regular file"),
        ):
            with self.subTest(name):
                ws = self.workspace()
                ws.write(ws.sdk / dotenv, content)
                result = ws.authorize()
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(detail, result.stderr)
                self.assertEqual(list(ws.home.glob("data/direnv/*/*")), [], "nothing is authorized or bound")

    def test_dotenv_that_sets_nothing_is_bound_by_its_bytes(self):
        ws = self.workspace()
        ws.write(ws.sdk / ".env", "# no variables\n")
        self.assert_authorized(ws)
        self.assert_builds(ws)
        (ws.sdk / BUILT).unlink()
        ws.write(ws.sdk / ".env", "# no variables\nFIXTURE_FROM_DOTENV=1\n")
        self.assert_refused_before_exec(ws, ".env")

    def test_exclude_setting_never_unbinds_a_sibling(self):
        # The plugin splits NIX_FLAKE_OVERRIDE_EXCLUDE on bash's IFS (comma,
        # space, tab, newline), so it substitutes nim-stew for "nim-stew\r".
        ws = self.workspace()
        ws.env["NIX_FLAKE_OVERRIDE_EXCLUDE"] = "nim-stew\r"
        self.assert_authorized(ws)
        ws.change_stew()
        self.assert_refused_before_exec(ws, "sibling nim-stew", "stew.nim")

    def test_plugin_settings_are_read_as_direnv_exec_reverts_a_loaded_envrc(self):
        # In a shell where direnv loaded another .envrc, `direnv exec` first
        # reverts that load: an override it set is dropped, and a setting it
        # replaced comes back, here the root the plugin finds siblings under.
        ws = self.workspace()
        alternate = ws.stew.parent.parent / "alternate"
        alternate.mkdir()
        ws.git(alternate, "clone", "-q", str(ws.stew), "nim-stew")  # also at its locked revision
        loaded = {"NIX_FLAKE_OVERRIDE_INPUTS": "nim-stew=path:/nonexistent", "NIX_FLAKE_OVERRIDE_SIBLINGS_ROOT": ""}
        diff = {"p": {"NIX_FLAKE_OVERRIDE_SIBLINGS_ROOT": str(alternate)}, "n": loaded}
        ws.env.update(loaded, DIRENV_DIFF=base64.urlsafe_b64encode(zlib.compress(json.dumps(diff).encode())).decode())
        self.assert_authorized(ws)
        ws.change_stew()  # not the nim-stew the plugin would substitute
        self.assert_builds(ws)
        (ws.sdk / BUILT).unlink()
        ws.write(alternate / "nim-stew" / "stew.nim", 'proc stew*() = echo "changed"\n')
        self.assert_refused_before_exec(ws, "sibling nim-stew", "stew.nim")

    def test_substituted_sibling_must_be_its_locked_revision_unmodified(self):
        for name, change, detail in (
            (
                "committed change",
                lambda ws: (ws.change_stew(), ws.git(ws.stew, "commit", "-qam", "moved")),
                "its repro.lock revision",
            ),
            ("modified worktree", Workspace.change_stew, "its repro.lock revision"),
            (
                "staged change",
                lambda ws: (ws.change_stew(), ws.git(ws.stew, "add", "stew.nim")),
                "its repro.lock revision",
            ),
            ("not in repro.lock", lambda ws: ws.lock(nim_stew=None), "a revision repro.lock pins"),
        ):
            with self.subTest(name):
                ws = self.workspace()
                change(ws)
                result = ws.authorize()
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("substituted sibling nim-stew", result.stderr)
                self.assertIn(detail, result.stderr)
                self.assertEqual(list(ws.home.glob("data/direnv/*/*")), [], "nothing is authorized or bound")

    def test_without_a_binding_check_leaves_direnv_to_decide_except_in_ci(self):
        ws = self.workspace()
        # Allowed by hand, not by the scoped authorization: no binding exists.
        allowed = ws.run(ws.direnv_tool, "allow", str(ws.sdk))
        self.assertEqual(allowed.returncode, 0, allowed.stderr)
        self.assert_builds(ws)
        (ws.sdk / BUILT).unlink()
        for variable, value, reason in (
            ("SOLANA_CI_REQUIRE_NIM_ENV_BINDING", "1", "just prepare-ci required one"),
            ("GITHUB_ACTIONS", "true", "this is a GitHub Actions job"),
            ("CI", "true", "CI is set but neither SOLANA_CI_REQUIRE_NIM_ENV_BINDING"),
        ):
            with self.subTest(variable):
                result = ws.run(on_path("just"), "build-decoder", env=ws.env | {variable: value})
                self.assertNotEqual(result.returncode, 0, f"build-decoder ran with {variable} and no binding")
                self.assertIn("no scoped authorization binding", result.stderr)
                self.assertIn(reason, result.stderr)
                self.assertFalse((ws.sdk / BUILT).exists(), "direnv exec ran build-ct-print despite the refusal")

    def test_just_test_reports_script_tests_not_run_where_tools_are_not_store_files(self):
        ws = self.workspace()
        mutable_git = ws.home / "git"
        shutil.copy2(ws.git_tool, mutable_git)
        result = ws.run(
            on_path("just"), "_test-solana-ci-scripts-where-supported", env=ws.env | {"SOLANA_CI_GIT": str(mutable_git)}
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("NOT RUN: test-solana-ci-scripts", result.stderr)
        self.assertIn(str(mutable_git), result.stderr)


if __name__ == "__main__":
    unittest.main()
