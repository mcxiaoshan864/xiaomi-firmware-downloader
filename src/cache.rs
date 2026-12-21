//! Only validated responses replace the last usable catalog.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

pub const DEVICES: Duration = Duration::from_hours(24);
pub const LATEST: Duration = Duration::from_mins(30);
pub const HISTORY: Duration = Duration::from_hours(6);

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Snapshot,
    Normal,
    Force,
}

pub struct Entry<T> {
    pub value: T,
    pub updated: SystemTime,
    pub expired: bool,
    pub warning: Option<String>,
}

pub fn dir() -> PathBuf {
    crate::config::exe_dir().join("cache")
}

static WRITES: Mutex<()> = Mutex::new(());

fn replace(path: &Path, text: &str) -> io::Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_added_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, text)
        .and_then(|_| fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(tmp);
        })
}

pub fn read<T>(
    path: &Path,
    ttl: Duration,
    mode: Mode,
    parse: impl Fn(&str) -> Option<T>,
    fetch: impl FnOnce() -> Result<String, String>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Entry<T>, String> {
    let cached = fs::read_to_string(path).ok().and_then(|text| {
        let updated = fs::metadata(path).ok()?.modified().ok()?;
        Some(Entry {
            value: parse(&text)?,
            updated,
            expired: updated.elapsed().map_or(true, |age| age >= ttl),
            warning: None,
        })
    });
    if mode == Mode::Snapshot
        || (mode == Mode::Normal && cached.as_ref().is_some_and(|c| !c.expired))
    {
        return cached.ok_or_else(|| "暂无有效缓存".into());
    }
    if cancelled() {
        return Err("已取消".into());
    }
    let fresh = fetch().and_then(|text| {
        let value = parse(&text).ok_or("数据格式异常")?;
        Ok((text, value))
    });
    let _guard = WRITES.lock().unwrap();
    if cancelled() {
        return Err("已取消".into());
    }
    match fresh {
        Ok((text, value)) => Ok(Entry {
            value,
            updated: SystemTime::now(),
            expired: false,
            warning: replace(path, &text)
                .err()
                .map(|e| format!("缓存写入失败：{e}")),
        }),
        Err(err) => {
            let mut old = cached.ok_or_else(|| err.clone())?;
            old.warning = Some(format!("{err}，已使用缓存"));
            Ok(old)
        }
    }
}

fn owned(name: &str) -> bool {
    if matches!(name, "data_devices.yml" | "data_latest.yml") {
        return true;
    }
    let code = name
        .strip_prefix("rss_")
        .and_then(|s| s.strip_suffix(".xml"))
        .or_else(|| {
            name.strip_prefix("xiaomirom_")
                .and_then(|s| s.strip_suffix(".json"))
        });
    code.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

pub fn clear(dir: &Path) -> io::Result<()> {
    let _guard = WRITES.lock().unwrap();
    let files = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for file in files {
        let file = file?;
        if owned(&file.file_name().to_string_lossy()) && file.file_type()?.is_file() {
            fs::remove_file(file.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_fetch_never_publishes_late_data() {
        let path = std::env::temp_dir().join(format!("kitesift-cancel-{}.xml", std::process::id()));
        let cancelled = std::cell::Cell::new(false);
        let result = read(
            &path,
            HISTORY,
            Mode::Force,
            |s| s.parse::<u32>().ok(),
            || {
                cancelled.set(true);
                Ok("42".into())
            },
            &|| cancelled.get(),
        );
        assert!(result.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn refresh_fallback_and_selective_clear() {
        let dir = std::env::temp_dir().join(format!(
            "kitesift-cache-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("data_latest.yml");
        let get = |mode, ttl, response: &str| {
            read(
                &path,
                ttl,
                mode,
                |s| s.parse::<u32>().ok(),
                || Ok(response.to_owned()),
                &|| false,
            )
            .unwrap()
        };
        assert_eq!(get(Mode::Normal, LATEST, "1").value, 1);
        assert_eq!(get(Mode::Normal, LATEST, "2").value, 1);
        assert!(get(Mode::Snapshot, Duration::ZERO, "2").expired);
        assert_eq!(get(Mode::Normal, Duration::ZERO, "2").value, 2);
        assert_eq!(get(Mode::Force, LATEST, "3").value, 3);
        let offline = read(
            &path,
            Duration::ZERO,
            Mode::Normal,
            |s| s.parse::<u32>().ok(),
            || Err("offline".into()),
            &|| false,
        )
        .unwrap();
        assert_eq!(offline.value, 3);
        assert!(offline.warning.unwrap().contains("offline"));
        let fallback = get(Mode::Force, LATEST, "<html>error</html>");
        assert!(fallback.warning.is_some());
        assert_eq!(fallback.value, 3);
        assert_eq!(fs::read_to_string(&path).unwrap(), "3");
        fs::write(dir.join("rss_venus.xml"), "").unwrap();
        fs::write(dir.join("xiaomirom_venus.json"), "").unwrap();
        fs::write(dir.join("firmware.zip.part"), "").unwrap();
        clear(&dir).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_file(dir.join("firmware.zip.part")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
