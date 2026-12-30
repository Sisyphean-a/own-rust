#![cfg(feature = "server")]
async fn app(dir: &std::path::Path) -> axum::Router {
    let state = ServerState::new(
        ServerConfig::load(ConfigOverrides {
            content_root: Some(dir.join("server")),
            port: Some(0),
            bind_address: Some("127.0.0.1".into()),
            username: Some("user".into()),
            password: Some("pass".into()),
            ..Default::default()
        })
        .unwrap(),
    )
    .await
    .unwrap();
    router(state)
}

#[tokio::test]
async fn discover_join_and_narrow_without_deleting_or_expanding_peer_access() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = ClientConfig::default();
    config.server.server_address = format!("http://{}", listener.local_addr().unwrap());
    config.server.user_name = "user".into();
    config.server.password = "pass".into();
    let service = app(dir).await;
    let handle = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let mut a = Session::open(
        &AppPaths::resolve(Some(dir.join("a"))).unwrap(),
        &config,
        true,
    )
    .await
    .unwrap();
    let mut b = Session::open(
        &AppPaths::resolve(Some(dir.join("b"))).unwrap(),
        &config,
        true,
    )
    .await
    .unwrap();
    let source = dir.join("source");
    let target = dir.join("target");
    fs::create_dir_all(source.join("skills")).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(source.join("rules"), "office").unwrap();
    fs::write(target.join("rules"), "home").unwrap();
    fs::write(target.join("auth.json"), "secret").unwrap();
    let mut task = Task {
        name: "配置".into(),
        root: source.clone(),
        include: vec!["skills/".into(), "rules".into()],
    };
    a.command(Action::Create(task.clone())).await.unwrap();
    refresh(&mut a).await;
    refresh(&mut b).await;
    let offer = &b.status().available[0];
    assert_eq!(offer.count, 1);
    assert_eq!(offer.include, task.include);
    b.command(Action::Join(Task {
        name: offer.name.clone(),
        root: target.clone(),
        include: offer.include.clone(),
    }))
    .await
    .unwrap();
    refresh(&mut b).await;
    let c = b.status().conflicts[0].clone();
    assert_eq!(fs::read(target.join("rules")).unwrap(), b"home");
    b.command(Action::Choose(c, false)).await.unwrap();
    fs::write(source.join("skills/new"), "skill").unwrap();
    refresh(&mut a).await;
    refresh(&mut a).await;
    refresh(&mut b).await;
    assert_eq!(fs::read(target.join("skills/new")).unwrap(), b"skill");
    task.include = vec!["rules".into(), "auth.json".into()];
    a.command(Action::Edit(task)).await.unwrap();
    refresh(&mut b).await;
    refresh(&mut b).await;
    refresh(&mut a).await;
    assert!(target.join("skills/new").exists());
    assert!(!source.join("auth.json").exists());
    b.command(Action::Leave("配置".into())).await.unwrap();
    refresh(&mut b).await;
    assert_eq!(b.status().available[0].include, vec!["rules", "auth.json"]);
    handle.abort();
}

#[cfg(feature = "gui")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_retries_without_clipboard_or_manual_refresh() {
    use std::time::Duration;
    use syncclipboard::client::desktop::DesktopController;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::resolve(Some(tmp.path().join("client"))).unwrap();
    let root = tmp.path().join("notes");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("note.md"), "offline edit").unwrap();
    let mut config = ClientConfig::default();
    config.sync.sync_switch_on = false;
    config.server.server_address = format!("http://{}", listener.local_addr().unwrap());
    config.server.user_name = "user".into();
    config.server.password = "pass".into();
    config.save(&paths).unwrap();
    let mut seed = Session::open(&paths, &config, true).await.unwrap();
    let join = seed.command(Action::Join(Task {
        name: "notes".into(),
        root,
        include: vec!["note.md".into()],
    }));
    let (result, ()) = tokio::join!(join, async {
        drop(listener.accept().await.unwrap());
    });
    assert!(result.is_err());
    drop(seed);
    let mut controller = DesktopController::new(paths, true).unwrap();
    drop(
        tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap(),
    );
    let service = app(tmp.path()).await;
    let server = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            controller.tick();
            if let Some(file) = controller.state.files.files.first() {
                assert_eq!(file.path, "note.md");
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    tokio::task::spawn_blocking(move || drop(controller))
        .await
        .unwrap();
    server.abort();
}
use std::fs;
use syncclipboard::client::{
    config::{AppPaths, ClientConfig},
    file_sync::{Action, Session, Task, TaskPhase},
};
use syncclipboard::server::{
    api::router,
    config::{ConfigOverrides, ServerConfig},
    state::ServerState,
};

async fn refresh(s: &mut Session) {
    s.command(Action::Refresh).await.unwrap();
}

