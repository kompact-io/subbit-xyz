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
      systems = ["x86_64-linux" "aarch64-darwin"];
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
              pkgs.wasm-pack
              pkgs.wasm-bindgen-cli
              # CONSOLE WEB UI (Vue + Vite + PWA; npm deps live in packages/app)
              pkgs.nodejs_24
              # headless browser for packages/app/test/e2e.mjs
              pkgs.ungoogled-chromium
              # PRE-COMMIT
              pkgs.prek
              pkgs.jless
              pkgs.process-compose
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
          wasmBindgenCli = pkgs.wasm-bindgen-cli;
          ccWasm32 = lib.getExe' clang-unwrapped "clang";
        };
        consoleWwwNix = import ./nix/console-www.nix {
          inherit lib pkgs;
          craneLib = config.rust-project.crane-lib;
          src = config.rust-project.src;
          wasmBindgenCli = pkgs.wasm-bindgen-cli;
          ccWasm32 = lib.getExe' clang-unwrapped "clang";
        };
      in {
        checks = {
          aiken-lock-is-nix-compatible = aikenNix.lockIsNixCompatible;
          aiken-check = aikenNix.check;
          aiken-plutus-json-is-up-to-date = aikenNix.plutusJsonIsUpToDate;
        };
        packages.echo-www = echoWwwNix;
        packages.console-www = consoleWwwNix.combined;
        packages.subbit-console-wasm = consoleWwwNix.consoleWasm;
        packages.canary-stats = import ./nix/canary-stats.nix {
          inherit pkgs;
          page = ./stack/canary-stats/index.html;
        };
        process-compose."echo-stack" = {
          settings.processes = {
            # Fresh config each run: `subbit-gate`'s and `echo-proxy`'s
            # own `init` defaults are enough for this demo, no secrets
            # needed (`subbit-gate`'s `Config::default` has no account
            # key of its own to overlay).
            setup = {
              command = ''
                rm -rf .echo-stack-run && mkdir -p .echo-stack-run
                ${config.packages.subbit-gate}/bin/subbit-gate \
                  --config .echo-stack-run/subbit-gate.toml init
                ${config.packages.subbit-examples-echo-proxy}/bin/echo-proxy \
                  --config .echo-stack-run/echo-proxy.toml init
              '';
            };
            subbit-gate = {
              command = "${config.packages.subbit-gate}/bin/subbit-gate --config .echo-stack-run/subbit-gate.toml --env-prefix SUBBIT_GATE_ serve";
              environment.SUBBIT_GATE_LISTEN = "0.0.0.0:7822";
              depends_on.setup.condition = "process_completed_successfully";
            };
            echo-server = {
              command = "${config.packages.subbit-examples-echo-server}/bin/echo-server --port 3246";
              depends_on.setup.condition = "process_completed_successfully";
            };
            echo-proxy = {
              command = "${config.packages.subbit-examples-echo-proxy}/bin/echo-proxy --config .echo-stack-run/echo-proxy.toml run";
              depends_on = {
                setup.condition = "process_completed_successfully";
                subbit-gate.condition = "process_started";
                echo-server.condition = "process_started";
              };
            };
          };
        };
        # The providers against preprod, canary, and the observation around them. Each service
        # loads its committed base config from `stack/preprod/`, its untracked secrets overlay
        # from `_configs/stack/preprod/`, then the env below under its prefix. See
        # stack/README.md.
        process-compose."canary-stack" = let
          floe = "https://grpc.floe.kompact.io";
          state = ".canary-stack";
          runs = "_runs";
          host = "127.0.0.1";
          port = {
            index = 7823;
            index-telemetry = 9823;
            gate = 7822;
            gate-metrics = 9822;
            claim-telemetry = 9824;
            canary-metrics = 9825;
            victoriametrics = 8428;
            canary-stats = 7826;
          };
          addr = p: "${host}:${toString p}";
          # cpus 0-1: the providers; 4-11: canary; 2-3: the observation processes (and pinned
          # builds), so neither competes with what is measured.
          taskset = cpus: "${pkgs.util-linux}/bin/taskset -c ${cpus}";
          # One scrape job per process, named after it (the `job` label). Every 2 s: canary
          # moves once per round (seconds) and a smoke run lasts minutes, so a coarser interval
          # leaves too few points for `rate()`; four local targets at 2 s cost VictoriaMetrics
          # next to nothing.
          scrapeConfig = (pkgs.formats.yaml {}).generate "canary-stack-scrape.yml" {
            global.scrape_interval = "2s";
            scrape_configs =
              lib.mapAttrsToList (job: p: {
                job_name = job;
                static_configs = [{targets = [(addr p)];}];
              }) {
                lineage-index = port.index-telemetry;
                subbit-gate = port.gate-metrics;
                subbit-claim = port.claim-telemetry;
                canary = port.canary-metrics;
              };
          };
          victoriametrics = "http://${addr port.victoriametrics}";
          # At the end of a run, VictoriaMetrics' data into the run's dir, so it can be
          # reloaded on its own (`-storageDataPath=<run>/vm`).
          vmSnapshot = pkgs.writeShellApplication {
            name = "vm-snapshot";
            runtimeInputs = [pkgs.curl pkgs.jq pkgs.coreutils];
            text = ''
              dest=${runs}/current/vm
              mkdir "$dest"
              snapshot=$(curl -sf "${victoriametrics}/snapshot/create" | jq -er .snapshot)
              cp -rL "${state}/vm/snapshots/$snapshot/." "$dest"
              curl -sf "${victoriametrics}/snapshot/delete?snapshot=$snapshot" > /dev/null
              readlink -f "$dest"
            '';
          };
          service = {
            bin,
            name,
            args,
            secrets ? true,
            prefix,
            env,
            probe,
          }: {
            command = lib.concatStringsSep " " ([
                "${taskset "0-1"} ${bin}"
                "--config stack/preprod/${name}.toml"
              ]
              ++ lib.optional secrets "--secrets _configs/stack/preprod/${name}.secrets.toml"
              ++ ["--env-prefix ${prefix} ${args}"]);
            environment = {LOG_FORMAT = "json";} // lib.mapAttrs' (k: lib.nameValuePair "${prefix}${k}") env;
            readiness_probe = {
              http_get = {
                inherit host;
                port = probe;
                path = "/health/ready";
              };
              period_seconds = 2;
              timeout_seconds = 5;
              # The index's first build walks the chain; give it a few minutes.
              failure_threshold = 90;
            };
          };
          claim = args:
            service {
              bin = "${config.packages.subbit-claim}/bin/subbit-claim";
              name = "claim";
              inherit args;
              prefix = "SUBBIT_CLAIM_";
              env = {
                TELEMETRY__LISTEN = addr port.claim-telemetry;
                SERVER_ENDPOINT = "http://${addr port.gate}/v1/a/channels";
                FLOE__ENDPOINT = floe;
              };
              probe = port.claim-telemetry;
            };
          canaryInit = pkgs.writeShellApplication {
            name = "canary-init";
            runtimeInputs = [pkgs.jq];
            text = ''
              need=$(${(claim "fuel").command})
              ${(canary "fund").command} \
                --address "$(jq -er .address <<< "$need")" \
                --utxos "$(jq -er .utxos <<< "$need")" \
                --lovelace "$(jq -er .lovelace <<< "$need")"
            '';
          };
          # The scenario is `$CANARY_SCENARIO`, a base config path (see `cli.preHook`).
          canary = command: {
            command = lib.concatStringsSep " " [
              "${taskset "4-11"} ${config.packages.subbit-canary}/bin/canary"
              "--config \"$CANARY_SCENARIO\""
              "--secrets _configs/stack/preprod/canary.secrets.toml"
              "--env-prefix SUBBIT_CANARY_ ${command}"
            ];
            environment = {
              LOG_FORMAT = "json";
              SUBBIT_CANARY_NETWORK = "Preprod";
              SUBBIT_CANARY_FLOE_ENDPOINT = floe;
              SUBBIT_CANARY_GATE_URL = "http://${addr port.gate}";
              SUBBIT_CANARY_INDEX_URL = "http://${addr port.index}";
              SUBBIT_CANARY_TELEMETRY__LISTEN = addr port.canary-metrics;
            };
            depends_on = lib.genAttrs ["lineage-index" "subbit-gate" "subbit-claim"] (_: {
              condition = "process_healthy";
            });
            shutdown = {
              signal = 2;
              timeout_seconds = 120;
            };
            availability.restart = "no";
          };
        in {
          # Each launch is a run: its logs go to `_runs/<UTC>-<scenario>/`, which
          # `_runs/current` points at.
          cli.preHook = ''
            export CANARY_SCENARIO=''${CANARY_SCENARIO:-stack/preprod/canary/smoke.toml}
            run=$(date -u +%Y%m%dT%H%M%SZ)-$(basename "$CANARY_SCENARIO" .toml)
            mkdir -p ${state} ${runs}/"$run"
            ln -sfn "$run" ${runs}/current
          '';
          # Every process writes its own lines, verbatim, to `<run>/<process>.log`.
          settings.processes = lib.mapAttrs (name: p:
            p
            // {
              log_location = "${runs}/current/${name}.log";
              log_configuration = {
                disable_json = true;
                no_metadata = true;
                no_color = true;
                fields_order = ["message"];
                flush_each_line = true;
              };
            }) {
            lineage-index = service {
              bin = "${config.packages.subbit-index}/bin/lineage-index";
              name = "index";
              args = "run";
              secrets = false;
              prefix = "SUBBIT_INDEX_";
              env = {
                LISTEN = addr port.index;
                TELEMETRY__LISTEN = addr port.index-telemetry;
                CARDANO__ENDPOINT = floe;
              };
              probe = port.index-telemetry;
            };
            subbit-gate =
              service {
                bin = "${config.packages.subbit-gate}/bin/subbit-gate";
                name = "gate";
                args = "serve";
                prefix = "SUBBIT_GATE_";
                env = {
                  LISTEN = addr port.gate;
                  METRICS__LISTEN = addr port.gate-metrics;
                  INDEX__URL = "http://${addr port.index}";
                  # Per run: canary derives keytags from its seed, so a gate db kept
                  # across runs would carry an old channel's spent into a new one.
                  DB__DB_PATH = "${runs}/current/gate.redb";
                };
                probe = port.gate;
              }
              // {depends_on.lineage-index.condition = "process_healthy";};
            subbit-claim =
              claim "run"
              // {
                depends_on = {
                  subbit-gate.condition = "process_healthy";
                  canary-init.condition = "process_completed_successfully";
                };
              };
            # Tops claim's own wallet up to the fuel it keeps (`subbit-claim fuel`) from
            # canary's wallet, so claim always has collateral. Needs neither the gate nor
            # the index.
            canary-init = {
              command = "${canaryInit}/bin/canary-init";
              environment =
                (claim "fuel").environment
                // builtins.removeAttrs (canary "fund").environment ["SUBBIT_CANARY_TELEMETRY__LISTEN"];
              availability.restart = "no";
            };
            canary = canary "run";
            # Started on demand: `process-compose process start canary-tidy`.
            canary-tidy = canary "tidy" // {disabled = true;};
            victoriametrics = {
              command = lib.concatStringsSep " " [
                "${taskset "2-3"} ${pkgs.victoriametrics}/bin/victoria-metrics"
                "-httpListenAddr=${addr port.victoriametrics}"
                "-storageDataPath=${state}/vm"
                "-retentionPeriod=7d"
                "-promscrape.config=${scrapeConfig}"
                # A target that is down is `up == 0`; don't also log it every scrape.
                "-promscrape.suppressScrapeErrors"
                # Local scrapes are queryable within one interval, not the default 30 s.
                "-search.latencyOffset=5s"
              ];
              readiness_probe.http_get = {
                inherit host;
                port = port.victoriametrics;
                path = "/health";
              };
            };
            canary-stats.command = "${taskset "2-3"} ${pkgs.darkhttpd}/bin/darkhttpd ${config.packages.canary-stats} --addr ${host} --port ${toString port.canary-stats}";
            vm-snapshot = {
              command = "${vmSnapshot}/bin/vm-snapshot";
              depends_on = {
                canary.condition = "process_completed";
                victoriametrics.condition = "process_healthy";
              };
              availability.restart = "no";
            };
          };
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
          settings.excludes = ["treefmt.toml" ".pre-commit-config.yaml"];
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
                description = "Copy nix-generated prek config to committed ${precommitConfig}. This strips the nixstore dependencies";
                entry = ''
                  sh -c '
                    if [ -f ${nixPrekConfig} ]; then
                      # PRE-COMMIT
                      grep -v "^#" ${nixPrekConfig} | jq ".repos[].hooks[].entry |= gsub(\"/nix/store/[^/]+/bin/\"; \"\")" > ${precommitConfig}
                      git add ${precommitConfig}
                      # TREEFMT
                      sed "s|/nix/store/[^/]*/bin/||g" ${config.treefmt.build.configFile} > treefmt.toml
                      git add ${treefmtConfig}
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
      };
    };
}
