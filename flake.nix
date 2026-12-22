{
  description = "Flake for Holochain app development";

  inputs = {
    holonix.url = "github:holochain/holonix?ref=main-0.7";
    # The candidate conductor line, Holochain 0.7.3. See section 5 of the Phase 1 plan.
    holonix-candidate.url = "github:holochain/holonix/818a7677765181c616b956909761a4b06cd19940";

    nixpkgs.follows = "holonix/nixpkgs";
    flake-parts.follows = "holonix/flake-parts";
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
                  # Add any other packages you need here
                ]);

              # sccache does not cache incremental builds. Set CARGO_INCREMENTAL=0 in CI
              # only, so that local rebuilds stay incremental.
              RUSTC_WRAPPER = "sccache";

              shellHook = ''
                export PS1='\[\033[1;34m\][holonix:\w]\$\[\033[0m\] '
              '';
            };
        in
        {
          formatter = pkgs.nixfmt-tree;

          # Only the conductor line differs. Rust stays the same, so both shells share
          # one build.
          devShells = {
            default = shell inputs'.holonix.packages;
            candidate = shell inputs'.holonix-candidate.packages;
          };
        };
    };
}
