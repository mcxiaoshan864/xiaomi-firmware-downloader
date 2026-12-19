//! Persist user intent independently of the engine's verified byte checkpoints.
use super::*;
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

#[derive(Serialize, Deserialize)]
struct Saved {
    device: String,
    package: RomKey,
    folder: PathBuf,
    urls: Vec<String>,
    detail: Option<String>,
    md5: Option<String>,
    limit: u64,
    created: u64,
}

impl Saved {
    fn capture(task: &TaskItem) -> Option<Self> {
        if matches!(
            task.state,
            TaskState::Done | TaskState::Cancelled | TaskState::Cancelling
        ) {
            return None;
        }
        Some(Self {
            device: task.device.clone(),
            package: task.package.clone(),
            folder: task.folder.clone(),
            urls: task.urls.clone(),
            detail: task.detail.clone(),
            md5: task.md5.clone(),
            limit: task.progress.limit.get(),
            created: task.created,
        })
    }

    fn restore(mut self, id: u64) -> Option<TaskItem> {
        if !self.folder.is_absolute() || self.package.version.is_empty() {
            return None;
        }
        self.detail = self
            .detail
            .filter(|d| d.starts_with("https://xiaomirom.com/download/"));
        self.urls
            .retain(|u| catalog::package_url_matches(u, &self.package));
        let name = self.urls.first().and_then(|u| net::firmware_filename(u));
        if name.is_none() && self.detail.is_none() {
            return None;
        }
        self.urls.retain(|u| net::firmware_filename(u) == name);
        let dest = name.map(|name| self.folder.join(name));
        let md5 = self.md5.as_deref().and_then(download::normalized_md5);
        let progress = Progress::new();
        progress.limit.set(self.limit);
        if let Some(path) = &dest {
            download::preview_checkpoint(path, md5.as_deref(), &progress);
        }
        Some(TaskItem {
            id,
            created: self.created,
            title: format!(
                "{} · {} · {} · {}",
                self.device, self.package.version, self.package.region, self.package.method
            ),
            device: self.device,
            package: self.package,
            folder: self.folder,
            urls: self.urls,
            detail: self.detail,
            md5,
            dest,
            progress,
            stats: Stats::default(),
            state: TaskState::Paused,
            handle: None,
        })
    }
}

fn path() -> PathBuf {
    config::exe_dir().join("tasks.json")
}

pub(super) fn save(tasks: &[TaskItem]) -> Result<(), String> {
    let rows: Vec<_> = tasks.iter().filter_map(Saved::capture).collect();
    let path = path();
    let tmp = path.with_added_extension(format!("{}.tmp", std::process::id()));
    let data = serde_json::to_vec_pretty(&rows).map_err(|e| e.to_string())?;
    fs::write(&tmp, data)
        .and_then(|_| fs::rename(&tmp, &path))
        .map_err(|e| {
            let _ = fs::remove_file(tmp);
            format!("下载队列未保存：{e}")
        })
}

fn read(path: &Path) -> Result<Vec<TaskItem>, String> {
    let data = match fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result.map_err(|e| e.to_string())?,
    };
    let rows: Vec<Saved> = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
    let mut tasks: Vec<TaskItem> = Vec::new();
    for row in rows {
        let Some(task) = row.restore(tasks.len() as u64 + 1) else {
            continue;
        };
        if tasks.iter().any(|other| {
            (task.device == other.device && task.package == other.package)
                || task
                    .dest
                    .as_ref()
                    .zip(other.dest.as_ref())
                    .is_some_and(|(a, b)| same_target(a, b))
        }) {
            continue;
        }
        tasks.push(task);
    }
    Ok(tasks)
}

// Keep the reservation open for the lifetime of the queue owner. Another
// process can still download files, but must not replace this queue.
pub(super) fn load() -> Result<(fs::File, Vec<TaskItem>), String> {
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(0x0400_0000)
        .open(path().with_added_extension("lock"))
        .map_err(|e| format!("无法独占队列文件：{e}"))?;
    Ok((lock, read(&path())?))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Saved {
        Saved {
            device: "venus".into(),
            package: RomKey {
                version: "V1".into(),
                region: "中国".into(),
                method: "卡刷".into(),
            },
            folder: std::env::temp_dir(),
            urls: vec!["https://cdnorg.d.miui.com/V1/venus.zip".into()],
            detail: None,
            md5: None,
            limit: 5,
            created: 42,
        }
    }
    #[test]
    fn queue_roundtrip_pauses_and_rebuilds_destination() {
        let dir = std::env::temp_dir().join(format!("queue-{}.json", std::process::id()));
        fs::write(&dir, serde_json::to_vec(&vec![sample(), sample()]).unwrap()).unwrap();
        let mut tasks = read(&dir).unwrap();
        fs::remove_file(dir).unwrap();
        assert_eq!(tasks.len(), 1);
        let task = &mut tasks[0];
        assert_eq!(task.state, TaskState::Paused);
        assert!(task.dest.as_ref().unwrap().ends_with("venus.zip"));
        assert_eq!(task.progress.limit.get(), 5);
        assert_eq!(Saved::capture(task).unwrap().created, 42);
        task.state = TaskState::Done;
        assert!(Saved::capture(task).is_none());
        task.state = TaskState::Cancelled;
        assert!(Saved::capture(task).is_none());
    }
    #[test]
    fn rejects_untrusted_or_mismatched_links() {
        let mut item = sample();
        item.urls = vec![
            "https://example.org/V1/venus.zip".into(),
            "https://cdnorg.d.miui.com/V2/venus.zip".into(),
        ];
        assert!(item.restore(1).is_none());
    }
}
