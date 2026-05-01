//! TurboEdit MCP Server
//!
//! LLM-optimized file editing server with SEARCH/REPLACE blocks

pub mod cli;
pub mod server_runtime;
pub mod tools;

pub use tools::TurboEditServer;
