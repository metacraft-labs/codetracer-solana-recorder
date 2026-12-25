## Reprobuild dev env + build recipe for codetracer-solana-recorder.
##
## Mirrors the dev shell declared in ``flake.nix`` (Linux/macOS) and
## the Windows DIY env declared in ``env.ps1``. ``repro build`` /
## ``repro test`` reproduce the same artefacts and the same test set
## that ``just build`` / ``just test`` produce today. (Not yet
## tests/verify-nim-env-binding.sh, which needs direnv and the network;
## and outside Linux not the absent-toolchain arm, which needs
## cargo-build-sbf.)
##
## Per ``codetracer-specs/Repo-Requirements.md`` §2.8 the recipe
## expresses build and test execution NATIVELY through typed-tool
## edges (`cargo.build`, `cargo.test`). It does NOT delegate to
## `shell(command = "bash scripts/...")` wrappers — delegation
## defeats the engine's incremental-build, action-cache, per-test
## invalidation, and the CI sharding the engine grows into per
## ``reprobuild-specs/CI-Sharding.md``.
##
## On Windows the recipe drives real reprobuild tool provisioning via
## the tarball entries the ``uses:`` packages declare (cargo, rustc,
## rustfmt, nim, nimble, capnp). On Linux/macOS the Nix flake
## continues to supply the same toolchain. Either path produces
## byte-equivalent build outputs and the same test pass/fail set —
## CI cross-checks this through the side-by-side `ci.yml` (nix) +
## `ci-reprobuild.yml` (reprobuild) flow per Repo-Requirements §2.9.
##
## Solana: test corpus is pre-compiled SBPF .so artefacts.

import std/os
import repro_project_dsl
import repro_dsl_stdlib/foreign_env
# A bare `uses: "chocolatey"` does not load the package's definition: it
# is not one of the stdlib's bundled selectors. Without this import Windows
# tarball provisioning finds no realization for it, and path mode looks for
# an executable named `chocolatey` rather than `choco`. Importing the module
# gives it its declared pinned tarball (choco 2.4.3).
import repro_dsl_stdlib/packages/chocolatey
when not defined(windows):
  import solana_sbf_sdk_tools
import "../codetracer-trace-format-nim/build_writer_artifacts"

