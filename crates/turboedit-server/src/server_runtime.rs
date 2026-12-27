//! Boot the MCP server with the selected TurboMCP 4 transport.

use opentelemetry::global;
#[cfg(not(feature = "otlp"))]
use opentelemetry_sdk::metrics::SdkMeterProvider;
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

use crate::TurboEditServer;
use crate::cli::{LogFormat, ServeArgs};
use turboedit_tools::{PolicyConfig, RootResolver};
use turbomcp::prelude::{IntoServerBuilder, stdio};

/// Run the MCP server with the chosen transport.
///
/// Returns once the transport shuts down cleanly.
pub async fn run(
    roots: RootResolver,
    allow_runtime_roots: bool,
    policy: PolicyConfig,
    args: ServeArgs,
    legacy_tools: bool,
    log_level: &str,
    log_format: LogFormat,
) -> anyhow::Result<()> {
    #[cfg(feature = "otlp")]
    let _otlp_guard = {
        let config = turbomcp_telemetry::OtlpConfig::new("turboedit");
        let guard = turbomcp_telemetry::init_otlp_providers(config)
            .map_err(|e| anyhow::anyhow!("OTLP init: {e}"))?;
        let subscriber = tracing_subscriber::registry()
            .with(env_filter(log_level))
            .with(guard.tracing_layer());
        match log_format {
            LogFormat::Text => subscriber
                .with(fmt::layer().with_writer(std::io::stderr))
                .try_init(),
            LogFormat::Json => subscriber
                .with(fmt::layer().json().with_writer(std::io::stderr))
                .try_init(),
        }
        .map_err(|e| anyhow::anyhow!("tracing init: {e}"))?;
        guard
    };

    #[cfg(not(feature = "otlp"))]
    init_tracing(log_level, log_format);

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        transport = %args.transport,
        working_dir = %roots.default_path().display(),
        roots = ?roots.list(),
        "starting TurboEdit MCP server"
    );

    // OTLP installs its own meter provider. Without OTLP, keep a local
    // provider alive for the duration of the server so custom instruments
    // have a valid destination.
    #[cfg(not(feature = "otlp"))]
    let _meter_provider: Option<SdkMeterProvider> = if args.enable_metrics {
        tracing::info!("initializing OpenTelemetry metrics");
        let provider = SdkMeterProvider::default();
        global::set_meter_provider(provider.clone());
        let meter = global::meter("turboedit");
        turboedit_tools::init_metrics(&meter);
        Some(provider)
    } else {
        None
    };

    #[cfg(feature = "otlp")]
    if args.enable_metrics {
        let meter = global::meter("turboedit");
        turboedit_tools::init_metrics(&meter);
    }

    let server = TurboEditServer::with_root_resolver(roots, allow_runtime_roots, policy)
        .catalog(legacy_tools)
        .await
        .map_err(|e| anyhow::anyhow!("catalog: {e}"))?;

    match args.transport.as_str() {
        "stdio" => server
            .into_server()
            .serve(stdio())
            .await
            .map_err(|e| anyhow::anyhow!("stdio: {e}"))?,
        #[cfg(feature = "http")]
        "http" => {
            use turbomcp::http::{Http, HttpConfig};

            let addr = parse_addr(&args.bind, args.port)?;
            if !addr.ip().is_loopback() {
                tracing::warn!(
                    %addr,
                    transport = "http",
                    "binding HTTP transport to a non-loopback address without built-in TLS or authentication; place it behind an authenticated TLS reverse proxy"
                );
            }
            tracing::info!(%addr, "serving MCP over HTTP");
            server
                .into_server()
                .serve(Http::bind(addr).with_config(HttpConfig::new()))
                .await
                .map_err(|e| anyhow::anyhow!("http: {e}"))?;
        }
        #[cfg(feature = "websocket")]
        "websocket" => {
            use turbomcp::http::{Http, HttpConfig, WebSocketConfig};

            let addr = parse_addr(&args.bind, args.port)?;
            if !addr.ip().is_loopback() {
                tracing::warn!(
                    %addr,
                    transport = "websocket",
                    "binding WebSocket transport to a non-loopback address without built-in TLS or authentication; place it behind an authenticated TLS reverse proxy"
                );
            }
            tracing::info!(%addr, path = "/ws", "serving MCP over WebSocket");
            let config = HttpConfig::new().with_websocket(WebSocketConfig::new("/ws"));
            server
                .into_server()
                .serve(Http::bind(addr).with_config(config))
                .await
                .map_err(|e| anyhow::anyhow!("websocket: {e}"))?;
        }
        other => {
            let mut valid = vec!["stdio"];
            if cfg!(feature = "http") {
                valid.push("http");
            }
            if cfg!(feature = "websocket") {
                valid.push("websocket");
            }
            return Err(anyhow::anyhow!(
                "unknown transport `{other}`; valid transports: {}",
                valid.join(", ")
            ));
        }
    }

    Ok(())
}

#[cfg(any(test, feature = "http", feature = "websocket"))]
fn parse_addr(bind: &str, port: u16) -> anyhow::Result<std::net::SocketAddr> {
    use std::net::{IpAddr, SocketAddr, ToSocketAddrs};

    let unbracketed = bind
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(bind);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }

    (unbracketed, port)
        .to_socket_addrs()
        .map_err(|e| anyhow::anyhow!("invalid bind address `{bind}:{port}`: {e}"))?
        .next()
        .ok_or_else(|| anyhow::anyhow!("bind address `{bind}:{port}` resolved to no addresses"))
}

#[cfg(not(feature = "otlp"))]
fn init_tracing(log_level: &str, log_format: LogFormat) {
    let registry = tracing_subscriber::registry().with(env_filter(log_level));
    match log_format {
        LogFormat::Text => {
            let _ = registry
                .with(fmt::layer().with_writer(std::io::stderr))
                .try_init();
        }
        LogFormat::Json => {
            let _ = registry
                .with(fmt::layer().json().with_writer(std::io::stderr))
                .try_init();
        }
    }
}

fn env_filter(log_level: &str) -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::try_new(log_level).unwrap_or_else(|_| EnvFilter::new("warn"))
    })
}

#[cfg(test)]
mod tests {
    use super::parse_addr;

    #[test]
    fn parses_ipv4_ipv6_and_hostname_binds() {
        assert_eq!(parse_addr("127.0.0.1", 3000).unwrap().port(), 3000);
        assert!(parse_addr("::1", 3000).unwrap().is_ipv6());
        assert!(parse_addr("[::1]", 3000).unwrap().is_ipv6());
        assert!(parse_addr("localhost", 3000).is_ok());
    }
}
