{
  description = "Optional Subbit example stack";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    subbit.url = "..";
    subbit.inputs.nixpkgs.follows = "nixpkgs";
    ddd.url = "github:kompact-io/ddd/c3b51d8f8bff2eb856e6a7d11364a5fed73225ee";
    ddd.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = {
    self,
    nixpkgs,
    subbit,
    ddd,
    ...
  }: let
    systems = ["x86_64-linux" "aarch64-linux" "aarch64-darwin"];
    eachSystem = nixpkgs.lib.genAttrs systems;
  in {
    packages = eachSystem (system: let
      pkgs = import nixpkgs {inherit system;};
      root = subbit.packages.${system};
      echoWww = root.echo-www;
      pins = (builtins.fromJSON (builtins.readFile ./stack/assets.json)).devnet.${system};
      devnetTools = pkgs.symlinkJoin {
        name = "stack-devnet-tools";
        paths = pkgs.lib.mapAttrsToList (name: pin:
          pkgs.stdenv.mkDerivation {
            inherit name;
            src = pkgs.fetchurl {inherit (pin) url sha256;};
            dontUnpack = true;
            nativeBuildInputs = [pkgs.autoPatchelfHook];
            buildInputs = [pkgs.stdenv.cc.cc.lib];
            installPhase = ''
              mkdir -p "$out/bin"
              ${
                if pin ? member
                then ''tar -xOzf "$src" -- ${pkgs.lib.escapeShellArg pin.member} > "$out/bin/${name}"''
                else ''cp "$src" "$out/bin/${name}"''
              }
              chmod +x "$out/bin/${name}"
            '';
          })
        pins;
      };
      canaryStats = import ./canary/stats.nix {
        inherit pkgs;
        page = ./canary/stats/index.html;
      };
      makeStack = {withDdd ? false}:
        pkgs.writeShellApplication {
          name =
            if withDdd
            then "stack-ddd"
            else "stack";
          runtimeInputs = with pkgs; [
            git
            process-compose
            curl
            jq
            coreutils
            util-linux
            nodejs_24
            victoriametrics
            darkhttpd
          ];
          text = ''
            export STACK_BIN=${pkgs.symlinkJoin {
              name = "stack-bin";
              paths = with root; [
                subbit-index
                subbit-gate
                subbit-claim
                subbit-canary
                subbit-console
                subbit-examples-echo-server
                subbit-examples-echo-proxy
                subbit-examples-echo-client
              ];
            }}/bin
            ${
              if withDdd
              then ''
                export PATH="${ddd.packages.${system}.ddd-server}/bin:$PATH"
                export STACK_DDD_APP=${ddd.packages.${system}.ddd-app}
                export STACK_DDD_WASM=${ddd.packages.${system}.ddd-wasm}
                export STACK_STAMP_PKG=${echoWww}/pkg
              ''
              else ""
            }
            export STACK_CANARY_STATS=${canaryStats}
            export STACK_APP_DEV=${root.subbit-app-dev}
            exec "$(git -C ${./..} rev-parse --show-toplevel)/examples/stack/bin/run.sh" "$@"
          '';
        };
      stack = makeStack {};
      stackDdd = makeStack {withDdd = true;};
    in {
      default = stack;
      inherit stack;
      stack-ddd = stackDdd;
      inherit devnetTools;
      stack-devnet-tools = devnetTools;
    });
    apps = eachSystem (system: {
      default = {
        type = "app";
        program = "${self.packages.${system}.stack}/bin/stack";
      };
    });
  };
}
