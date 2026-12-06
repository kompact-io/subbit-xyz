# Builds the echo demo's browser wasm bundle (`examples/echo/www/pkg/`)
# reproducibly, for `subbit-examples-echo-proxy`'s `include_dir!` embed.
#
# Deliberately skips `wasm-pack`: it tries to network-fetch a
# version-matched `wasm-bindgen-cli` at build time. Instead this drives
# the two steps by hand and uses nixpkgs' versioned CLI package, kept in
# sync with the `wasm-bindgen` crate version in Cargo.toml/Cargo.lock.
{
  lib,
  pkgs,
  craneLib,
  src,
  wasmBindgenCli,
  ccWasm32,
}: let
  wasmArgs = {
    inherit src;
    pname = "subbit-stamp-wasm";
    version = "0.0.0";
    cargoExtraArgs = "-p subbit-stamp --no-default-features --features wasm --target wasm32-unknown-unknown";
    doCheck = false;
    CC_wasm32_unknown_unknown = ccWasm32;
    installPhaseCommand = ''
      mkdir -p $out/lib
      cp target/wasm32-unknown-unknown/release/subbit_stamp.wasm $out/lib/
    '';
  };
  cargoArtifacts = craneLib.buildDepsOnly wasmArgs;
  wasmCrate = craneLib.buildPackage (wasmArgs // {inherit cargoArtifacts;});
in
  pkgs.runCommand "echo-www-wasm" {
    nativeBuildInputs = [wasmBindgenCli];
  } ''
    mkdir -p $out/pkg
    wasm-bindgen --target web --out-dir $out/pkg --out-name subbit_stamp \
      ${wasmCrate}/lib/subbit_stamp.wasm
  ''
