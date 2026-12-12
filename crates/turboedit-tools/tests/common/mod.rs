use turboedit_tools::FileToolsConfig;

// Each test runs on its own harness thread. Keep real SQLite databases
// outside both the workspace under test and the developer's home.
pub fn config() -> FileToolsConfig {
    thread_local! {
        static STATE: tempfile::TempDir = tempfile::tempdir().unwrap();
    }
    FileToolsConfig {
        snapshot_dir: Some(STATE.with(|dir| dir.path().to_owned())),
        ..FileToolsConfig::default()
    }
}
