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
        wasmBindgenCli = import ./nix/wasm-bindgen-cli.nix {inherit lib pkgs;};
        ports = import ./nix/ports.nix;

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
              pkgs.wasm-pack
              wasmBindgenCli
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
          inherit wasmBindgenCli;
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
          inherit wasmBindgenCli;
        };
        canaryStack = import ./nix/canary-stack.nix {
          inherit lib pkgs;
          packages = config.packages;
        };
      in {
        checks = {
          aiken-lock-is-nix-compatible = aikenNix.lockIsNixCompatible;
          aiken-check = aikenNix.check;
          aiken-plutus-json-is-up-to-date = aikenNix.plutusJsonIsUpToDate;
        };
        packages.echo-www = echoWwwNix;
        packages.subbit-app = appWww;
        packages.subbit-console-wasm = consoleWasmNix.consoleWasm;
        packages.canary-stats = import ./nix/canary-stats.nix {
          inherit pkgs;
          page = ./stack/canary-stats/index.html;
        };
        # Its own module so that, being Linux only, it can be absent elsewhere.
        imports = [
          {
            packages = lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
              adhoc-deploy = import ./nix/adhoc-deploy.nix {
                inherit lib pkgs self;
                inherit (inputs) nixpkgs;
              };
            };
          }
        ];
        process-compose."echo-stack" = let
          addr = port: "127.0.0.1:${toString port}";
          run = ".echo-stack-run";
        in {
          # A fresh base each run, of which only the gate runs, without an index.
          settings.processes = {
            setup.command = ''
              rm -rf ${run}
              ${config.packages.subbit-gate}/bin/subbit-gate-setup setup ${run} --defaults --network preprod
            '';
            subbit-gate = {
              command = "${config.packages.subbit-gate}/bin/subbit-gate --config ${run}/gate.toml serve";
              environment = {
                SUBBIT_GATE_LISTEN = addr ports.gate;
                SUBBIT_GATE_DB__DB_PATH = "${run}/gate.redb";
              };
              depends_on.setup.condition = "process_completed_successfully";
            };
            echo-server = {
              command = "${config.packages.subbit-examples-echo-server}/bin/echo-server --addr 127.0.0.1 --port ${toString ports.echo-server}";
              depends_on.setup.condition = "process_completed_successfully";
            };
            echo-proxy = {
              command = "${config.packages.subbit-examples-echo-proxy}/bin/echo-proxy --config /dev/null run";
              environment = {
                ECHO_PROXY_LISTEN = addr ports.echo-proxy;
                ECHO_PROXY_UPSTREAM = addr ports.echo-server;
                ECHO_PROXY_SUBBIT__GATE = addr ports.gate;
              };
              depends_on = {
                setup.condition = "process_completed_successfully";
                subbit-gate.condition = "process_started";
                echo-server.condition = "process_started";
              };
            };
          };
        };
        # The providers, canary, and the observation around them (nix/canary-stack.nix).
        process-compose."canary-stack" = {
          cli.preHook = canaryStack.preHook;
          settings.processes = canaryStack.processes false;
        };
        # The same stack for non-nix users: written to stack/process-compose.yaml by the
        # nix-sync hook, and run with stack/bin/run.sh.
        packages.canary-stack-config = canaryStack.portable;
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
            "stack/victoriametrics.yml"
            "stack/process-compose.yaml"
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
                description = "Copy nix-generated configs to committed files (${precommitConfig}, ${treefmtConfig}, the canary stack's process-compose and scrape configs), without nix store paths";
                entry = ''
                  sh -c '
                    if [ -f ${nixPrekConfig} ]; then
                      # PRE-COMMIT
                      grep -v "^#" ${nixPrekConfig} | jq ".repos[].hooks[].entry |= gsub(\"/nix/store/[^/]+/bin/\"; \"\")" > ${precommitConfig}
                      git add ${precommitConfig}
                      git add ${treefmtConfig}
                      # CANARY STACK, for stack/bin/run.sh (nix/canary-stack.nix)
                      { echo "# Generated from nix/canary-stack.nix by the nix-sync hook: do not edit."; grep -v "^%YAML" ${canaryStack.portable}; } > stack/process-compose.yaml
                      { echo "# Generated from nix/canary-stack.nix by the nix-sync hook: do not edit."; grep -v "^%YAML" ${canaryStack.scrapeConfig}; } > stack/victoriametrics.yml
                      git add stack/process-compose.yaml stack/victoriametrics.yml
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
