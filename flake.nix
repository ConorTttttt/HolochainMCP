{
  description = "Flake for Holochain app development";

  inputs = {
    # Two exact revisions of Holonix's `main-0.7` branch, so that `nix flake update` moves
    # neither by accident. See docs/upgrade-checklist.md before changing one.
    #
    # The baseline conductor line, Holochain 0.7.3.
    holonix.url = "github:holochain/holonix/818a7677765181c616b956909761a4b06cd19940";
    # The secondary one, Holochain 0.7.2.
    holonix-secondary.url = "github:holochain/holonix/a6153c5137e524a3fd37515db39b3e9372822967";

    nixpkgs.follows = "holonix/nixpkgs";
    flake-parts.follows = "holonix/flake-parts";
    crane.follows = "holonix/crane";
    rust-overlay.follows = "holonix/rust-overlay";
  };

  outputs =
    inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = builtins.attrNames inputs.holonix.devShells;
      perSystem =
        { inputs', pkgs, ... }:
        let
          shell =
            conductor:
            pkgs.mkShell {
              packages =
                (with conductor; [
                  holochain
                  hc
                  lair-keystore
                ])
                ++ (with inputs'.holonix.packages; [
                  hcterm
                  bootstrap-srv
                  hc-scaffold
                  hn-introspect
                  rust # For Rust development, with the WASM target included for zome builds
                ])
                ++ (with pkgs; [
                  nodejs_24 # For UI development
                  binaryen # For WASM optimisation
                  cargo-nextest # Test runner
                  sccache # Compiler cache; see RUSTC_WRAPPER below
                  util-linux # `script`, which gives the passphrase tests a terminal
                  # Add any other packages you need here
                ]);

              # sccache does not cache incremental builds. Set CARGO_INCREMENTAL=0 in CI
              # only, so that local rebuilds stay incremental.
              RUSTC_WRAPPER = "sccache";

              shellHook = ''
                export PS1='\[\033[1;34m\][holonix:\w]\$\[\033[0m\] '
              '';
            };

          packages = import ./nix/packages.nix {
            inherit pkgs;
            inherit (inputs) crane rust-overlay;
          };
        in
        {
          packages = pkgs.lib.optionalAttrs (pkgs.stdenv.hostPlatform.system == "x86_64-linux") packages;

          formatter = pkgs.nixfmt-tree;

          # Only the conductor line differs. Rust stays the same, so both shells share
          # one build.
          devShells = {
            default = shell inputs'.holonix.packages;
            secondary = shell inputs'.holonix-secondary.packages;
          };
        };
    };
}