package codetracer_solana_recorder:
  defaultToolProvisioning (when defined(windows): tarball else: path)

  # CI clones these siblings beside the checkout (the `siblings:` list in
  # cross-repo-tests.yml) and runs against them, and the clone actions
  # resolve each one from the committed lock, so the lock must pin them. No
  # edge of this recipe reads them, so they are pinned, not used: their
  # recipes are not folded into this recipe's lock.
  pinned:
    "codetracer"
    "codetracer-vscode-extension"
    "nix-blockchain-development"

  uses:
    # Rust toolchain — declared by version so the tarball-direct
    # provisioning entries in repro_dsl_stdlib/packages/cargo.nim /
    # rustc.nim / rustfmt.nim resolve on Windows. On Linux/macOS the
    # nix flake supplies the same versions. The floor is the one the
    # on-chain replay engine's Agave 4.3 crates declare (`rust-version`
    # 1.97.1, the channel flake.nix pins): with a lower floor the Windows
    # legs take the older default archive and cargo refuses those crates.
    "rustc >=1.97.1"
    "cargo >=1.97.1"
    # C compiler driver — rustc links through `cc`, and build scripts
    # (cc-rs, the Nim FFI) compile C. Declaring it puts its directory on
    # every cargo edge's PATH. Windows links with MSVC instead.
    when defined(linux):
      "gcc"
    elif defined(macosx):
      "clang"

    # Nim toolchain — codetracer_trace_writer_nim's build.rs compiles
    # a static library at cargo build time.
    "nim >=2.2 <3.0"
    "nimble"
    "git"

    # Cap'n Proto schema compiler used by the recorder's build.rs.
    "capnp"

    # libzstd headers + library, needed when linking the Nim FFI
    # static library into the cargo build.
    "zstd"
    # zstd.h + libzstd for the sibling ct-print edge
    # (``build_writer_artifacts.buildCtPrint`` compiles and links against
    # them; ``zstd`` is the CLI only). The constructor cannot provision a
    # tool from inside ``build:`` and refuses a recipe that omits it.
    when not defined(windows):
      "zstd-dev"
    when not defined(windows):
      "solana-sbf-sdk"
      "mkdir"
      "rm"
      "ln"
      "basename"

    # pkg-config + OpenSSL — openssl-sys consults pkg-config to find
    # OpenSSL on Linux/macOS. The Windows build uses the rustls-tls
    # feature instead so neither is on the windows toolchain floor.
    when not defined(windows):
      "pkg-config"
      "openssl"
    # perl + make — agave-precompiles enables solana-secp256r1-program's
    # `openssl-vendored` feature unconditionally, so openssl-sys builds
    # OpenSSL from source (openssl-src): its Configure step is a Perl
    # script and the build runs make. Neither reaches a cargo edge's PATH
    # unless declared, and a host without them fails with "Command 'perl'
    # not found".
    when not defined(windows):
      "perl"
      "make"
    # ... and the commands that build runs. make executes each recipe line
    # through `sh`, and OpenSSL's Makefile and install step call these
    # coreutils. A cargo edge's PATH holds only the tools declared for it, so
    # without them the build fails with "make: sh: No such file or directory".
    # (`sh`, `mkdir`, `rm`, `ln` and `basename` are declared elsewhere here.)
    when not defined(windows):
      "mv"
      "cp"
      "chmod"
      "touch"
      "cat"
      "find"
    # `choco pack` / `choco push` in .github/workflows/publish-chocolatey.yml.
    # Windows-guarded because Chocolatey is a Windows package manager with no
    # POSIX build, so an unguarded entry would fail to resolve on Linux/macOS.
    when defined(windows):
      "chocolatey"

    # The unchanged CLI harness uses Bash, dirname, grep and Cargo.
    "sh"
    "bash"
    "dirname"
    "grep"
    # The absent-toolchain arm (tests/verify-absent-toolchain-fails-loudly.sh)
    # also runs these: its libtest parser is Python, and it bounds each test
    # run with timeout. It needs cargo-build-sbf, which the dev shell provides
    # only on Linux, so it runs only there.
    when defined(linux):
      "python3"
      "timeout"
      "env"
      "uname"
      "tail"
      "mktemp"

    # Workspace siblings the build reads by path: Cargo.toml's `path`
    # dependencies compile codetracer-trace-format's crates and, through its
    # ``codetracer_trace_writer_nim`` adapter, codetracer-trace-format-nim's
    # Nim library; this recipe imports that repo's ``build_writer_artifacts``;
    # and the ct-print edge below compiles from nim-stew and nim-results (the
    # trace-format-nim package's nimble ``requires``). Naming them here is
    # what pins them in ``repro.lock``, so CI clones the revisions the build
    # was tested against.
    "codetracer-trace-format"
    "codetracer-trace-format-nim"
    "nim-stew"
    "nim-results"

  executable codetracerSolanaRecorder:
    name: "codetracer-solana-recorder"

  devEnv:
    when not defined(windows):
      useFlakeDevShell()
    activity "default"

  build:
    # ---- Primary build edge (the `default` collection) ----------------
    #
    # Native cargo build for the recorder binary. Enrolled into the
    # conventional ``default`` collection per
    # reprobuild-specs/Build-Graph-Collections.md §"`default`"; this
    # makes ``repro build`` (no positional target) materialise this
    # edge's closure.
    const binarySuffix = (when defined(windows): ".exe" else: "")
    const recorderBinary =
      "target/release/codetracer-solana-recorder" & binarySuffix

    let recorderBuild = cargo.build(
      locked = true,
      release = true,
      actionId = "codetracer-solana-recorder.cargo-build",
      extraInputs = @[
        "Cargo.toml", "Cargo.lock",
        "src", "build.rs"
      ],
      extraOutputs = @[recorderBinary])
    discard collect("default", @[recorderBuild])

    # ---- Test-binary build + run edges (the `test` collection) -------
    #
    # Two-stage shape per Repo-Requirements.md §2.8: `cargo.test(noRun =
    # true)` builds every cargo test binary into
    # `target/debug/deps/<crate>-<hash>` (the engine tracks the deps
    # directory as the build edge's effect set because the hashed
    # filename floats with input content); `cargo.test(noRun = false)`
    # then runs the binaries in one cargo invocation. The execute edge
    # depends on the build edge so the engine only re-runs tests when
    # an input changed since the last successful execution.
    #
    # Per-test execute edges fall out automatically once the
    # ct-test-runner cargo adapter lands per
    # reprobuild-specs/Test-Edges-And-Parallel-Runner.milestones.org
    # §M4 — the whole-binary edge becomes a fan-out point without
    # changing this recipe.

    let testsBuild = cargo.test(
      locked = true,
      noRun = true,
      actionId = "codetracer-solana-recorder.cargo-test-build",
      extraInputs = @[
        "Cargo.toml", "Cargo.lock",
        "src", "build.rs", "tests", "test-programs"
      ],
      extraOutputs = @["target/debug/deps"])

    # The tools every cargo edge runs: the Rust toolchain, the Nim toolchain
    # the trace writer's ``build.rs`` compiles with, and the C toolchain and
    # libraries rustc and the build scripts link through.
    let cargoEdgeToolRefs =
      @["cargo", "rustc", "nim", "nimble", "git", "capnp", "zstd"] &
      (when defined(linux): @["gcc", "pkg-config", "openssl", "perl", "make"]
       elif defined(macosx): @["clang", "pkg-config", "openssl", "perl", "make"]
       else: newSeq[string]()) &
      # The vendored OpenSSL build (see `uses:`) runs make, which runs its
      # recipes through `sh` and these coreutils.
      (when defined(windows): newSeq[string]()
       else: @["sh", "mkdir", "rm", "ln", "mv", "cp", "chmod", "touch", "cat", "find"])
    for action in [recorderBuild, testsBuild.action]:
      appendRegisteredActionToolIdentityRefs(action.id, cargoEdgeToolRefs)

    # Reprobuild runs every ``build:`` body once more while the provider
    # starts, with no request and so no project root
    # (``activeProviderProjectRoot()`` is empty). Only a real invocation
    # registers this package's graph: the startup pass's registrations are
    # reset before it. The decoder's dependency directories are absolute paths
    # under the project root, and ``buildCtPrint`` refuses any other, so in the
    # startup pass the decoder and the tests that need it are not constructed.
    # ``providerStartupBodyActive()`` says which pass this is; an empty root
    # during a real invocation is a planning fault, so it is not tested for.
    if not providerStartupBodyActive():
      # ct-print imports the trace-format-nim package's nimble ``requires``
      # (``stew``, ``results``). They are compiled from the pinned sibling
      # checkouts named here and from nowhere else: ``buildCtPrint`` passes
      # ``--noNimblePath`` with these directories, and Reprobuild compiles Nim
      # on a scratch HOME, so the user's ``~/.nimble`` (which the cargo build's
      # ``build.rs`` populates) is never visible to this edge. The edge
      # therefore needs no ordering after the cargo builds.
      const nimRoot = "../codetracer-trace-format-nim"
      const nimDependencyRoots = ["../nim-stew", "../nim-results"]
      var nimDependencyDirs: seq[string] = @[]
      for dependencyRoot in nimDependencyRoots:
        nimDependencyDirs.add(normalizedPath(activeProviderProjectRoot() / dependencyRoot))
      let decoderBuild = buildCtPrint(nimRoot, nimDependencyDirs = nimDependencyDirs)
      let decoderBinary = ctPrintPath(nimRoot)

      let testsRun = cargo.test(
        locked = true,
        actionId = "codetracer-solana-recorder.cargo-test-run",
        after = @[testsBuild.action, decoderBuild],
        extraInputs = @[
          "Cargo.toml", "Cargo.lock",
          "src", "tests", "test-programs",
          "target/debug/deps", decoderBinary
        ])

      # Existing Bash verification is a full test boundary, not a builder.
      let cliVerify = shell(
        command = "bash tests/verify-cli-convention-no-silent-skip.sh",
        actionId = "codetracer-solana-recorder.verify-cli-convention",
        after = @[testsRun.action],
        extraInputs = @["tests/verify-cli-convention-no-silent-skip.sh",
                        "Cargo.toml", "Cargo.lock", "src", "build.rs"],
        cacheable = false)

      for action in [testsRun.action, cliVerify]:
        appendRegisteredActionToolIdentityRefs(action.id, cargoEdgeToolRefs)
      when not defined(windows):
        # The pinned owning SBF wrapper creates its real HOME cache mirror
        # with these commands; the compiler/toolchain itself stays immutable.
        appendRegisteredActionToolIdentityRefs(testsRun.action.id,
          ["solana-sbf-sdk", "mkdir", "rm", "ln", "basename"])
      appendRegisteredActionToolIdentityRefs(cliVerify.id, ["sh", "bash", "dirname", "grep"])
      var testActions = @[testsRun.action, cliVerify]
      when defined(linux):
        # The absent-toolchain arm, the same script `just test` runs after
        # `cargo test --locked`. It runs the test executables cargo built, once
        # with cargo-build-sbf hidden from PATH (each SBF test must fail naming
        # it) and once with it present (a named test must pass). It needs
        # cargo-build-sbf, which the dev shell provides only on Linux.
        let absentToolchainVerify = shell(
          command = "bash tests/verify-absent-toolchain-fails-loudly.sh",
          actionId = "codetracer-solana-recorder.verify-absent-toolchain",
          after = @[testsRun.action],
          extraInputs = @["tests/verify-absent-toolchain-fails-loudly.sh",
                          "Cargo.toml", "Cargo.lock", "src", "tests",
                          "test-programs", "build.rs"],
          cacheable = false)
        appendRegisteredActionToolIdentityRefs(absentToolchainVerify.id, cargoEdgeToolRefs)
        appendRegisteredActionToolIdentityRefs(absentToolchainVerify.id,
          ["solana-sbf-sdk", "bash", "dirname", "python3", "timeout", "env",
           "uname", "tail", "mktemp", "basename"])
        testActions.add absentToolchainVerify
      discard collect("test", testActions)