#[tokio::test]
async fn offline_start_reconnect_conflict_delete_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let a = AppPaths::resolve(Some(dir.join("a"))).unwrap();
    let b = AppPaths::resolve(Some(dir.join("b"))).unwrap();
    let work = dir.join("work");
    let home = dir.join("home");
    fs::create_dir(&work).unwrap();
    fs::create_dir(&home).unwrap();
    let path = work.join("rules.md");
    let copy = home.join("rules.md");
    fs::write(&path, "one\ntwo\nthree\n").unwrap();
    fs::write(work.join("auth.json"), "secret").unwrap();
    let addr = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let mut config = ClientConfig::default();
    config.server.server_address = format!("http://{addr}");
    config.server.user_name = "user".into();
    config.server.password = "pass".into();
    let mut left = Session::open(&a, &config, true).await.unwrap();
    let join = |root| {
        Action::Join(Task {
            name: "pi".into(),
            root,
            include: vec!["rules.md".into()],
        })
    };
    assert!(left.command(join(work.clone())).await.is_err());
    assert_eq!(left.status().phases["pi"], TaskPhase::Failed);
    assert!(path.exists());
    let service = app(dir).await;
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    let handle = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let anonymous = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{addr}/api/file-sync/heads"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), reqwest::StatusCode::UNAUTHORIZED);
    refresh(&mut left).await;
    assert_eq!(left.status().phases["pi"], TaskPhase::Pending);
    refresh(&mut left).await;
    assert_eq!(left.status().phases["pi"], TaskPhase::Synced);
    let mut right = Session::open(&b, &config, true).await.unwrap();
    right.command(join(home.clone())).await.unwrap();
    assert_eq!(fs::read(&path).unwrap(), fs::read(&copy).unwrap());
    assert!(!home.join("auth.json").exists());
    for text in ["draft\ntwo\nthree\n", "middle\ntwo\nthree\n"] {
        fs::write(&path, text).unwrap();
        refresh(&mut left).await;
        refresh(&mut left).await;
        refresh(&mut right).await;
        assert_eq!(fs::read_to_string(&copy).unwrap(), text);
    }
    left.command(Action::History("pi".into(), "rules.md".into()))
        .await
        .unwrap();
    assert_eq!(
        left.status()
            .history
            .iter()
            .map(|h| h.version)
            .collect::<Vec<_>>(),
        [3, 1]
    );
    fs::write(&path, "A\ntwo\nthree\n").unwrap();
    fs::write(&copy, "middle\ntwo\nB\n").unwrap();
    drop(right);
    refresh(&mut left).await;
    refresh(&mut left).await;
    // 服务端已回收 v3，离线设备重启后仍能基于本地副本自动合并。
    right = Session::open(&b, &config, true).await.unwrap();
    refresh(&mut right).await;
    refresh(&mut right).await;
    refresh(&mut left).await;
    assert_eq!(fs::read_to_string(&path).unwrap(), "A\ntwo\nB\n");
    fs::write(&path, "office").unwrap();
    fs::write(&copy, "home").unwrap();
    refresh(&mut left).await;
    refresh(&mut left).await;
    refresh(&mut right).await;
    refresh(&mut right).await;
    let conflict = right.status().conflicts[0].clone();
    assert_eq!(right.status().phases["pi"], TaskPhase::Conflict);
    assert!(conflict.preview.contains("office"));
    right
        .command(Action::Choose(conflict, false))
        .await
        .unwrap();
    right = Session::open(&b, &config, true).await.unwrap();
    refresh(&mut right).await;
    assert!(right.status().conflicts.is_empty());
    assert_eq!(right.status().phases["pi"], TaskPhase::Synced);
    assert_eq!(fs::read(&copy).unwrap(), b"office");
    fs::remove_file(&copy).unwrap();
    refresh(&mut right).await;
    refresh(&mut right).await;
    refresh(&mut left).await;
    assert!(!path.exists());
    left.command(Action::History("pi".into(), "rules.md".into()))
        .await
        .unwrap();
    let version = left.status().files[0].version;
    let initial = left.status().history.last().unwrap().clone();
    left.command(Action::Restore(initial, version))
        .await
        .unwrap();
    refresh(&mut right).await;
    assert_eq!(fs::read(&copy).unwrap(), b"one\ntwo\nthree\n");
    assert!(right.status().files[0].version > version);
    let bases = fs::read_dir(b.data_dir.join("file-sync"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("bases");
    assert_eq!(fs::read_dir(&bases).unwrap().count(), 1);
    // 没有共同副本时，即使改动分属不同行也不自动覆盖。
    fs::remove_dir_all(&bases).unwrap();
    fs::write(&path, "new\ntwo\nthree\n").unwrap();
    fs::write(&copy, "one\ntwo\nlocal\n").unwrap();
    refresh(&mut left).await;
    refresh(&mut left).await;
    refresh(&mut right).await;
    refresh(&mut right).await;
    assert_eq!(right.status().phases["pi"], TaskPhase::Conflict);
    assert_eq!(fs::read(&copy).unwrap(), b"one\ntwo\nlocal\n");
    assert!(
        right
            .command(Action::Join(Task {
                name: "escape".into(),
                root: home,
                include: vec!["../outside".into()]
            }))
            .await
            .is_err()
    );
    handle.abort();
}
