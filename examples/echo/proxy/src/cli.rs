use std::path::Path;

use clap::{Parser, Subcommand};
use pingora::prelude::*;

use crate::config::{Config, WriteError};
use crate::proxy::EchoProxy;

#[derive(Parser)]
pub struct Cli {
    #[command(flatten)]
    sources: subbit_config::Args,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Write a starter config to file.
    Init,
    /// Run the proxy.
    Run,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {source}", path.display())]
    Write {
        path: std::path::PathBuf,
        source: WriteError,
    },
    #[error("config: {0}")]
    Load(#[from] subbit_config::Error),
}

impl Cli {
    /// Returns only on `init` or a startup failure: `run` serves forever.
    pub fn run(self) -> Result<(), Error> {
        let sources = self
            .sources
            .into_sources(Path::new("echo-proxy-config.toml"), "ECHO_PROXY_");

        if let Cmd::Init = self.cmd {
            let path = sources.first();
            Config::write_default(path).map_err(|source| Error::Write {
                path: path.to_path_buf(),
                source,
            })?;
            println!("wrote starter config to {}", path.display());
            return Ok(());
        }

        let config: Config = sources.load()?;

        let server_conf = pingora::server::configuration::ServerConf {
            // Pingora defaults to 300s; nothing here is worth draining that long.
            grace_period_seconds: Some(1),
            graceful_shutdown_timeout_seconds: Some(1),
            ..Default::default()
        };
        let mut server = Server::new_with_opt_and_conf(None, server_conf);
        server.bootstrap();

        #[cfg(feature = "subbit")]
        let proxy_impl = EchoProxy::new(config.upstream, config.subbit.map(|s| s.into_client()));
        #[cfg(not(feature = "subbit"))]
        let proxy_impl = EchoProxy::new(config.upstream);

        let mut proxy = http_proxy_service(&server.configuration, proxy_impl);
        proxy.add_tcp(&config.listen.to_string());
        server.add_service(proxy);

        tracing::info!(addr = %config.listen, upstream_addr = %config.upstream, "started");
        server.run_forever();
    }
}
