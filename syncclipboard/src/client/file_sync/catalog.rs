use super::*;

// 保留根级名字，不能通过本地路径校验；旧服务端仍按普通不可变版本存储。
const MANIFEST: &str = ":syncclipboard:selection-v1";
#[derive(Serialize, Deserialize)]
struct Manifest {
    include: Vec<String>,
    home_relative: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Offer {
    pub name: String,
    pub device: String,
    pub include: Vec<String>,
    pub suggested: Option<PathBuf>,
    pub count: usize,
}
fn relative(root: &Path) -> Option<String> {
    let home = dirs::home_dir()?.canonicalize().ok()?;
    let value = root.strip_prefix(home).ok()?.to_str()?.replace('\\', "/");
    disk::valid(&value).ok()?;
    Some(value)
}
fn suggest(path: Option<&str>) -> Option<PathBuf> {
    let path = path?;
    disk::valid(path).ok()?;
    let home = dirs::home_dir()?.canonicalize().ok()?;
    let dir = home.join(path);
    (dir.is_dir() && dir.canonicalize().ok()? == dir).then_some(dir)
}
impl Session {
    pub(super) async fn publish(&mut self, task: &Task, heads: &[Head]) -> Result<()> {
        let Some(base) = self.store.bindings[&task.name].published else {
            return Ok(());
        };
        let bytes = serde_json::to_vec(&Manifest {
            include: task.include.clone(),
            home_relative: relative(&task.root),
        })?;
        let mut same = heads.iter().filter(|h| h.task == task.name);
        let current = same.clone().find(|h| h.path == MANIFEST);
        let version = if let Some(head) = current
            && head.hash.as_deref() == Some(&digest(&bytes))
        {
            head.version
        } else {
            ensure!(
                if base == 0 {
                    same.next().is_none()
                } else {
                    current.is_some_and(|h| h.version == base)
                },
                "远端已有同名任务或清单发生变化，请移除本机绑定后重新加入"
            );
            self.push(task, MANIFEST, base, Some(&bytes), None)
                .await?
                .version
        };
        if version != base {
            self.store.bindings.get_mut(&task.name).unwrap().published = Some(version);
            self.dirty = true;
        }
        Ok(())
    }
    async fn offer(&mut self, h: &Head) -> Result<Offer> {
        if let Some((v, offer)) = self.catalog.get(&h.task)
            && *v == h.version
        {
            return Ok(offer.clone());
        }
        let bytes = self
            .download(h.hash.as_ref())
            .await?
            .context("远端清单缺失")?;
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        ensure!(!manifest.include.is_empty(), "远端清单为空");
        for entry in &manifest.include {
            disk::valid(entry.strip_suffix('/').unwrap_or(entry))?;
        }
        let offer = Offer {
            name: h.task.clone(),
            device: h.device.clone(),
            include: manifest.include,
            suggested: suggest(manifest.home_relative.as_deref()),
            count: 0,
        };
        self.catalog
            .insert(h.task.clone(), (h.version, offer.clone()));
        Ok(offer)
    }
    pub(super) async fn discover(&mut self, heads: &[Head]) -> Vec<String> {
        let mut groups: BTreeMap<&str, Vec<&Head>> = BTreeMap::new();
        for h in heads {
            if !self.store.bindings.contains_key(&h.task) {
                groups.entry(&h.task).or_default().push(h);
            }
        }
        self.status.available.clear();
        let mut errors = Vec::new();
        for (name, items) in groups {
            let mut offer = if let Some(h) = items.iter().find(|h| h.path == MANIFEST) {
                match self.offer(h).await {
                    Ok(o) => o,
                    Err(e) => {
                        errors.push(format!("无法读取 {name} 的清单：{e:#}"));
                        continue;
                    }
                }
            } else {
                let include: Vec<_> = items
                    .iter()
                    .filter(|h| h.hash.is_some() && disk::valid(&h.path).is_ok())
                    .map(|h| h.path.clone())
                    .collect();
                if include.is_empty() {
                    continue;
                }
                Offer {
                    name: name.into(),
                    device: items[0].device.clone(),
                    include,
                    suggested: None,
                    count: 0,
                }
            };
            offer.count = items
                .iter()
                .filter(|h| {
                    h.hash.is_some()
                        && offer
                            .include
                            .iter()
                            .any(|s| s == &h.path || (s.ends_with('/') && h.path.starts_with(s)))
                })
                .count();
            self.status.available.push(offer);
        }
        errors
    }
}

/// 只展开用户打开的层级，不遍历未选中的缓存和会话目录。
pub fn browse(root: &Path, prefix: &str) -> Result<Vec<String>> {
    let root = root.canonicalize()?;
    let mut dir = root.clone();
    if !prefix.is_empty() {
        let name = prefix.strip_suffix('/').context("目录无效")?;
        disk::valid(name)?;
        for part in name.split('/') {
            dir.push(part);
            if disk::metadata(&dir)?.is_none() {
                return Ok(Vec::new());
            }
        }
    }
    ensure!(dir.canonicalize()? == dir, "目录已变更");
    let mut entries = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        if disk::valid(&name).is_err() || name.starts_with(".syncclipboard-stage-") {
            continue;
        }
        let meta = item.metadata()?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                continue;
            }
        }
        if !meta.is_file() && !meta.is_dir() {
            continue;
        }
        entries.push(format!(
            "{prefix}{name}{}",
            if meta.is_dir() { "/" } else { "" }
        ));
    }
    entries.sort_by_cached_key(|p| (!p.ends_with('/'), p.to_lowercase()));
    Ok(entries)
}
#[derive(Default)]
pub struct SelectionInfo {
    pub count: usize,
    pub bytes: u64,
    pub sensitive: Vec<String>,
}
impl Task {
    pub fn selection_info(mut self) -> Result<SelectionInfo> {
        self.root = self.root.canonicalize()?;
        let mut names = BTreeSet::new();
        disk::scan(&self, &mut names)?;
        let mut info = SelectionInfo::default();
        info.sensitive.extend(
            self.include
                .iter()
                .filter(|p| p.ends_with('/') && sensitive(p))
                .cloned(),
        );
        for name in names {
            let path = disk::checked(&self, &name)?;
            if let Some(meta) = disk::metadata(&path)? {
                ensure!(
                    meta.is_file() && meta.len() <= disk::MAX as u64,
                    "{name} 不是普通文件或超过 4 MiB"
                );
                info.count += 1;
                info.bytes += meta.len();
            }
            if sensitive(&name) {
                info.sensitive.push(name);
            }
        }
        Ok(info)
    }
}
pub fn sensitive(path: &str) -> bool {
    path.to_ascii_lowercase().split('/').any(|p| {
        matches!(
            p,
            "auth.json"
                | "credentials"
                | "credentials.json"
                | "sessions"
                | ".ssh"
                | ".env"
                | "id_rsa"
                | "id_ed25519"
        ) || p.starts_with(".env.")
            || p.ends_with(".key")
            || p.ends_with(".pem")
    })
}
