{
  description = "Subbit.xyz : Cardano's featherweight L2";

  inputs = {
    flake-parts.url = "github:hercules-ci/flake-parts";
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    git-hooks-nix = {
      url = "github:cachix/git-hooks.nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    rust-flake = {
      url = "github:juspay/rust-flake";
      inputs.rust-overlay.follows = "rust-overlay";
    };
    aiken.url = "github:aiken-lang/aiken";
    process-compose-flake.url = "github:Platonic-Systems/process-compose-flake";
    ddd.url = "github:kompact-io/ddd/c3b51d8f8bff2eb856e6a7d11364a5fed73225ee";
  };

  outputs = inputs @ {
    self,
    flake-parts,
    ...
  }:
    flake-parts.lib.mkFlake {inherit inputs;}
    {
      imports = [
        inputs.git-hooks-nix.flakeModule
        inputs.treefmt-nix.flakeModule
        inputs.rust-flake.flakeModules.default
        inputs.rust-flake.flakeModules.nixpkgs
        inputs.process-compose-flake.flakeModule
      ];
      systems = ["x86_64-linux" "aarch64-linux" "aarch64-darwin"];
      perSystem = {
        lib,
        config,
        pkgs,
        inputs',
        ...
      }: let
        clang-unwrapped = pkgs.llvmPackages_latest.clang-unwrapped;

        gitHash = self.shortRev or self.dirtyShortRev or "unknown";
        devShell = {
          name = "subbit-xyz-shell";
          shellHook = ''
              ${config.pre-commit.installationScript}
            echo 1>&2 "Welcome to the development shell!"
              export RUST_SRC_PATH="${config.rust-project.toolchain}/lib/rustlib/src/rust/library";
          '';
          # Fixed using lib.concatMap and lib.attrValues to safely flatten the lists
          nativeBuildInputs =
            [
              inputs'.aiken.packages.aiken
              pkgs.cbor-diag
              config.treefmt.build.wrapper
              # RUST
              pkgs.openssl
              config.rust-project.toolchain
              clang-unwrapped
              pkgs.cargo-machete
              pkgs.cargo-nextest
              pkgs.wasm-pack
              pkgs.wasm-bindgen-cli_0_2_130
              # CONSOLE WEB UI (Vue + Vite + PWA; npm deps live in packages/app)
              pkgs.nodejs_24
              # headless browser for packages/app/test/e2e.mjs
              pkgs.ungoogled-chromium
              # PRE-COMMIT
              pkgs.prek
              pkgs.jless
              # stack
              pkgs.process-compose
              pkgs.darkhttpd
              pkgs.victoriametrics
              pkgs.just
              pkgs.patchelf
            ]
            ++ lib.concatMap (crate: crate.crane.args.nativeBuildInputs) (lib.attrValues config.rust-project.crates);

          buildInputs =
            [
              pkgs.libiconv
            ]
            ++ lib.concatMap (crate: crate.crane.args.buildInputs) (lib.attrValues config.rust-project.crates);

          CC_wasm32_unknown_unknown = lib.getExe' clang-unwrapped "clang";
        };
        aikenNix = import ./nix/aiken.nix {
          inherit lib pkgs;
          aikenBin = inputs'.aiken.packages.aiken;
          projectDir = ./aiken;
          lockFile = ./aiken/aiken.lock;
        };
        echoWwwNix = import ./nix/echo-www.nix {
          inherit lib pkgs;
          craneLib = config.rust-project.crane-lib;
          src = config.rust-project.src;
          wasmBindgenCli = pkgs.wasm-bindgen-cli_0_2_130;
          ccWasm32 = lib.getExe' clang-unwrapped "clang";
        };
        consoleWasmNix = import ./nix/console-wasm.nix {
          craneLib = config.rust-project.crane-lib;
          src = config.rust-project.src;
          ccWasm32 = lib.getExe' clang-unwrapped "clang";
        };
        appWww = import ./nix/app-www.nix {
          inherit lib pkgs;
          consoleWasm = consoleWasmNix.consoleWasm;
          wasmBindgenCli = pkgs.wasm-bindgen-cli_0_2_130;
        };
        stack = import ./nix/stack.nix {inherit lib pkgs;};
        devnetPins = (builtins.fromJSON (builtins.readFile ./stack/assets.json)).devnet;
        devnetTools = lib.mapAttrsToList (name: pin:
          pkgs.stdenv.mkDerivation {
            inherit name;
            src = pkgs.fetchurl {inherit (pin) url sha256;};
            dontUnpack = true;
            nativeBuildInputs = [pkgs.autoPatchelfHook];
            buildInputs = [pkgs.stdenv.cc.cc.lib];
            installPhase = ''
              runHook preInstall
              mkdir -p "$out/bin"
              ${
                if pin ? member
                then ''tar -xOzf "$src" -- ${lib.escapeShellArg pin.member} > "$out/bin/${name}"''
                else ''cp "$src" "$out/bin/${name}"''
              }
              chmod +x "$out/bin/${name}"
              runHook postInstall
            '';
          })
        devnetPins.${pkgs.stdenv.hostPlatform.system};
      in {
        checks = {
          aiken-lock-is-nix-compatible = aikenNix.lockIsNixCompatible;
          aiken-check = aikenNix.check;
          aiken-plutus-json-is-up-to-date = aikenNix.plutusJsonIsUpToDate;
          ddd-proxy = pkgs.runCommand "ddd-proxy-tests" {nativeBuildInputs = [pkgs.nodejs_24];} ''
            node --test ${./stack/apps/ddd}/proxy/server.test.mjs ${./stack/apps/ddd}/web/stamp-fetch.test.mjs ${./stack/apps/ddd}/web/payer.test.mjs
            touch "$out"
          '';
        };
        packages.echo-www = echoWwwNix;
        packages.subbit-app = appWww;
        # The e2e build: offers a served dev-store.json (packages/app/src/dev.js). The stack's
        # Used only by the devnet consoles.
        packages.subbit-app-dev = appWww.overrideAttrs {
          pname = "subbit-app-dev";
          npmBuildScript = "build:e2e";
        };
        packages.subbit-console-wasm = consoleWasmNix.consoleWasm;
        packages.canary-stats = import ./nix/canary-stats.nix {
          inherit pkgs;
          page = ./stack/canary-stats/index.html;
        };
        # Expose these only on supported platforms.
        imports = [
          {
            packages =
              lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
                adhoc-deploy = import ./nix/adhoc-deploy.nix {
                  inherit lib pkgs self;
                  inherit (inputs) nixpkgs;
                };
              }
              // lib.optionalAttrs (builtins.hasAttr pkgs.stdenv.hostPlatform.system devnetPins) {
                stack-devnet-tools = pkgs.symlinkJoin {
                  name = "stack-devnet-tools";
                  paths = devnetTools;
                };
              };
          }
        ];
        # The stack (docs/design/stack.md): the checkout's stack/bin/run.sh with the nix-built
        # binaries. Its fragments are stack/compose/, kept in sync with `stack-compose` by the
        # nix-sync hook.
        packages.stack-compose = stack.compose;
        packages.stack = pkgs.writeShellApplication {
          name = "stack";
          runtimeInputs = [
            pkgs.git
            pkgs.process-compose
            pkgs.curl
            pkgs.jq
            pkgs.coreutils
            pkgs.util-linux
            pkgs.victoriametrics
            pkgs.darkhttpd
          ];
          text = ''
            export STACK_BIN=${pkgs.symlinkJoin {
              name = "stack-bin";
              paths = with config.packages; [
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
            if [[ ",''${STACK_APPS:-canary}," == *,ddd,* ]]; then
              export PATH="${lib.getBin inputs'.ddd.packages.ddd-server}/bin:${pkgs.nodejs_24}/bin:$PATH"
              export STACK_DDD_APP=${inputs'.ddd.packages.ddd-app}
              export STACK_DDD_WASM=${inputs'.ddd.packages.ddd-wasm}
              export STACK_STAMP_PKG=${echoWwwNix}/pkg
            fi
            export STACK_CANARY_STATS=${config.packages.canary-stats}
            export STACK_APP_DEV=${config.packages.subbit-app-dev}
            exec "$(git rev-parse --show-toplevel)/stack/bin/run.sh" "$@"
          '';
        };
        rust-project = {
          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              (config.rust-project.crane-lib.fileset.commonCargoSources ./.)
              ./aiken/plutus.json
              ./packages/tx/plutus.json
              ./examples/echo/www
            ];
          };
          defaults.perCrate.crane.args = {
            GIT_HASH = gitHash;
          };
          crates = {
            # Its tests build a reqwest client, which needs CA certificates.
            "subbit-canary".crane.args.SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
            "subbit-examples-echo-proxy" = {
              path = ./examples/echo/proxy;
              crane.args.nativeBuildInputs = [
                pkgs.cmake
                pkgs.pkg-config
                pkgs.perl
              ];
              crane.args.prePatch = ''
                mkdir -p examples/echo/www/pkg
                cp -r ${echoWwwNix}/pkg/. examples/echo/www/pkg/
              '';
            };
          };
        };
        treefmt = {
          projectRootFile = "flake.nix";
          flakeFormatter = true;
          settings.excludes = [
            "treefmt.toml"
            ".pre-commit-config.yaml"
            "stack/compose/*"
          ];
          programs = {
            prettier.enable = true;
            alejandra.enable = true;
            rustfmt.enable = true;
            aiken.enable = true;
            taplo.enable = true;
          };
        };

        pre-commit = let
          nixPrekConfig = ".nix-prek-config.yaml";
          precommitConfig = ".pre-commit-config.yaml";
          treefmtConfig = "treefmt.toml";
        in {
          # clippy checks are failing `nix flake check`
          # However, they come from rust-flakes, and our implicit workspace
          # makes it awkward to turn these off
          check.enable = false;
          settings = {
            package = pkgs.prek;
            configPath = nixPrekConfig;
            hooks = {
              treefmt.enable = true;
              nix-sync = {
                enable = true;
                name = "nix-sync";
                description = "Copy nix-generated configs to committed files (${precommitConfig}, ${treefmtConfig}, the stack configs), without nix store paths";
                entry = ''
                  sh -c '
                    if [ -f ${nixPrekConfig} ]; then
                      # PRE-COMMIT
                      grep -v "^#" ${nixPrekConfig} | jq ".repos[].hooks[].entry |= gsub(\"/nix/store/[^/]+/bin/\"; \"\")" > ${precommitConfig}
                      git add ${precommitConfig}
                      git add ${treefmtConfig}
                      # STACK, for stack/bin/run.sh (nix/stack.nix)
                      rm -rf stack/compose && mkdir stack/compose
                      for f in ${stack.compose}/*; do
                        { echo "# Generated from nix/stack.nix by the nix-sync hook: do not edit."; grep -v "^%YAML" "$f"; } > "stack/compose/$(basename "$f")"
                      done
                      git add -A stack/compose
                    fi
                  '
                '';
                pass_filenames = false;
                always_run = true;
              };
              clippy = {
                enable = true;
                # Without this, git-hooks-nix falls back to its own default
                # cargo/clippy (plain nixpkgs), which drifts from the
                # rust-overlay toolchain crane and CI build against.
                packageOverrides = {
                  cargo = config.rust-project.toolchain;
                  clippy = config.rust-project.toolchain;
                };
                settings = {
                  denyWarnings = true;
                  offline = false;
                  extraArgs = "--workspace";
                };
              };
              cargo-machete = {
                enable = true;
                name = "cargo-machete";
                description = "Check for unused dependencies";
                entry = "${pkgs.cargo-machete}/bin/cargo-machete ./";
                files = "\\.toml$";
                pass_filenames = false;
              };
            };
          };
        };
        devShells = {
          default = pkgs.mkShell devShell;
        };
      };
      flake = {
        nixosModules.provider = import ./nix/nixos/provider.nix {inherit self;};
        nixosModules.echo = import ./nix/nixos/echo.nix {inherit self;};
      };
    };
}
