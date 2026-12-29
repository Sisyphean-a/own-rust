use super::*;

#[test]
fn rejects_modified_ciphertext_and_wrong_context() -> Result<()> {
    let key = crypto::parse(&recovery_code()?)?;
    let mut bytes = seal(&key, "snippets-v1:1", &"private text")?;
    assert!(open::<String>(&key, "snippets-v1:2", bytes.clone()).is_err());
    assert!(open::<String>(&key, "snippets-local-v1", bytes.clone()).is_err());
    bytes[13] ^= 1;
    assert!(open::<String>(&key, "snippets-v1:1", bytes).is_err());
    Ok(())
}

#[cfg(all(windows, feature = "server"))]
#[tokio::test]
async fn two_devices_offline_conflict_recovery_and_trash() -> Result<()> {
    use crate::{
        client::{api::OfficialClient, config::AppPaths},
        server::{
            api::router,
            config::{ConfigOverrides, ServerConfig},
            state::ServerState,
        },
    };
    use worker::{authorize, sync};
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let config = ServerConfig::load(ConfigOverrides {
        content_root: Some(root.join("server")),
        username: Some("user".into()),
        password: Some("pass".into()),
        ..Default::default()
    })?;
    let server = ServerState::new(config).await?;
    let store = server.snippets.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let task = tokio::spawn(async move { axum::serve(listener, router(server)).await.unwrap() });
    let api = OfficialClient::new(&url, "user", "pass", false, 5, true).await?;
    let a = AppPaths::resolve(Some(root.join("a")))?;
    let b = AppPaths::resolve(Some(root.join("b")))?;
    let scope = &"a".repeat(64);
    let db = |p| database(p, scope);
    let load = |p| -> Result<Vault> { Vault::load(db(p)?)?.context("未授权") };
    let code = recovery_code()?;
    let wrap = |code: &str| device_key(&crypto::parse(code)?, true);
    authorize(&api, db(&a)?, wrap(&code)?, true).await?;
    let secret = "private-test-snippet\r\n  second line";
    let (generation, lib) = edit(&a, scope, 1, |l| {
        l.save(
            None,
            Entry {
                body: secret.into(),
                category: "服务器".into(),
                ..Default::default()
            },
        )
    })?;
    let id = lib.entries.keys().next().unwrap().clone();
    assert!(edit(&a, scope, 1, |l| l.rename("服务器", "过时")).is_err());
    assert_eq!(read(&a, scope)?.unwrap().0, generation);
    sync(&api, load(&a)?).await?;
    let data = store.snapshot(None)?.data;
    assert!(!data.windows(12).any(|s| s == b"private-test"));
    let disk = std::fs::read(a.data_dir.join("snippets").join(format!("{scope}.db")))?;
    assert!(!disk.windows(12).any(|s| s == b"private-test"));
    assert!(
        authorize(&api, db(&b)?, wrap(&recovery_code()?)?, false)
            .await
            .is_err()
    );
    assert!(read(&b, scope)?.is_none());
    authorize(&api, db(&b)?, wrap(&code)?, false).await?;
    assert_eq!(load(&b)?.state.current.entries[&id].body, secret);
    for (p, value) in [(&a, "local-a"), (&b, "local-b")] {
        edit(p, scope, load(p)?.generation, |l| {
            l.entries.get_mut(&id).unwrap().body = value.into();
            Ok(())
        })?;
    }
    sync(&api, load(&a)?).await?;
    sync(&api, load(&b)?).await?;
    sync(&api, load(&a)?).await?;
    let library = load(&a)?.state.current;
    assert_eq!(library.entries.len(), 2);
    assert!(
        library
            .entries
            .values()
            .any(|e| e.body == "local-b" && e.title.contains("冲突副本"))
    );
    assert_eq!(library.entries[&id].body, "local-a");
    edit(&a, scope, load(&a)?.generation, |l| {
        l.entries.get_mut(&id).unwrap().deleted = true;
        l.rename("服务器", "")
    })?;
    sync(&api, load(&a)?).await?;
    sync(&api, load(&b)?).await?;
    let item = &load(&b)?.state.current.entries[&id];
    assert!(item.deleted && item.category.is_empty());
    edit(&b, scope, load(&b)?.generation, |l| {
        l.entries.get_mut(&id).unwrap().deleted = false;
        Ok(())
    })?;
    sync(&api, load(&b)?).await?;
    sync(&api, load(&a)?).await?;
    assert!(!load(&a)?.state.current.entries[&id].deleted);
    task.abort();
    let _ = task.await;
    edit(&a, scope, load(&a)?.generation, |l| {
        l.save(
            None,
            Entry {
                body: "offline".into(),
                ..Default::default()
            },
        )
    })?;
    assert!(sync(&api, load(&a)?).await.is_err());
    assert!(
        load(&a)?
            .state
            .current
            .entries
            .values()
            .any(|e| e.body == "offline")
    );
    Ok(())
}
