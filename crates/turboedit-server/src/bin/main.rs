//! TurboEdit MCP Server CLI

use clap::Parser;
use opentelemetry::global;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use std::path::PathBuf;
use turboedit_server::TurboEditServer;
use turbomcp_server::McpHandlerExt;
use turbomcp_telemetry::TelemetryConfig;

/// TurboEdit - LLM-optimized file editing server
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Working directory for file operations
    #[arg(short, long, env = "TURBOEDIT_WORKING_DIR")]
    working_dir: Option<PathBuf>,

    /// Transport mode (stdio, http, websocket)
    #[arg(short, long, default_value = "stdio")]
    transport: String,

    /// HTTP/WebSocket server port
    #[arg(long, default_value = "3000")]
    port: u16,

    /// Log level (trace, debug, info, warn, error)
    #[arg(long, default_value = "info")]
    log_level: String,

    /// Enable OpenTelemetry metrics collection
    #[arg(long, env = "TURBOEDIT_METRICS")]
    enable_metrics: bool,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();

    // Initialize logging
    let _telemetry_guard = if args.transport == "stdio" {
        // STDIO: Use structured JSON logging to stderr
        let config = TelemetryConfig::builder()
            .service_name("turboedit")
            .service_version(env!("CARGO_PKG_VERSION"))
            .log_level(args.log_level.clone())
            .build();

        Some(
            config
                .init()
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error>)?,
        )
    } else {
        // HTTP/WebSocket: Use simple logger
        use simple_logger::SimpleLogger;

        let level = match args.log_level.as_str() {
            "trace" => log::LevelFilter::Trace,
            "debug" => log::LevelFilter::Debug,
            "info" => log::LevelFilter::Info,
            "warn" => log::LevelFilter::Warn,
            "error" => log::LevelFilter::Error,
            _ => log::LevelFilter::Info,
        };

        SimpleLogger::new()
            .with_level(level)
            .with_utc_timestamps()
            .init()?;
        None
    };

    log::info!("TurboEdit MCP Server v{}", env!("CARGO_PKG_VERSION"));
    log::info!("Transport: {}", args.transport);

    // Initialize OpenTelemetry metrics if enabled
    let _meter_provider: Option<SdkMeterProvider> = if args.enable_metrics {
        log::info!("Initializing OpenTelemetry metrics");
        let provider = SdkMeterProvider::default();
        global::set_meter_provider(provider.clone());

        // Initialize TurboEdit metrics with the global meter
        let meter = global::meter("turboedit");
        turboedit_tools::init_metrics(&meter);
        log::info!("OpenTelemetry metrics initialized");

        Some(provider)
    } else {
        None
    };

    // Determine working directory
    let working_dir = if let Some(dir) = args.working_dir {
        dir
    } else {
        std::env::current_dir()?
    };

    log::info!("Working directory: {:?}", working_dir);

    // Create server
    let server = TurboEditServer::new(&working_dir);

    // Start server with appropriate transport
    match args.transport.as_str() {
        "stdio" => {
            log::info!("Running in STDIO mode for MCP protocol");
            server.run_stdio().await?;
        }
        #[cfg(feature = "http")]
        "http" => {
            let addr = format!("127.0.0.1:{}", args.port);
            log::info!("Running HTTP server on {}", addr);
            server.run_http(&addr).await?;
        }
        #[cfg(feature = "websocket")]
        "websocket" => {
            let addr = format!("127.0.0.1:{}", args.port);
            log::info!("Running WebSocket server on {}", addr);
            server.run_websocket(&addr).await?;
        }
        transport => {
            #[cfg(not(feature = "http"))]
            if transport == "http" {
                return Err("HTTP transport not enabled. Rebuild with --features http".into());
            }
            #[cfg(not(feature = "websocket"))]
            if transport == "websocket" {
                return Err(
                    "WebSocket transport not enabled. Rebuild with --features websocket".into(),
                );
            }
            return Err(format!(
                "Unknown transport '{}'. Valid options: stdio{}{}",
                transport,
                if cfg!(feature = "http") { ", http" } else { "" },
                if cfg!(feature = "websocket") {
                    ", websocket"
                } else {
                    ""
                },
            )
            .into());
        }
    }

    Ok(())
}
