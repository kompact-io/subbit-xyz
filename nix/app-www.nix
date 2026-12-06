{
  lib,
  pkgs,
  consoleWasm,
  wasmBindgenCli,
}: let
  bindgen =
    pkgs.runCommand "subbit-console-bindgen" {
      nativeBuildInputs = [wasmBindgenCli];
    } ''
      mkdir -p $out
      wasm-bindgen --target web --out-dir $out --out-name subbit_console \
        ${consoleWasm}/lib/subbit_console.wasm
    '';
in
  pkgs.buildNpmPackage {
    pname = "subbit-app";
    version = "0.0.0";
    src = lib.cleanSourceWith {
      src = ../packages/app;
      filter = path: type: let
        name = baseNameOf path;
      in
        !(builtins.elem name ["dist" "node_modules" "pkg" "dev-store.json" "dev-store.sh" "test"]);
    };
    npmDepsHash = "sha256-5QKMscsb3SiSJMmhZ8xUm2stcPL36q76Jx1aDdV/Cbk=";
    nodejs = pkgs.nodejs_24;
    preBuild = ''
      mkdir -p pkg
      cp -r ${bindgen}/. pkg/
    '';
    installPhase = ''
      mkdir -p $out
      cp -r dist/. $out/
    '';
    meta.description = "Static, installable Subbit console web app";
  }
