# Echo uses packaged Subbit binaries in Nix and PATH in the portable YAML.
# Both launchers use the prepared Amaru/Floe binaries and the devnet run scripts.
{
  lib,
  pkgs,
  packages,
}: let
  host = "127.0.0.1";
  ports = import ./ports.nix;
  addr = port: "${host}:${toString port}";

  processes = portable: let
    exe = pkg: name:
      if portable
      then name
      else "${pkg}/bin/${name}";
    devnet = "tmp/\${SUBBIT_DEVNET_RUN}";
    run = "${devnet}/echo";
    amaru = "bash stack/devnet/run-amaru.sh";
    floe = "bash stack/devnet/run-floe.sh";
    channelEndpoint = "http://${addr ports.gate}/v1/a/channels";
    consoleWww =
      if portable
      then "packages/app/dist"
      else packages.subbit-app;
    probe = command: period_seconds: {
      exec = {inherit command;};
      inherit period_seconds;
      timeout_seconds = 5;
    };
    httpProbe = port: path: {
      http_get = {inherit host port path;};
      period_seconds = 2;
      timeout_seconds = 5;
    };
  in
    lib.mapAttrs (name: p:
      p
      // {
        availability =
          p.availability or {
            restart = "on_failure";
            max_restarts = 2;
          };
        environment =
          (p.environment or {})
          // {
            LOG_FORMAT = "text";
            FORCE_COLOR = "1";
            LOG_COMPONENT = name;
          };
      }) {
      amaru-seed = {
        command = "${amaru} seed";
        availability.restart = "exit_on_failure";
      };
      amaru = {
        command = "${amaru} run";
        depends_on.amaru-seed.condition = "process_completed_successfully";
        readiness_probe = probe "${amaru} ready" 5;
        shutdown = {
          signal = 2;
          timeout_seconds = 30;
        };
      };
      floe = {
        command = floe;
        depends_on.amaru.condition = "process_healthy";
        readiness_probe = probe "${floe} ready" 2;
      };
      setup = {
        command = ''${exe packages.subbit-gate "subbit-gate-setup"} setup "${run}" --defaults --network 42 --floe http://${addr 18422} --confirmation-depth 1'';
        availability.restart = "exit_on_failure";
        depends_on.floe.condition = "process_healthy";
      };
      fund-wallets = {
        command = ''${exe packages.subbit-claim "subbit-devnet-fund"} "${devnet}/profile.json" "${run}/claim.toml" > "${run}/reference.toml"'';
        availability.restart = "exit_on_failure";
        environment.SUBBIT_CLAIM_SERVER_ENDPOINT = channelEndpoint;
        depends_on.setup.condition = "process_completed_successfully";
      };
      subbit-index = {
        command = ''${exe packages.subbit-index "subbit-index"} --config "${run}/index.toml" run'';
        environment = {
          SUBBIT_INDEX_LISTEN = addr ports.index;
          SUBBIT_INDEX_TELEMETRY__LISTEN = addr ports.index-telemetry;
          SUBBIT_INDEX_CARDANO__ENDPOINT = "http://${addr 18423}";
          SUBBIT_INDEX_CARDANO__SCHEME = "http-json";
          SUBBIT_INDEX_POLL_INTERVAL_SECS = "1";
        };
        depends_on.setup.condition = "process_completed_successfully";
        readiness_probe = httpProbe ports.index-telemetry "/health/ready";
      };
      subbit-gate = {
        command = ''SUBBIT_GATE_DB__DB_PATH="${run}/gate.redb" ${exe packages.subbit-gate "subbit-gate"} --config "${run}/gate.toml" --config examples/echo/gate.toml --config "${run}/reference.toml" serve'';
        environment = {
          SUBBIT_GATE_LISTEN = addr ports.gate;
          SUBBIT_GATE_INDEX__URL = "http://${addr ports.index}";
        };
        depends_on = {
          fund-wallets.condition = "process_completed_successfully";
          subbit-index.condition = "process_healthy";
        };
        readiness_probe = httpProbe ports.gate "/health/ready";
      };
      subbit-claim = {
        command = ''SUBBIT_CLAIM_DEVNET_PROFILE="${devnet}/profile.json" ${exe packages.subbit-claim "subbit-claim"} --config "${run}/claim.toml" run'';
        environment = {
          SUBBIT_CLAIM_SERVER_ENDPOINT = channelEndpoint;
          SUBBIT_CLAIM_TELEMETRY__LISTEN = addr ports.claim-telemetry;
          SUBBIT_CLAIM_POLL_INTERVAL_SECS = "1";
          SUBBIT_CLAIM_MIN_TOTAL = "1000000";
          SUBBIT_CLAIM_MIN_SINGLE = "1";
          SUBBIT_CLAIM_PANIC_SETTLE_MS = "3600000";
        };
        depends_on = {
          fund-wallets.condition = "process_completed_successfully";
          subbit-gate.condition = "process_healthy";
        };
        readiness_probe = httpProbe ports.claim-telemetry "/health/ready";
      };
      echo-server = {
        command = "${exe packages.subbit-examples-echo-server "echo-server"} --addr ${host} --port ${toString ports.echo-server}";
        depends_on.setup.condition = "process_completed_successfully";
      };
      echo-proxy = {
        command = "${exe packages.subbit-examples-echo-proxy "echo-proxy"} --config /dev/null run";
        environment = {
          ECHO_PROXY_LISTEN = addr ports.echo-proxy;
          ECHO_PROXY_UPSTREAM = addr ports.echo-server;
          ECHO_PROXY_SUBBIT__GATE = addr ports.gate;
        };
        depends_on = {
          setup.condition = "process_completed_successfully";
          subbit-gate.condition = "process_healthy";
          echo-server.condition = "process_started";
        };
        readiness_probe = httpProbe ports.echo-proxy "/v1/terms";
      };
      subbit-console = {
        command = ''node examples/echo/console-server.mjs "${consoleWww}" "${devnet}" ${toString ports.echo-console}'';
        depends_on = {
          fund-wallets.condition = "process_completed_successfully";
          echo-proxy.condition = "process_healthy";
        };
        readiness_probe = httpProbe ports.echo-console "/";
      };
      # On demand: start it from the TUI; the stack stays up afterwards.
      smoke = {
        disabled = true;
        availability.restart = "no";
        command = "bash examples/echo/smoke.sh";
        environment = {
          DEVNET_ECHO_OPEN_BIN = exe packages.subbit-claim "devnet-echo-open";
          ECHO_CLIENT_BIN = exe packages.subbit-examples-echo-client "echo-client";
          ECHO_SMOKE_CONSOLE = "1";
        };
        depends_on = {
          echo-proxy.condition = "process_healthy";
          subbit-claim.condition = "process_healthy";
          subbit-console.condition = "process_healthy";
        };
      };
    };
in {
  inherit processes;
  preHook = ''
    export PATH="${lib.makeBinPath (with pkgs; [bash coreutils curl gnutar jq nodejs_24 zstd])}:$PATH"
    # shellcheck source=/dev/null
    source examples/echo/stack-env.sh
  '';
  portable = (pkgs.formats.yaml {}).generate "echo-process-compose.yaml" {
    version = "0.5";
    processes = lib.mapAttrs (_: p:
      p
      // lib.optionalAttrs (p ? environment) {
        environment = lib.mapAttrsToList (k: v: "${k}=${v}") p.environment;
      })
    (processes true);
  };
}
