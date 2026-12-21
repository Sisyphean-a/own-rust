#![cfg(feature = "gui")]

use syncclipboard::client::config::{AppPaths, ClientConfig};
use syncclipboard::client::desktop::{Connection, DesktopAction, DesktopController};

#[test]
fn apply_saved_starts_first_remote_reloads_and_respects_manual_stop() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = AppPaths::resolve(Some(dir.path().into()))?;
    let mut desktop = DesktopController::new(paths.clone(), true)?;
    let mut config = ClientConfig::default();
    config.server.server_address = "http://127.0.0.1:0".into();
    config.save(&paths)?;
    desktop.handle(DesktopAction::ApplySaved);
    assert!(desktop.state.running);
    config.sync.history_sync_on = !config.sync.history_sync_on;
    config.save(&paths)?;
    desktop.handle(DesktopAction::ApplySaved);
    assert_eq!(
        desktop.state.active_server.as_ref().unwrap().history_sync,
        config.sync.history_sync_on
    );
    desktop.handle(DesktopAction::Stop);
    desktop.handle(DesktopAction::ApplySaved);
    assert!(!desktop.state.running);
    desktop.handle(DesktopAction::Start);
    assert!(desktop.state.running);
    ClientConfig::default().save(&paths)?;
    desktop.handle(DesktopAction::ApplySaved);
    assert!(!desktop.state.running);
    Ok(())
}

#[test]
fn restart_rejects_missing_server_without_dropping_current_session() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let paths = AppPaths::resolve(Some(dir.path().into()))?;
    let mut config = ClientConfig::default();
    config.server.server_address = "http://127.0.0.1:0".into();
    config.save(&paths)?;
    let mut desktop = DesktopController::new(paths.clone(), true)?;
    assert!(desktop.state.running);
    ClientConfig::default().save(&paths)?;
    desktop.handle(DesktopAction::Restart);
    assert!(desktop.state.running);
    assert!(desktop.state.feedback.as_ref().is_some_and(|f| f.error));
    assert!(desktop.state.status == Connection::Connecting);
    Ok(())
}
