use super::*;
use crate::{
    client::{
        api::OfficialClient,
        config::{ClientConfig, ServerType},
    },
    core::hash::sha256_hex_upper,
};
use reqwest::{Method, Response, StatusCode};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

fn revision(response: &Response) -> Result<u64> {
    response
        .headers()
        .get("x-revision")
        .context("请升级 Rust SyncClipboard 服务端以支持文本库")?
        .to_str()?
        .parse()
        .context("文本库版本无效")
}
fn label(rev: u64) -> String {
    format!("snippets-v1:{rev}")
}
async fn encrypted_body(mut response: Response) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= crate::core::MAX_SNIPPET_BYTES,
            "服务端文本库超过 4 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
async fn upload(api: &OfficialClient, key: &Key, rev: u64, library: &Library) -> Result<()> {
    let body = seal(key, &label(rev + 1), library)?;
    ensure!(
        body.len() <= crate::core::MAX_SNIPPET_BYTES,
        "合并后整库超过 4 MiB，已保存在本机，请缩短正文再同步"
    );
    let response = api
        .snippets_request(Method::PUT)?
        .header("x-revision", rev)
        .body(body)
        .send()
        .await?;
    ensure!(
        response.status() != StatusCode::CONFLICT,
        "其他设备已更新，等待重新对账"
    );
    let response = response.error_for_status()?;
    ensure!(
        response.status() == StatusCode::OK && revision(&response)? == rev + 1,
        "服务端未确认保存"
    );
    Ok(())
}
pub(super) async fn authorize(
    api: &OfficialClient,
    db: Connection,
    wrapped: Vec<u8>,
    create: bool,
) -> Result<()> {
    let key = unwrap_key(&wrapped)?;
    if let Some(data) = db
        .query_row("SELECT data FROM vault", [], |r| r.get::<_, Vec<u8>>(0))
        .optional()?
    {
        ensure!(!create, "本机已有文本库");
        let _: State = open(&key, "snippets-local-v1", data)?;
        db.execute("UPDATE vault SET wrapped=?", [wrapped])?;
        return Ok(());
    }
    let response = api
        .snippets_request(Method::GET)?
        .send()
        .await?
        .error_for_status()?;
    ensure!(response.status() == StatusCode::OK, "服务端未返回有效快照");
    let rev = revision(&response)?;
    let state = if create {
        ensure!(rev == 0, "远端已有文本库，请使用原恢复码授权");
        upload(api, &key, 0, &Library::default()).await?;
        State {
            revision: 1,
            ..Default::default()
        }
    } else {
        ensure!(rev > 0, "远端没有文本库，请先创建");
        let base: Library = open(&key, &label(rev), encrypted_body(response).await?)?;
        State {
            revision: rev,
            current: base.clone(),
            base,
        }
    };
    let encrypted = seal(&key, "snippets-local-v1", &state)?;
    db.execute(
        "INSERT INTO vault VALUES(1,?,1,?)",
        params![wrapped, encrypted],
    )?;
    Ok(())
}
pub(super) async fn sync(api: &OfficialClient, mut vault: Vault) -> Result<u64> {
    let response = api
        .snippets_request(Method::GET)?
        .header("x-revision", vault.state.revision)
        .send()
        .await?
        .error_for_status()?;
    let rev = revision(&response)?;
    if response.status() == StatusCode::NOT_MODIFIED {
        ensure!(rev == vault.state.revision, "服务端版本确认不一致");
    } else {
        ensure!(response.status() == StatusCode::OK, "服务端未返回有效快照");
        ensure!(
            rev > vault.state.revision,
            "远端版本回退，已保留本机数据并暂停上传"
        );
        let remote = open(&vault.key, &label(rev), encrypted_body(response).await?)?;
        vault.state.merge(remote, rev);
        vault.commit()?;
    }
    if vault.state.base != vault.state.current {
        upload(api, &vault.key, vault.state.revision, &vault.state.current).await?;
        vault.state.revision += 1;
        vault.state.base.clone_from(&vault.state.current);
        vault.commit()?;
    }
    Ok(vault.generation)
}
async fn cycle(
    paths: &AppPaths,
    no_proxy: bool,
    cmd: Command,
    status: &mut Status,
    tx: &watch::Sender<Status>,
) -> Result<()> {
    let c = ClientConfig::load(paths)?;
    let s = &c.server;
    ensure!(
        s.is_configured() && matches!(s.server_type, ServerType::Official),
        "请先配置 Rust SyncClipboard 服务端"
    );
    let api = OfficialClient::new(
        &s.server_address,
        &s.user_name,
        &s.password,
        c.sync.ignore_certificate_errors,
        c.sync.timeout_seconds,
        no_proxy || !c.sync.use_system_proxy,
    )
    .await?;
    status.scope = sha256_hex_upper(format!("{}\n{}", api.base_url(), api.username()).as_bytes());
    if let Command::Authorize {
        scope,
        wrapped,
        create,
    } = cmd
    {
        ensure!(scope == status.scope, "服务器已切换，请重新授权");
        status.message = "正在授权…".into();
        tx.send_replace(status.clone());
        authorize(&api, database(paths, &scope)?, wrapped, create).await?;
    }
    let Some(vault) = Vault::load(database(paths, &status.scope)?)? else {
        status.message = "尚未授权".into();
        return Ok(());
    };
    status.generation = vault.generation;
    status.message = "正在同步…".into();
    if tx.borrow().generation != vault.generation || tx.borrow().scope != status.scope {
        tx.send_replace(status.clone());
    }
    status.generation = sync(&api, vault).await?;
    status.message = "已同步".into();
    Ok(())
}
pub(crate) struct Worker {
    pub commands: mpsc::UnboundedSender<Command>,
    pub updates: watch::Receiver<Status>,
}
impl Worker {
    pub fn new(paths: AppPaths, no_proxy: bool) -> Result<Self> {
        let (commands, mut rx) = mpsc::unbounded_channel();
        let (tx, updates) = watch::channel(Status::default());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        std::thread::Builder::new()
            .name("snippets".into())
            .spawn(move || {
                runtime.block_on(async move {
                    let mut delay = 0;
                    loop {
                        let cmd = tokio::select! {
                            cmd=rx.recv()=>match cmd {Some(c)=>c,None=>break},
                            _=tokio::time::sleep(Duration::from_secs(delay))=>Command::Refresh,
                        };
                        let mut status = Status::default();
                        let result = cycle(&paths, no_proxy, cmd, &mut status, &tx).await;
                        delay = if let Err(e) = result {
                            status.message = format!("同步失败 · {e:#}");
                            5
                        } else {
                            15
                        };
                        tx.send_if_modified(|old| {
                            if *old == status {
                                false
                            } else {
                                *old = status;
                                true
                            }
                        });
                    }
                })
            })?;
        Ok(Self { commands, updates })
    }
}
