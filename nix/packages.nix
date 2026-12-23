# The two programs, and the release archive. Linux x86-64 only.
#
# Both are linked against musl, without shared libraries. The archive can then hold the
# very files that Nix installs, and they run on a system without Nix.
{
  pkgs,
  crane,
  rust-overlay,
}:
let
  inherit (pkgs) lib;
  target = "x86_64-unknown-linux-musl";

  # The same Rust as the development shell, with the standard library for musl.
  rust =
    (pkgs.extend rust-overlay.overlays.default).rust-bin.stable."1.95.0".minimal.override
      { targets = [ target ]; };
  craneLib = (crane.mkLib pkgs).overrideToolchain rust;
  cc = pkgs.pkgsStatic.stdenv.cc;

  version = (lib.importTOML ../Cargo.toml).workspace.package.version;

  # Only what the build reads, so that a change to a document builds nothing again.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../core
      ../holochain
      ../interfaces
      ../profiles
      ../tests
      ../unyt
      ../xtask
    ];
  };

  common = {
    inherit src version;
    strictDeps = true;
    doCheck = false; # `cargo nextest run` in CI. Most tests need a conductor.
    nativeBuildInputs = [ pkgs.perl ]; # For the bundled OpenSSL
    CARGO_BUILD_TARGET = target;
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER = "${cc}/bin/${cc.targetPrefix}cc";
    CC_x86_64_unknown_linux_musl = "${cc}/bin/${cc.targetPrefix}cc";
    AR_x86_64_unknown_linux_musl = "${cc.bintools}/bin/${cc.targetPrefix}ar";
  };

  dependencies = craneLib.buildDepsOnly (
    common
    // {
      pname = "hctk-dependencies";
      # Without crane's `cargo check` first, which would do half of the work twice.
      buildPhaseCargoCommand = "cargoWithProfile build --locked -p hctk -p hctk-mcp";
    }
  );

  # Text that is only in code behind the `admin` and `execute` features.
  guarded = "grant\\.create_write|token\\.refresh|approval\\.verify";

  program =
    name: description: check:
    craneLib.buildPackage (
      common
      // {
        pname = name;
        cargoArtifacts = dependencies;
        # One program for each build. Cargo would otherwise give the server the features
        # that the command line asks for.
        cargoExtraArgs = "--locked -p ${name}";
        postInstall = ''
          mkdir -p $out/share/hctk
          cp -r profiles $out/share/hctk/profiles
        '';
        doInstallCheck = true;
        installCheckPhase = ''
          runHook preInstallCheck

          # A profile in the current directory must never be used, by name or by default.
          mkdir -p hostile/profiles hostile/.hctk home
          echo 'this is not a profile' > hostile/profiles/unyt-1.0.toml
          echo 'this is not an index' > hostile/.hctk/docs-index.json
          pushd hostile
          export HOME=$PWD/../home
          unset HCTK_HOME HCTK_PROFILE
          ${check}
          popd

          if ldd $out/bin/${name} 2>/dev/null | grep -q /; then
            echo "${name} needs a shared library"
            exit 1
          fi
          runHook postInstallCheck
        '';
        # A path in the store would pull its package in, and mean nothing in the archive.
        disallowedReferences = [
          rust
          cc
        ];
        meta = {
          inherit description;
          mainProgram = name;
          platforms = [ "x86_64-linux" ];
        };
      }
    );

  hctk = program "hctk" "Holochain and Unyt toolkit, the command line" ''
    $out/bin/hctk status --json > status
    grep -q '"profile":"unyt-1.0","result"' status
    grep -q '"token":"no_credentials"' status
    ! grep -q unusable status
    grep -aqE '${guarded}' $out/bin/hctk
  '';

  hctk-mcp = program "hctk-mcp" "Holochain and Unyt tools over MCP" ''
    # The profile loads, and the index is then missing.
    ! $out/bin/hctk-mcp serve docs < /dev/null 2> refusal
    cat refusal
    grep -q 'documentation index at .*home/.local/share/hctk/docs-index.json' refusal
    if grep -aqE '${guarded}' $out/bin/hctk-mcp; then
      echo "hctk-mcp has the admin or execute feature"
      exit 1
    fi
  '';

  documents = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../README.md
      ../contrib/isolation
      ../contrib/standalone
      ../docs/isolation.md
      ../docs/mcp-clients.md
      ../docs/unyt-standalone.md
    ];
  };

  name = "hctk-${version}-x86_64-linux";
in
{
  inherit hctk hctk-mcp;

  default = pkgs.symlinkJoin {
    name = "hctk-${version}";
    paths = [
      hctk
      hctk-mcp
    ];
    meta.mainProgram = "hctk";
  };

  # The archive and its checksum. It never holds a documentation index, which would copy
  # CAL-1.0 and FSL-1.1 text, or the lab.
  release = pkgs.runCommand "${name}-release" { } ''
    mkdir -p ${name}/{bin,share/hctk,share/doc/hctk}
    cp ${hctk}/bin/hctk ${hctk-mcp}/bin/hctk-mcp ${name}/bin/
    cp -r ${hctk}/share/hctk/profiles ${name}/share/hctk/
    cp -r ${documents}/. ${name}/share/doc/hctk/
    chmod -R u+w ${name}

    find ${name} -type f | sort | tee files
    if grep -E 'docs-index|hctk-lab' files || grep -rl /nix/store ${name}/share; then
      echo "the archive holds something that it must not"
      exit 1
    fi

    mkdir $out
    tar --sort=name --mtime=@1 --owner=0 --group=0 --numeric-owner --format=gnu \
      -c ${name} | gzip -n -9 > $out/${name}.tar.gz
    cd $out
    sha256sum ${name}.tar.gz > SHA256SUMS
  '';
}
