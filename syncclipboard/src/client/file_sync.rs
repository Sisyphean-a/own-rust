//! 配置文件同步独立于剪贴板；一次只由一个后台任务推进基线。
mod catalog;
mod disk;
pub use catalog::{Offer, SelectionInfo, browse, sensitive};
#[cfg(feature = "gui")]
mod worker;
use super::{
    api::OfficialClient,
    config::{AppPaths, ClientConfig, ServerType},
    file_merge,
};
use crate::core::file_sync::{Change, Head};
use crate::core::hash::sha256_hex_upper as digest;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
#[cfg(feature = "gui")]
pub(crate) use worker::Worker;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Task {
    pub name: String,
    pub root: PathBuf,
    pub include: Vec<String>,
}
impl Task {
    fn accepts(&self, path: &str) -> bool {
        self.include.iter().any(|s| {
            if s.ends_with('/') {
                path.starts_with(s)
            } else {
                s == path
            }
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Conflict {
    pub task: String,
    pub path: String,
    pub version: i64,
    pub local: Option<String>,
    pub remote: Option<String>,
    pub preview: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskPhase {
    Syncing,
    Pending,
    Conflict,
    Failed,
    Synced,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Status {
    #[serde(default)]
    pub phases: BTreeMap<String, TaskPhase>,
    pub scope: String,
    pub tasks: Vec<Task>,
    pub available: Vec<Offer>,
    pub totals: BTreeMap<String, (usize, u64)>,
    pub files: Vec<Head>,
    pub history: Vec<Head>,
    pub conflicts: Vec<Conflict>,
    pub message: String,
    pub action_error: String,
}
#[derive(Serialize, Deserialize)]
pub enum Action {
    Refresh,
    Create(Task),
    Edit(Task),
    Join(Task),
    Leave(String),
    Choose(Conflict, bool),
    History(String, String),
    Restore(Head, i64),
}

#[derive(Serialize, Deserialize)]
struct Binding {
    base: BTreeMap<String, Head>,
    task: Task,
    #[serde(default)]
    published: Option<i64>,
}
#[derive(Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    edit_source: String,
    bindings: BTreeMap<String, Binding>,
}

pub struct Session {
    api: OfficialClient,
    dir: PathBuf,
    store: Store,
    updates: Option<tokio::sync::watch::Sender<Status>>,
    status: Status,
    device: String,
    dirty: bool,
    catalog: BTreeMap<String, (i64, Offer)>,
    pending: BTreeMap<(String, String), Option<String>>,
}
impl Session {
    pub fn status(&self) -> &Status {
        &self.status
    }
    pub async fn open(paths: &AppPaths, c: &ClientConfig, no_proxy: bool) -> Result<Self> {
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
        let scope = digest(format!("{}\n{}", api.base_url(), api.username()).as_bytes());
        let dir = paths.data_dir.join("file-sync").join(&scope);
        let db = dir.join("state.json");
        let store = if db.try_exists()? {
            serde_json::from_slice(&fs::read(db)?)?
        } else {
            Store::default()
        };
        let device = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "desktop".into());
        let mut result = Self {
            api,
            dir,
            store,
            status: Status {
                scope,
                ..Default::default()
            },
            updates: None,
            device,
            dirty: false,
            catalog: BTreeMap::new(),
            pending: Default::default(),
        };
        if result.store.edit_source.is_empty() {
            result.store.edit_source = uuid::Uuid::new_v4().to_string();
            result.save()?;
        }
        result.tasks();
        Ok(result)
    }
    fn tasks(&mut self) {
        self.status.tasks = self
            .store
            .bindings
            .values()
            .map(|v| v.task.clone())
            .collect();
    }
    fn save(&self) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;
        serde_json::to_writer(temp.as_file_mut(), &self.store)?;
        temp.as_file().sync_all()?;
        temp.persist(self.dir.join("state.json"))?;
        Ok(())
    }
    // 基线按内容复用。先落盘再发布 state.json，旧副本只在状态提交后清理。
    fn cache_base(&self, hash: &str, bytes: &[u8]) -> Result<()> {
        ensure!(digest(bytes) == hash, "同步基线内容不一致");
        let dir = self.dir.join("bases");
        fs::create_dir_all(&dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        std::io::Write::write_all(&mut tmp, bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join(hash))?;
        Ok(())
    }
    fn prune_bases(&self) -> Result<()> {
        let dir = self.dir.join("bases");
        if !dir.try_exists()? {
            return Ok(());
        }
        let keep: BTreeSet<_> = self
            .store
            .bindings
            .values()
            .flat_map(|b| b.base.values().filter_map(|h| h.hash.as_deref()))
            .collect();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if let Some(name) = entry.file_name().to_str()
                && crate::core::hash::is_valid_sha256(name)
                && !keep.contains(name)
            {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
    fn bind(&mut self, mut task: Task, editing: bool, creating: bool) -> Result<()> {
        ensure!(
            !task.name.trim().is_empty() && !task.include.is_empty(),
            "请输入名称和同步清单"
        );
        ensure!(
            task.root.is_absolute() && task.root.is_dir(),
            "请选择存在的绝对目录"
        );
        task.root = task.root.canonicalize()?;
        fs::create_dir_all(&self.dir)?;
        let data = self
            .dir
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .canonicalize()?;
        ensure!(
            !task.root.starts_with(&data) && !data.starts_with(&task.root),
            "不能与客户端数据目录重叠"
        );
        for entry in &task.include {
            disk::valid(entry.strip_suffix('/').unwrap_or(entry))?;
        }
        if editing {
            ensure!(
                self.store
                    .bindings
                    .get(&task.name)
                    .is_some_and(|old| old.task.root == task.root),
                "任务已改变，请重新打开"
            );
        }
        for other in &self.status.tasks {
            if editing && other.name == task.name {
                continue;
            }
            ensure!(
                task.name != other.name
                    && !task.root.starts_with(&other.root)
                    && !other.root.starts_with(&task.root),
                "任务名重复或目录重叠"
            );
        }
        disk::scan(&task, &mut BTreeSet::new())?;
        let name = task.name.clone();
        let old = self.store.bindings.remove(&name);
        let base = old
            .as_ref()
            .map(|b| {
                b.base
                    .iter()
                    .filter(|(p, _)| task.accepts(p))
                    .map(|(p, h)| (p.clone(), h.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let published = if creating {
            Some(0)
        } else {
            old.as_ref().and_then(|b| b.published)
        };
        self.store.bindings.insert(
            name.clone(),
            Binding {
                task,
                base,
                published,
            },
        );
        if let Err(e) = self.save() {
            self.store.bindings.remove(&name);
            if let Some(b) = old {
                self.store.bindings.insert(name, b);
            }
            return Err(e);
        }
        self.pending.retain(|(n, _), _| *n != name);
        self.tasks();
        self.prune_bases()
    }
    async fn download(&self, hash: Option<&String>) -> Result<Option<Vec<u8>>> {
        let Some(hash) = hash else { return Ok(None) };
        let mut response = self
            .api
            .file_request(Method::GET, "data")?
            .query(&[("hash", hash)])
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(bytes.len() + chunk.len() <= disk::MAX, "下载超过 4 MiB");
            bytes.extend_from_slice(&chunk);
        }
        ensure!(digest(&bytes) == *hash, "下载校验失败");
        Ok(Some(bytes))
    }
    async fn push(
        &self,
        task: &Task,
        path: &str,
        base: i64,
        data: Option<&[u8]>,
        edit_source: Option<&str>,
    ) -> Result<Head> {
        let change = Change {
            task: task.name.clone(),
            path: path.into(),
            base,
            data: data.map(|b| STANDARD.encode(b)),
            device: self.device.clone(),
            edit_source: edit_source.map(str::to_owned),
        };
        let head: Head = self
            .api
            .file_request(Method::POST, "change")?
            .json(&change)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(
            head.task == task.name
                && head.path == path
                && head.version > base
                && head.hash == data.map(digest),
            "服务端提交结果不一致"
        );
        Ok(head)
    }
    async fn reconcile(
        &mut self,
        task: &Task,
        path: &str,
        remote: Option<&Head>,
        choice: Option<&(Conflict, bool)>,
        previous: Option<Conflict>,
    ) -> Result<()> {
        let base = self.store.bindings[&task.name].base.get(path);
        let mut local = disk::read(task, path)?;
        let hash = local.as_deref().map(digest);
        let version = remote.map_or(0, |h| h.version);
        let key = (task.name.clone(), path.to_string());
        let unchanged = base.is_some_and(|h| h.hash == hash);
        if let Some(b) = base {
            ensure!(
                version > b.version
                    || (version == b.version && remote.is_some_and(|r| r.hash == b.hash)),
                "远端版本缺失或回退，拒绝覆盖"
            );
        }
        let equal = remote.map_or(hash.is_none(), |r| r.hash == hash);
        if equal || unchanged || (local.is_none() && base.is_none()) {
            self.pending.remove(&key);
        } else if self.pending.insert(key.clone(), hash.clone()) != Some(hash.clone()) {
            return Ok(());
        }
        let head = if equal {
            if base.is_some_and(|h| h.version == version) || remote.is_none() {
                if let (Some(hash), Some(bytes)) = (&hash, &local)
                    && !self.dir.join("bases").join(hash).try_exists()?
                {
                    self.cache_base(hash, bytes)?;
                }
                return Ok(());
            }
            remote.unwrap().clone()
        } else if remote.is_none() || base.is_some_and(|h| h.version == version) {
            self.push(
                task,
                path,
                version,
                local.as_deref(),
                Some(&self.store.edit_source),
            )
            .await?
        } else {
            let r = remote.unwrap();
            if let Some(c) = previous
                && c.version == version
                && c.local == hash
                && c.remote == r.hash
                && choice.is_none_or(|(selected, _)| selected != &c)
            {
                self.status.conflicts.push(c);
                return Ok(());
            }
            let bytes = self.download(r.hash.as_ref()).await?;
            let chosen = choice
                .filter(|(c, _)| {
                    c.task == task.name
                        && c.path == path
                        && c.version == version
                        && c.local == hash
                        && c.remote == r.hash
                })
                .map(|(_, v)| *v);
            if unchanged || (base.is_none() && local.is_none()) || chosen == Some(false) {
                disk::replace(
                    task,
                    path,
                    &local,
                    bytes.as_deref(),
                    &self.dir.join("backups"),
                )?;
                local = bytes;
                r.clone()
            } else if chosen == Some(true) {
                ensure!(disk::read(task, path)? == local, "文件已变化，请重新选择");
                self.push(task, path, version, local.as_deref(), None)
                    .await?
            } else {
                let merged = if let (Some(old), Some(l), Some(d)) =
                    (base.and_then(|b| b.hash.as_ref()), &local, &bytes)
                {
                    ensure!(
                        crate::core::hash::is_valid_sha256(old),
                        "无效的同步基线标识"
                    );
                    match fs::read(self.dir.join("bases").join(old)) {
                        Ok(raw) => {
                            ensure!(digest(&raw) == *old, "同步基线校验失败");
                            file_merge::merge(path, &raw, l, d)
                        }
                        // 无共同副本时交给用户对比，不推断任何一侧优先。
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                        Err(e) => return Err(e.into()),
                    }
                } else {
                    None
                };
                if let Some(m) = merged {
                    let h = self.push(task, path, version, Some(&m), None).await?;
                    disk::replace(task, path, &local, Some(&m), &self.dir.join("backups"))?;
                    local = Some(m);
                    h
                } else {
                    let preview = file_merge::diff(
                        local.as_deref().unwrap_or_default(),
                        bytes.as_deref().unwrap_or_default(),
                    );
                    self.status.conflicts.push(Conflict {
                        task: task.name.clone(),
                        path: path.into(),
                        version,
                        local: hash,
                        remote: r.hash.clone(),
                        preview,
                    });
                    return Ok(());
                }
            }
        };
        if let Some(hash) = &head.hash {
            self.cache_base(hash, local.as_deref().context("缺少同步基线内容")?)?;
        }
        self.pending.remove(&key);
        self.dirty = true;
        self.store
            .bindings
            .get_mut(&task.name)
            .unwrap()
            .base
            .insert(path.into(), head);
        Ok(())
    }
    fn phase(&mut self, name: &str, phase: TaskPhase) {
        self.status.phases.insert(name.to_owned(), phase);
        if let Some(tx) = &self.updates {
            tx.send_modify(|status| {
                status.phases.insert(name.to_owned(), phase);
            });
        }
    }

    async fn cycle(&mut self, choice: Option<(Conflict, bool)>) -> Result<()> {
        self.status.phases.clear();
        if !self.status.tasks.is_empty() {
            self.status.message = "正在检查变更…".into();
            if let Some(tx) = &self.updates {
                tx.send_replace(self.status.clone());
            }
        }
        let errors = match self.sync_tasks(choice).await {
            Ok(errors) => errors,
            Err(e) => {
                for task in &self.status.tasks {
                    self.status
                        .phases
                        .insert(task.name.clone(), TaskPhase::Failed);
                }
                return Err(e);
            }
        };
        if !errors.is_empty() {
            bail!("{}", errors.join("；"));
        }
        Ok(())
    }

    async fn sync_tasks(&mut self, choice: Option<(Conflict, bool)>) -> Result<Vec<String>> {
        let heads: Vec<Head> = self
            .api
            .file_request(Method::GET, "heads")?
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut errors = self.discover(&heads).await;
        self.status.totals.clear();
        self.status.files.clear();
        let mut previous: BTreeMap<_, _> = std::mem::take(&mut self.status.conflicts)
            .into_iter()
            .map(|c| ((c.task.clone(), c.path.clone()), c))
            .collect();
        for task in self.status.tasks.clone() {
            self.phase(&task.name, TaskPhase::Syncing);
            let before = errors.len();
            if let Err(e) = self.publish(&task, &heads).await {
                self.phase(&task.name, TaskPhase::Failed);
                errors.push(format!("{}：{e:#}", task.name));
                continue;
            }
            let mut names: BTreeSet<_> = self.store.bindings[&task.name]
                .base
                .keys()
                .cloned()
                .collect();
            if let Err(e) = disk::scan(&task, &mut names) {
                self.phase(&task.name, TaskPhase::Failed);
                errors.push(format!("{}：{e:#}", task.name));
                continue;
            }
            let mut remote = BTreeMap::new();
            for h in heads
                .iter()
                .filter(|h| h.task == task.name && task.accepts(&h.path))
            {
                remote.insert(h.path.clone(), h);
                names.insert(h.path.clone());
            }
            let mut folded = BTreeSet::new();
            if !names.iter().all(|n| folded.insert(n.to_lowercase())) {
                self.phase(&task.name, TaskPhase::Failed);
                errors.push(format!("{}：存在仅大小写不同的路径", task.name));
                continue;
            }
            for path in names {
                if let Err(e) = self
                    .reconcile(
                        &task,
                        &path,
                        remote.get(&path).copied(),
                        choice.as_ref(),
                        previous.remove(&(task.name.clone(), path.clone())),
                    )
                    .await
                {
                    errors.push(format!("{}/{path}：{e:#}", task.name));
                }
            }
            let mut count = 0;
            let mut size = 0;
            for h in self.store.bindings[&task.name]
                .base
                .values()
                .filter(|h| h.hash.is_some())
            {
                count += 1;
                if let Ok(m) = fs::symlink_metadata(task.root.join(&h.path)) {
                    size += m.len();
                }
            }
            self.status.totals.insert(task.name.clone(), (count, size));
            self.status
                .files
                .extend(self.store.bindings[&task.name].base.values().cloned());
            let phase = if errors.len() != before {
                TaskPhase::Failed
            } else if self.status.conflicts.iter().any(|c| c.task == task.name) {
                TaskPhase::Conflict
            } else if self.pending.keys().any(|(name, _)| name == &task.name) {
                TaskPhase::Pending
            } else {
                TaskPhase::Synced
            };
            self.phase(&task.name, phase);
        }
        if self.dirty {
            self.save()?;
            self.prune_bases()?;
            self.dirty = false;
        }
        Ok(errors)
    }
    pub async fn command(&mut self, action: Action) -> Result<()> {
        match action {
            Action::Refresh => {}
            Action::Create(t) => {
                ensure!(
                    !self.status.available.iter().any(|o| o.name == t.name),
                    "已有同名任务，请从列表加入"
                );
                self.bind(t, false, true)?
            }
            Action::Edit(t) => self.bind(t, true, false)?,
            Action::Join(t) => self.bind(t, false, false)?,
            Action::Leave(name) => {
                if let Some(old) = self.store.bindings.remove(&name)
                    && let Err(e) = self.save()
                {
                    self.store.bindings.insert(name, old);
                    return Err(e);
                }
                self.tasks();
                self.status.phases.remove(&name);
                self.status.history.clear();
                self.status.conflicts.retain(|c| c.task != name);
                self.status.files.retain(|h| h.task != name);
                self.pending.retain(|(n, _), _| *n != name);
                return self.prune_bases();
            }
            Action::Choose(c, v) => {
                ensure!(self.status.conflicts.contains(&c), "冲突已变化，请重新检查");
                return self.cycle(Some((c, v))).await;
            }
            Action::History(task, path) => {
                self.status.history = self
                    .api
                    .file_request(Method::GET, "history")?
                    .query(&[("task", task), ("path", path)])
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                self.status
                    .history
                    .sort_by_key(|h| std::cmp::Reverse(h.version));
                return Ok(());
            }
            Action::Restore(h, version) => {
                let task = self
                    .status
                    .tasks
                    .iter()
                    .find(|t| t.name == h.task && t.accepts(&h.path))
                    .context("任务已移除")?;
                let base = self.store.bindings[&task.name]
                    .base
                    .get(&h.path)
                    .context("需要先同步")?;
                ensure!(
                    base.version == version
                        && disk::read(task, &h.path)?.as_deref().map(digest) == base.hash,
                    "文件已改变，请先完成同步"
                );
                let old = self.download(h.hash.as_ref()).await?;
                self.push(task, &h.path, version, old.as_deref(), None)
                    .await?;
                self.status.history.clear();
            }
        }
        self.cycle(None).await
    }
}
