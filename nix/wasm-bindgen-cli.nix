{
  lib,
  pkgs,
}: let
  # The CLI must use the exact format version linked into the WASM.
  wasmBindgenPin = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.dependencies.wasm-bindgen;
  version = lib.removePrefix "=" wasmBindgenPin;
  src = pkgs.fetchCrate {
    pname = "wasm-bindgen-cli";
    inherit version;
    hash = "sha256-pcecKQd7E8Opw6bkFoE569epUi7gh5qpQF1e5PJY6V8=";
  };
  cargoDeps = pkgs.rustPlatform.fetchCargoVendor {
    pname = "wasm-bindgen-cli";
    inherit src version;
    hash = "sha256-vmUrWVU7kPJJxO5qIVeAkwQyWDELO1Z4Z5gitz2kco8=";
  };
in
  pkgs.wasm-bindgen-cli.overrideAttrs (_: {
    inherit src version cargoDeps;
  })
