{
  description = "CodeTracer Solana Recorder";

  inputs = {
    mcl-blockchain.url = "github:metacraft-labs/nix-blockchain-development";
    nixpkgs.follows = "mcl-blockchain/nixpkgs";
    flake-utils.follows = "mcl-blockchain/flake-utils";
    # The on-chain replay engine links Agave 4.3 (the runtime mainnet runs), whose
    # crates declare rust-version 1.97.1. nixpkgs at this pin ships 1.91, so the
    # toolchain is pinned here by exact channel instead of taken from nixpkgs.
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      mcl-blockchain,
      fenix,
      ...
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = import nixpkgs { inherit system; };
        fenixToolchain = fenix.packages.${system}.combine (
          let
            channel = fenix.packages.${system}.toolchainOf {
              channel = "1.97.1";
              sha256 = "sha256-A1abGIbOtcBSdrUMhDGrER3pRM1hQP4fp9gh3Y4PKc8=";
            };
          in
          [
            channel.rustc
            channel.cargo
            channel.rustfmt
            channel.clippy
            channel.rust-src
          ]
        );
        # Rust 1.90+ links x86_64-linux executables with its bundled rust-lld,
        # which bypasses the cc-wrapper / ld-wrapper that writes each Nix store
        # library's directory into RUNPATH. The binaries then fail at start
        # with `libssl.so.3: cannot open shared object file`. nixpkgs' rustc
        # opts out at build time; this toolchain comes from fenix and does not,
        # so its compilers are wrapped to pass `-C linker-features=-lld`.
        #
        # The flag belongs to this toolchain, not to the shell. The Solana SBF
        # toolchain that `cargo build-sbf` drives is an older rustc that rejects
        # it, and that rustc compiles host code too (build scripts, proc macros,
        # the target probe of `cargo metadata`), so a shell-wide
        # `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS` reaches it and
        # breaks the SBF build (tests/test_dev_shell_toolchains.rs).
        #
        # `clippy-driver` links the build scripts of workspace members, so it is
        # wrapped too. `cargo-clippy` runs the driver that sits beside its own
        # resolved executable, so it is copied in rather than linked, which
        # makes that the wrapped driver. The toolchain carries only the host
        # std, so x86_64-unknown-linux-gnu is the only target it can link.
        rustToolchain =
          if system == "x86_64-linux" then
            pkgs.symlinkJoin {
              name = "${fenixToolchain.name}-nix-linker";
              paths = [ fenixToolchain ];
              nativeBuildInputs = [ pkgs.makeWrapper ];
              postBuild = ''
                for tool in rustc clippy-driver; do
                  rm "$out/bin/$tool"
                  makeWrapper "${fenixToolchain}/bin/$tool" "$out/bin/$tool" \
                    --append-flags "-C linker-features=-lld"
                done
                rm "$out/bin/cargo-clippy"
                cp "${fenixToolchain}/bin/cargo-clippy" "$out/bin/cargo-clippy"
              '';
            }
          else
            fenixToolchain;
        # nix-blockchain-development exports its `solana` shell, and the
        # `cargo-build-sbf` package, only where the SBF SDK is packaged
        # (Linux): a consumer tests for them instead of assuming them, or its
        # own shell fails to evaluate elsewhere ("attribute 'cargo-build-sbf'
        # missing" on macOS). Whether macOS should get the SBF SDK at all is
        # an open decision; until then the macOS shell has no SBF toolchain.
        sharedSolanaShell = mcl-blockchain.devShells.${system}.solana or null;
        sbfTool = mcl-blockchain.packages.${system}.cargo-build-sbf or null;
      in
      {
        devShells.default = pkgs.mkShell {
          SOLANA_CI_PYTHON = "${pkgs.python3}/bin/python3";
          SOLANA_CI_GIT = "${pkgs.git}/bin/git";
          SOLANA_CI_DIRENV = "${pkgs.direnv}/bin/direnv";
          inputsFrom = pkgs.lib.optional (sharedSolanaShell != null) sharedSolanaShell;
          packages = [
            pkgs.direnv
            pkgs.zstd # required by libcodetracer_trace_writer (Nim FFI)
            # Declare the toolchain explicitly so CI's dev shell
            # mirrors local dev exactly.  Cached mcl-blockchain
            # devShells from Attic sometimes drop nim/nimble from
            # PATH on resolution; declaring them here keeps the
            # contract visible in flake.nix.
            pkgs.nim
            pkgs.nimble
            pkgs.just
            pkgs.capnproto
            rustToolchain
            pkgs.pkg-config
            # `just verify-packaging-sources` (run by `just lint`): python3
            # runs the `verify-package` recipe and ruby syntax-checks the
            # Homebrew formula. The check fails rather than skips without
            # them, so the shell provides them instead of the host.
            pkgs.python3
            pkgs.ruby
            # agave-precompiles turns on solana-secp256r1-program's
            # `openssl-vendored` feature unconditionally, so openssl-sys
            # builds OpenSSL from source (openssl-src), and its Configure
            # step is a Perl script. Without perl here the build only works
            # on hosts that happen to have one on PATH; a CI runner that has
            # none fails with "Command 'perl' not found".
            pkgs.perl
            # codetracer_trace_writer_nim's build.rs runs
            # `nimble install --depsOnly`, and nimble shells out to git
            # ("'git' not in PATH" otherwise). SOLANA_CI_GIT names the
            # same package for CI scripts but does not put it on PATH.
            pkgs.git
            # Solana SBF toolchain.  The mcl-blockchain ``solana``
            # devShell exposes ``cargo-build-sbf`` via its own
            # ``packages = [...]`` list; ``inputsFrom`` only propagates
            # ``nativeBuildInputs`` / ``buildInputs`` from the source
            # shell -- it does NOT propagate ``packages``.  Declaring
            # the SBF tool explicitly here keeps it on PATH for both
            # ``cargo test`` (recorder unit tests build SBF programs)
            # and the cross-repo ``prepare-solana-fixture.sh`` step
            # in codetracer-vscode-extension (which shells into this
            # devShell via ``nix develop -c sh``).
          ]
          ++ pkgs.lib.optional (sbfTool != null) sbfTool
          # The shared shell also brings openssl; where it is absent, declare
          # it here (Linux keeps the shared shell's, so its shell is unchanged).
          ++ pkgs.lib.optional (sharedSolanaShell == null) pkgs.openssl;

          # `cargo <subcommand>` looks for `cargo-<subcommand>` in
          # `$CARGO_HOME/bin` BEFORE it searches PATH. On any machine with
          # rustup — including the self-hosted macOS runner — that directory
          # holds rustup's proxies, so `cargo fmt` and `cargo clippy` run
          # rustup's `cargo-fmt` / `cargo-clippy` instead of the shell's, and
          # fail with "'cargo-fmt' is not installed for the toolchain".
          #
          # The shell therefore gets its own CARGO_HOME with an empty `bin/`,
          # so subcommand lookup falls through to PATH. `registry/` and `git/`
          # are symlinks to the real CARGO_HOME, and so are its config and
          # credentials when present: the download cache is shared, and only
          # the proxy directory is left behind.
          shellHook = ''
            _solana_real_cargo_home="''${CARGO_HOME:-$HOME/.cargo}"
            _solana_cargo_home="''${XDG_CACHE_HOME:-$HOME/.cache}/codetracer-solana-recorder/cargo-home"
            if [ "$_solana_real_cargo_home" != "$_solana_cargo_home" ]; then
              mkdir -p "$_solana_cargo_home" \
                "$_solana_real_cargo_home/registry" "$_solana_real_cargo_home/git"
              # Re-pointed on every entry, so a changed CARGO_HOME is followed
              # rather than left sharing the previous one's cache. Only a link
              # is ever replaced; a real file placed here is left alone.
              for _solana_entry in registry git config.toml credentials.toml; do
                if [ -e "$_solana_real_cargo_home/$_solana_entry" ] &&
                  { [ -L "$_solana_cargo_home/$_solana_entry" ] ||
                    [ ! -e "$_solana_cargo_home/$_solana_entry" ]; }; then
                  ln -sfn "$_solana_real_cargo_home/$_solana_entry" "$_solana_cargo_home/$_solana_entry"
                fi
              done
              export CARGO_HOME="$_solana_cargo_home"
            fi
            unset _solana_real_cargo_home _solana_cargo_home _solana_entry
          '';
        };
      }
    );
}
