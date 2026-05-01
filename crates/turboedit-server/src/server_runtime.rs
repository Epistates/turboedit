//! Boot the MCP server with a chosen transport.
//!
//! Extracted from `bin/main.rs` so the unified CLI dispatcher in [`crate::cli`]
//! can reuse it without duplicating the logging/telemetry plumbing.

use std::path::PathBuf;

use opentelemetry::global;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use turbomcp_server::McpHandlerExt;
use turbomcp_telemetry::TelemetryConfig;

use crate::TurboEditServer;
use crate::cli::ServeArgs;
use turboedit_tools::PolicyConfig;

/// Run the MCP server with the chosen transport.
///
/// Returns once the transport stops accepting connections (clean shutdown).
pub async fn run(
    working_dir: PathBuf,
    policy: PolicyConfig,
    args: ServeArgs,
    log_level: &str,
) -> anyhow::Result<()> {
    let _telemetry_guard = if args.transport == "stdio" {
        // STDIO: structured JSON logs to stderr so they don't corrupt the
        // protocol stream on stdout.
        let cfg = TelemetryConfig::builder()
            .service_name("turboedit")
            .service_version(env!("CARGO_PKG_VERSION"))
            .log_level(log_level.to_string())
            .build();
        Some(cfg.init().map_err(|e| anyhow::anyhow!("telemetry init: {}", e))?)
    } else {
        use simple_logger::SimpleLogger;
        let level = match log_level {
            "trace" => log::LevelFilter::Trace,
            "debug" => log::LevelFilter::Debug,
            "info" => log::LevelFilter::Info,
            "warn" => log::LevelFilter::Warn,
            "error" => log::LevelFilter::Error,
            _ => log::LevelFilter::Info,
        };
        let _ = SimpleLogger::new()
            .with_level(level)
            .with_utc_timestamps()
            .init();
        None
    };

    log::info!("TurboEdit MCP Server v{}", env!("CARGO_PKG_VERSION"));
    log::info!("Transport: {}", args.transport);
    log::info!("Working directory: {:?}", working_dir);

    let _meter_provider: Option<SdkMeterProvider> = if args.enable_metrics {
        log::info!("Initializing OpenTelemetry metrics");
        let provider = SdkMeterProvider::default();
        global::set_meter_provider(provider.clone());
        let meter = global::meter("turboedit");
        turboedit_tools::init_metrics(&meter);
        Some(provider)
    } else {
        None
    };

    let server = TurboEditServer::with_policy(&working_dir, policy);

    match args.transport.as_str() {
        "stdio" => {
            server
                .run_stdio()
                .await
                .map_err(|e| anyhow::anyhow!("stdio: {}", e))?;
        }
        #[cfg(feature = "http")]
        "http" => {
            let addr = format!("{}:{}", args.bind, args.port);
            log::info!("Running HTTP server on {}", addr);
            server
                .run_http(&addr)
                .await
                .map_err(|e| anyhow::anyhow!("http: {}", e))?;
        }
        #[cfg(feature = "websocket")]
        "websocket" => {
            let addr = format!("{}:{}", args.bind, args.port);
            log::info!("Running WebSocket server on {}", addr);
            server
                .run_websocket(&addr)
                .await
                .map_err(|e| anyhow::anyhow!("websocket: {}", e))?;
        }
        #[cfg(feature = "tcp")]
        "tcp" => {
            let addr = format!("{}:{}", args.bind, args.port);
            log::info!("Running TCP server on {}", addr);
            server
                .run_tcp(&addr)
                .await
                .map_err(|e| anyhow::anyhow!("tcp: {}", e))?;
        }
        #[cfg(feature = "unix")]
        "unix" => {
            let socket = args
                .socket
                .clone()
                .ok_or_else(|| anyhow::anyhow!("--socket PATH required for unix transport"))?;
            log::info!("Running Unix socket server on {:?}", socket);
            let path_str = socket.to_string_lossy().into_owned();
            server
                .run_unix(&path_str)
                .await
                .map_err(|e| anyhow::anyhow!("unix: {}", e))?;
        }
        other => {
            return Err(anyhow::anyhow!(
                "Unknown transport `{}`. Valid: stdio{}{}{}{}",
                other,
                if cfg!(feature = "http") { ", http" } else { "" },
                if cfg!(feature = "websocket") {
                    ", websocket"
                } else {
                    ""
                },
                if cfg!(feature = "tcp") { ", tcp" } else { "" },
                if cfg!(feature = "unix") { ", unix" } else { "" },
            ));
        }
    }

    Ok(())
}
