# The canary stack: the providers, canary, and the observation around them, as
# process-compose processes. A scenario runs on a base, both chosen at launch
# (`$STACK_SCENARIO`, `$STACK_NETWORK`, see stack/bin/prehook.sh). Each process loads two
# files, the base's `stack/<network>/<name>.toml` then the scenario's
# `<scenario>/<name>.toml`, then the env below under its prefix. Nix knows only how the
# processes connect to each other. See stack/README.md.
#
# One definition, two forms:
# - `processes false`: for `nix run .#canary-stack`, every binary and helper from the store;
# - `portable`: stack/process-compose.yaml for `stack/bin/run.sh`, every binary from PATH and
#   every helper from stack/bin/. The nix-sync hook writes it, with `scrapeConfig` as
#   stack/victoriametrics.yml.
{
  lib,
  pkgs,
  packages,
}: let
  state = "stack/.state";
  runs = "${state}/runs";
  host = "127.0.0.1";
  port = import ./ports.nix;
  addr = p: "${host}:${toString p}";

  # One scrape job per process, named after it (the `job` label). Every 2 s: canary moves
  # once per round (seconds) and a smoke run lasts minutes, so a coarser interval leaves too
  # few points for `rate()`; four local targets at 2 s cost VictoriaMetrics next to nothing.
  scrapeConfig = (pkgs.formats.yaml {}).generate "victoriametrics.yml" {
    global.scrape_interval = "2s";
    scrape_configs =
      lib.mapAttrsToList (job: p: {
        job_name = job;
        static_configs = [{targets = [(addr p)];}];
      }) {
        subbit-index = port.index-telemetry;
        subbit-gate = port.gate-metrics;
        subbit-claim = port.claim-telemetry;
        canary = port.canary-metrics;
      };
  };

  processes = portable: let
    # A binary: from its package, or by name from PATH.
    exe = pkg: name:
      if portable
      then name
      else "${pkg}/bin/${name}";
    # A helper in stack/bin/: wrapped with its deps, or run from the repo.
    helper = name: deps:
      if portable
      then "stack/bin/${name}.sh"
      else "${pkgs.writeShellApplication {
        inherit name;
        runtimeInputs = deps;
        text = builtins.readFile ../stack/bin/${name}.sh;
      }}/bin/${name}";
    # CPU pinning, off unless `$STACK_CPUS_<GROUP>` is set at launch (stack/bin/pin.sh).
    pin = group: "${helper "pin" [pkgs.util-linux]} ${group}";
    configs = name: "--config \"stack/$STACK_NETWORK/${name}.toml\" --config \"$STACK_SCENARIO_DIR/${name}.toml\"";

    service = {
      bin,
      name,
      args,
      prefix,
      env,
      probe,
      after ? {},
    }: {
      command = "${pin "providers"} ${bin} ${configs name} ${args}";
      environment = {LOG_FORMAT = "json";} // lib.mapAttrs' (k: lib.nameValuePair "${prefix}${k}") env;
      depends_on = {config-check.condition = "process_completed_successfully";} // after;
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
    claimEnv = {
      SUBBIT_CLAIM_TELEMETRY__LISTEN = addr port.claim-telemetry;
      SUBBIT_CLAIM_SERVER_ENDPOINT = "http://${addr port.gate}/v1/a/channels";
    };
    canaryEnv = {
      SUBBIT_CANARY_GATE_URL = "http://${addr port.gate}";
      SUBBIT_CANARY_INDEX_URL = "http://${addr port.index}";
    };
    # Canary's identity is the base's `canary.toml`; what it does, the scenario's.
    canary = command: {
      command = "${pin "canary"} ${exe packages.subbit-canary "canary"} ${configs "canary"} ${command}";
      environment =
        {
          LOG_FORMAT = "json";
          SUBBIT_CANARY_TELEMETRY__LISTEN = addr port.canary-metrics;
        }
        // canaryEnv;
      depends_on = lib.genAttrs ["subbit-index" "subbit-gate" "subbit-claim"] (_: {
        condition = "process_healthy";
      });
      shutdown = {
        signal = 2;
        timeout_seconds = 120;
      };
      availability.restart = "no";
    };
    stats =
      if portable
      then "stack/canary-stats"
      else packages.canary-stats;
    scrape =
      if portable
      then "stack/victoriametrics.yml"
      else scrapeConfig;
  in
    # Every process writes its own lines, verbatim, to `<run>/<process>.log`.
    lib.mapAttrs (name: p:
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
      subbit-index = service {
        bin = exe packages.subbit-index "subbit-index";
        name = "index";
        args = "run";
        prefix = "SUBBIT_INDEX_";
        env = {
          LISTEN = addr port.index;
          TELEMETRY__LISTEN = addr port.index-telemetry;
        };
        probe = port.index-telemetry;
      };
      subbit-gate = service {
        bin = exe packages.subbit-gate "subbit-gate";
        name = "gate";
        args = "serve";
        prefix = "SUBBIT_GATE_";
        env = {
          LISTEN = addr port.gate;
          METRICS__LISTEN = addr port.gate-metrics;
          INDEX__URL = "http://${addr port.index}";
          # Per run: canary derives keytags from its seed, so a gate db kept across runs
          # would carry an old channel's spent into a new one.
          DB__DB_PATH = "${runs}/current/gate.redb";
        };
        probe = port.gate;
        after.subbit-index.condition = "process_healthy";
      };
      subbit-claim =
        service {
          bin = exe packages.subbit-claim "subbit-claim";
          name = "claim";
          args = "run";
          prefix = "SUBBIT_CLAIM_";
          env = {};
          probe = port.claim-telemetry;
          after = {
            subbit-gate.condition = "process_healthy";
            canary-init.condition = "process_completed_successfully";
          };
        }
        // {environment = {LOG_FORMAT = "json";} // claimEnv;};
      # The base and scenario agree with each other and the code (docs/design/deploy.md).
      config-check = {
        command = "${exe packages.subbit-gate "subbit-gate-setup"} check \"stack/$STACK_NETWORK\" --overlay \"$STACK_SCENARIO_DIR\"";
        availability.restart = "no";
      };
      # Tops claim's own wallet up from canary's (stack/bin/canary-init.sh). Needs neither
      # the gate nor the index.
      canary-init = {
        command = helper "canary-init" [packages.subbit-claim packages.subbit-canary pkgs.jq];
        environment = {LOG_FORMAT = "json";} // claimEnv // canaryEnv;
        availability.restart = "no";
      };
      canary = canary "run";
      # Started on demand: `process-compose process start canary-tidy`.
      canary-tidy = canary "tidy" // {disabled = true;};
      victoriametrics = {
        command = lib.concatStringsSep " " [
          "${pin "observe"} ${exe pkgs.victoriametrics "victoria-metrics"}"
          "-httpListenAddr=${addr port.victoriametrics}"
          "-storageDataPath=${state}/vm"
          "-retentionPeriod=7d"
          "-promscrape.config=${scrape}"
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
      canary-stats.command = "${pin "observe"} ${exe pkgs.darkhttpd "darkhttpd"} ${stats} --addr ${host} --port ${toString port.canary-stats}";
      # Copies VictoriaMetrics' data into the run's dir when canary ends.
      vm-snapshot = {
        command = helper "vm-snapshot" [pkgs.curl pkgs.jq pkgs.coreutils];
        environment.STACK_VM = "http://${addr port.victoriametrics}";
        depends_on = {
          canary.condition = "process_completed";
          victoriametrics.condition = "process_healthy";
        };
        availability.restart = "no";
      };
    };
in {
  inherit scrapeConfig processes;
  preHook = builtins.readFile ../stack/bin/prehook.sh;
  # process-compose's own format: environments as `K=V` lists.
  portable = (pkgs.formats.yaml {}).generate "process-compose.yaml" {
    version = "0.5";
    processes = lib.mapAttrs (_: p:
      p
      // lib.optionalAttrs (p ? environment) {
        environment = lib.mapAttrsToList (k: v: "${k}=${v}") p.environment;
      })
    (processes true);
  };
}
