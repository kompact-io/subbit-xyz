# The stack's process-compose fragments: a base (the network), `provider`, and one per app,
# merged by stack/bin/run.sh (docs/design/stack.md, stack/README.md). Every binary is found
# by name on PATH and every helper in stack/bin/. The nix-sync hook writes each fragment to
# stack/compose/<name>.yaml, and `scrapeConfig` to stack/compose/victoriametrics.yml.
#
# Every service loads the layers in `$STACK_LAYERS` (stack/bin/run.sh), via
# stack/bin/layered.sh. Env here is wiring only: listeners and URLs from ./ports.nix.
{
  lib,
  pkgs,
}: let
  state = "stack/.state";
  runs = "${state}/runs";
  host = "127.0.0.1";
  port = import ./ports.nix;
  addr = p: "${host}:${toString p}";
  yaml = pkgs.formats.yaml {};

  # Preprod's Floe, the same endpoint as stack/preprod/*.toml.
  preprodFloe = "https://grpc.floe.kompact.io";

  # One scrape job per process, named after it (the `job` label). Every 2 s: canary moves
  # once per round (seconds) and a smoke run lasts minutes, so a coarser interval leaves too
  # few points for `rate()`; four local targets at 2 s cost VictoriaMetrics next to nothing.
  scrapeConfig = yaml.generate "victoriametrics.yml" {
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

  # CPU pinning, off unless `$STACK_CPUS_<GROUP>` is set at launch (stack/bin/pin.sh).
  pin = group: "stack/bin/pin.sh ${group}";
  # `name`, loading every layer's `<service>.toml`.
  layered = service: name: "stack/bin/layered.sh ${service} ${name}";

  claimEnv = {
    SUBBIT_CLAIM_TELEMETRY__LISTEN = addr port.claim-telemetry;
    SUBBIT_CLAIM_SERVER_ENDPOINT = "http://${addr port.gate}/v1/a/channels";
  };
  canaryEnv = {
    SUBBIT_CANARY_GATE_URL = "http://${addr port.gate}";
    SUBBIT_CANARY_INDEX_URL = "http://${addr port.index}";
  };

  service = {
    bin,
    name,
    args,
    prefix,
    env,
    probe,
    after ? {},
  }: {
    command = "${pin "providers"} ${layered name bin} ${args}";
    environment = lib.mapAttrs' (k: lib.nameValuePair "${prefix}${k}") env;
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

  # Canary's identity is the base's `canary.toml`; what it does, the scenario's.
  canary = command: {
    command = "${pin "canary"} ${layered "canary" "canary"} ${command}";
    environment = {SUBBIT_CANARY_TELEMETRY__LISTEN = addr port.canary-metrics;} // canaryEnv;
    depends_on = lib.genAttrs ["subbit-index" "subbit-gate" "subbit-claim"] (_: {
      condition = "process_healthy";
    });
    shutdown = {
      signal = 2;
      timeout_seconds = 120;
    };
    availability.restart = "no";
  };

  # Each demo's wiring, shared by its console and smoke.
  demoUrls = proxyPort:
    lib.concatStringsSep " " [
      "http://${addr port.floe-http}"
      "http://${addr port.index}"
      "http://${addr proxyPort}"
    ];
  echoUrls = demoUrls port.echo-proxy;
  dddUrls = demoUrls port.ddd-proxy;
  httpReady = p: path: {
    http_get = {
      inherit host path;
      port = p;
    };
    period_seconds = 2;
    timeout_seconds = 5;
    failure_threshold = 60;
  };

  fragments = {
    # Floe is remote: the chain is ready once it answers.
    preprod = {
      chain-ready = {
        command = "curl -fsS --retry 10 --retry-all-errors --retry-delay 3 -o /dev/null ${preprodFloe}/health";
        availability.restart = "no";
      };
    };

    # A fresh local chain every launch, in the run's dir (stack/bin/devnet.sh). Ready once
    # Floe follows it and the reference script is on it; `devnet-seed` has written the run
    # layer by then.
    devnet = let
      devnet = "stack/bin/devnet.sh";
      amaru = "${addr port.amaru-peer} ${addr port.amaru-submit}";
      probe = command: {
        exec = {inherit command;};
        period_seconds = 2;
        timeout_seconds = 5;
        failure_threshold = 60;
      };
    in {
      devnet-seed = {
        command = "${devnet} seed";
        availability.restart = "no";
      };
      amaru = {
        command = "${devnet} amaru ${amaru}";
        depends_on.devnet-seed.condition = "process_completed_successfully";
        readiness_probe = probe "${devnet} amaru-ready ${amaru}";
        shutdown = {
          signal = 2;
          timeout_seconds = 30;
        };
      };
      floe = {
        command = "${devnet} floe ${amaru} ${addr port.floe-grpc} ${addr port.floe-http} ${addr port.floe-metrics}";
        depends_on.amaru.condition = "process_healthy";
        readiness_probe = probe "${devnet} floe-ready ${addr port.floe-metrics}";
      };
      # Genesis outputs are coin-only, so the validator's reference script is published
      # by a tx, from claim's wallet.
      devnet-ref = {
        command = "${devnet} ref http://${addr port.floe-http}";
        depends_on.floe.condition = "process_healthy";
        availability.restart = "no";
      };
      chain-ready = {
        command = "true";
        depends_on.devnet-ref.condition = "process_completed_successfully";
        availability.restart = "no";
      };
    };

    provider = {
      # The layers agree with each other and the code (docs/design/deploy.md).
      config-check = {
        command = "stack/bin/config-check.sh";
        depends_on.chain-ready.condition = "process_completed_successfully";
        availability.restart = "no";
      };
      subbit-index = service {
        bin = "subbit-index";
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
        bin = "subbit-gate";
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
          bin = "subbit-claim";
          name = "claim";
          args = "run";
          prefix = "SUBBIT_CLAIM_";
          env = {};
          probe = port.claim-telemetry;
          after.subbit-gate.condition = "process_healthy";
        }
        // {environment = claimEnv;};
    };

    canary = {
      # Claim waits for its wallet's top-up (merged into `provider`'s subbit-claim).
      subbit-claim.depends_on.canary-init.condition = "process_completed_successfully";
      # Tops claim's own wallet up from canary's (stack/bin/canary-init.sh). Needs neither
      # the gate nor the index.
      canary-init = {
        command = "stack/bin/canary-init.sh";
        environment = claimEnv // canaryEnv;
        depends_on.config-check.condition = "process_completed_successfully";
        availability.restart = "no";
      };
      canary = canary "run";
      # Started on demand, from the TUI or `process-compose process start canary-tidy`.
      canary-tidy = canary "tidy" // {disabled = true;};
      victoriametrics = {
        command = lib.concatStringsSep " " [
          "${pin "observe"} victoria-metrics"
          "-httpListenAddr=${addr port.victoriametrics}"
          "-storageDataPath=${state}/vm"
          "-retentionPeriod=7d"
          "-promscrape.config=stack/compose/victoriametrics.yml"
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
      # The page from the store under `nix run .#stack`, else the repo's.
      canary-stats.command = "${pin "observe"} darkhttpd \"\${STACK_CANARY_STATS:-stack/canary-stats}\" --addr ${host} --port ${toString port.canary-stats}";
      # Copies VictoriaMetrics' data into the run's dir when canary ends.
      vm-snapshot = {
        command = "stack/bin/vm-snapshot.sh";
        environment.STACK_VM = "http://${addr port.victoriametrics}";
        depends_on = {
          canary.condition = "process_completed";
          victoriametrics.condition = "process_healthy";
        };
        availability.restart = "no";
      };
    };

    echo = {
      echo-server = {
        command = "echo-server --addr ${host} --port ${toString port.echo-server}";
      };
      echo-proxy = {
        command = "echo-proxy --config /dev/null run";
        environment = {
          ECHO_PROXY_LISTEN = addr port.echo-proxy;
          ECHO_PROXY_UPSTREAM = addr port.echo-server;
          ECHO_PROXY_SUBBIT__GATE = addr port.gate;
        };
        depends_on = {
          echo-server.condition = "process_started";
          subbit-gate.condition = "process_healthy";
        };
        readiness_probe = httpReady port.echo-proxy "/v1/terms";
      };
      console = {
        command = "stack/bin/echo-console.sh ${toString port.echo-console} ${echoUrls}";
        depends_on = {
          echo-proxy.condition = "process_healthy";
          subbit-index.condition = "process_healthy";
        };
        readiness_probe = httpReady port.echo-console "/dev-store.json";
      };
      smoke = {
        command = "stack/bin/echo-smoke.sh ${echoUrls} http://${addr port.claim-telemetry}";
        disabled = true;
        availability.restart = "no";
        depends_on = {
          echo-proxy.condition = "process_healthy";
          subbit-claim.condition = "process_healthy";
        };
      };
    };

    # The DDD demo (devnet): server, chat app, paid-write proxy and Subbit console.
    ddd = {
      ddd-server = {
        command = "ddd-server --listen ${addr port.ddd-server} --data ${runs}/current/ddd.redb";
        readiness_probe = httpReady port.ddd-server "/ddd/v1/";
      };
      ddd-app = {
        command = "darkhttpd \"$STACK_DDD_APP\" --addr ${host} --port ${toString port.ddd-app} --no-listing";
        readiness_probe = httpReady port.ddd-app "/";
      };
      ddd-proxy = {
        command = "node stack/apps/ddd/proxy/server.mjs ${toString port.ddd-proxy} http://${addr port.ddd-server} http://${addr port.gate} stack/apps/ddd/web";
        depends_on = {
          ddd-server.condition = "process_healthy";
          subbit-gate.condition = "process_healthy";
        };
        readiness_probe = httpReady port.ddd-proxy "/v1/terms";
      };
      # The test store carries the provider's terms, so it waits for the proxy.
      ddd-console = {
        command = "stack/bin/ddd-console.sh ${toString port.ddd-console} ${dddUrls}";
        depends_on = {
          ddd-proxy.condition = "process_healthy";
          subbit-index.condition = "process_healthy";
        };
        readiness_probe = httpReady port.ddd-console "/dev-store.json";
      };
      # Started on demand, from the TUI or `process-compose process start ddd-smoke`.
      ddd-smoke = {
        command = "stack/bin/ddd-smoke.sh ${dddUrls} http://${addr port.claim-telemetry}";
        disabled = true;
        availability.restart = "no";
        depends_on = {
          ddd-proxy.condition = "process_healthy";
          subbit-claim.condition = "process_healthy";
        };
      };
    };
  };

  # Every process writes its own lines, verbatim, to `<run>/<process>.log`. Not on a bare
  # merge entry (no `command`): that is another fragment's process, logged there.
  logged = name: p:
    p
    // lib.optionalAttrs (p ? command) {
      log_location = "${runs}/current/${name}.log";
      log_configuration = {
        disable_json = true;
        no_metadata = true;
        no_color = true;
        fields_order = ["message"];
        flush_each_line = true;
      };
    };
  # process-compose's own format: environments as `K=V` lists.
  render = name: processes:
    yaml.generate "${name}.yaml" {
      version = "0.5";
      processes = lib.mapAttrs (name: p:
        logged name p
        // lib.optionalAttrs (p ? environment) {
          environment = lib.mapAttrsToList (k: v: "${k}=${v}") p.environment;
        })
      processes;
    };
in {
  inherit scrapeConfig;
  fragments = lib.mapAttrs render fragments;
  # Every fragment and the scrape config, at their paths under stack/compose/.
  compose = pkgs.linkFarm "stack-compose" (
    lib.mapAttrsToList (name: path: {
      name = "${name}.yaml";
      inherit path;
    }) (lib.mapAttrs render fragments)
    ++ [
      {
        name = "victoriametrics.yml";
        path = scrapeConfig;
      }
    ]
  );
}
