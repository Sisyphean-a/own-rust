//! 托盘进程对账，窗口在本地事务中编辑。网络等待期间不持有数据库锁。
mod crypto;
#[cfg(test)]
mod tests;
mod worker;
use super::config::AppPaths;
use anyhow::{Context, Result, ensure};
pub use crypto::recovery_code;
use crypto::{Key, device_key, open, seal};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;
pub(crate) use worker::Worker;

#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub title: String,
    pub body: String,
    pub category: String,
    pub pinned: bool,
    pub deleted: bool,
    pub modified: i64,
}
#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Library {
    pub categories: Vec<String>,
    pub entries: BTreeMap<String, Entry>,
}
impl Library {
    pub fn add_category(&mut self, name: &str) {
        if !name.is_empty() && !self.categories.iter().any(|n| n == name) {
            self.categories.push(name.into());
        }
    }
    pub fn rename(&mut self, old: &str, new: &str) -> Result<()> {
        ensure!(!self.categories.iter().any(|n| n == new), "分类已存在");
        let i = self
            .categories
            .iter()
            .position(|n| n == old)
            .context("分类已变更")?;
        if new.is_empty() {
            self.categories.remove(i);
        } else {
            self.categories[i] = new.into();
        }
        for entry in self.entries.values_mut().filter(|e| e.category == old) {
            entry.category = new.into();
        }
        Ok(())
    }
    pub fn save(&mut self, id: Option<&str>, mut entry: Entry) -> Result<()> {
        ensure!(!entry.body.trim().is_empty(), "请输入正文");
        self.add_category(&entry.category);
        entry.modified = chrono::Utc::now().timestamp_millis();
        self.entries.insert(
            id.map(String::from)
                .unwrap_or_else(|| Uuid::new_v4().to_string()),
            entry,
        );
        Ok(())
    }
}
#[derive(Default, Serialize, Deserialize)]
struct State {
    revision: u64,
    base: Library,
    current: Library,
}
impl State {
    fn merge(&mut self, remote: Library, revision: u64) {
        let local = &mut self.current;
        for (id, incoming) in &remote.entries {
            let base = self.base.entries.get(id);
            let ours = local.entries.get(id);
            if Some(incoming) == base || Some(incoming) == ours {
                continue;
            }
            if ours != base
                && let Some(mut copy) = ours.cloned()
            {
                copy.title = format!("冲突副本 · {}", copy.title);
                copy.deleted = false;
                local.entries.insert(Uuid::new_v4().to_string(), copy);
            }
            local.entries.insert(id.clone(), incoming.clone());
        }
        if local.categories == self.base.categories {
            local.categories = remote.categories.clone();
        } else {
            local
                .categories
                .retain(|n| !self.base.categories.contains(n) || remote.categories.contains(n));
            for name in &remote.categories {
                if !self.base.categories.contains(name) {
                    local.add_category(name);
                }
            }
        }
        for e in local.entries.values_mut() {
            if !local.categories.contains(&e.category) {
                e.category.clear();
            }
        }
        self.base = remote;
        self.revision = revision;
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub scope: String,
    pub generation: u64,
    pub message: String,
}
#[derive(Serialize, Deserialize)]
pub enum Command {
    Refresh,
    Authorize {
        scope: String,
        wrapped: Vec<u8>,
        create: bool,
    },
}
impl Command {
    pub fn authorize(scope: String, code: &str, create: bool) -> Result<Self> {
        Ok(Self::Authorize {
            scope,
            wrapped: device_key(&crypto::parse(code)?, true)?,
            create,
        })
    }
}
struct Vault {
    db: Connection,
    key: Key,
    generation: u64,
    state: State,
}
fn database(paths: &AppPaths, scope: &str) -> Result<Connection> {
    ensure!(
        scope.len() == 64 && scope.bytes().all(|b| b.is_ascii_hexdigit()),
        "请配置同步服务"
    );
    let dir = paths.data_dir.join("snippets");
    std::fs::create_dir_all(&dir)?;
    let db = Connection::open(dir.join(format!("{scope}.db")))?;
    db.busy_timeout(std::time::Duration::from_millis(500))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS vault(id INTEGER PRIMARY KEY CHECK(id=1),wrapped BLOB NOT NULL,generation INTEGER NOT NULL,data BLOB NOT NULL)")?;
    Ok(db)
}
fn unwrap_key(wrapped: &[u8]) -> Result<Key> {
    device_key(wrapped, false)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("设备授权损坏"))
}
impl Vault {
    fn load(db: Connection) -> Result<Option<Self>> {
        let row = db
            .query_row("SELECT wrapped,generation,data FROM vault", [], |r| {
                Ok((r.get::<_, Vec<u8>>(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let Some((wrapped, generation, data)) = row else {
            return Ok(None);
        };
        let key = unwrap_key(&wrapped).context("无法解锁，请使用恢复码重新授权")?;
        let state = open(&key, "snippets-local-v1", data)?;
        Ok(Some(Self {
            db,
            key,
            generation,
            state,
        }))
    }
    fn commit(&mut self) -> Result<()> {
        let data = seal(&self.key, "snippets-local-v1", &self.state)?;
        let n = self.db.execute(
            "UPDATE vault SET generation=generation+1,data=? WHERE generation=?",
            params![data, self.generation],
        )?;
        ensure!(n == 1, "本地文本库已更新，请重试");
        self.generation += 1;
        Ok(())
    }
}
pub fn read(paths: &AppPaths, scope: &str) -> Result<Option<(u64, Library)>> {
    Ok(Vault::load(database(paths, scope)?)?.map(|v| (v.generation, v.state.current)))
}
pub fn edit(
    paths: &AppPaths,
    scope: &str,
    generation: u64,
    change: impl FnOnce(&mut Library) -> Result<()>,
) -> Result<(u64, Library)> {
    let mut vault = Vault::load(database(paths, scope)?)?.context("请先授权文本库")?;
    ensure!(vault.generation == generation, "文本库已更新，请核对后重试");
    let previous_size = serde_json::to_vec(&vault.state.current)?.len();
    change(&mut vault.state.current)?;
    let size = serde_json::to_vec(&vault.state.current)?.len() + 28;
    ensure!(
        size <= crate::core::MAX_SNIPPET_BYTES || size < previous_size + 28,
        "整库密文超过 4 MiB，未保存。请先缩短正文"
    );
    vault.commit()?;
    Ok((vault.generation, vault.state.current))
}
