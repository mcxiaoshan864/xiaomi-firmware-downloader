#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cache;
mod catalog;
mod config;
mod download;
mod logger;
mod net;
mod queue;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use cache::Mode;

use catalog::{Device, Rom, RomKey};
use config::Settings;
use download::{Outcome, Progress};
use windows_reactor::*;

const APP_NAME: &str = "拾包鸢 KiteSift";
const WINDOW_TITLE: &str = concat!("拾包鸢 KiteSift · 固件下载器 v", env!("CARGO_PKG_VERSION"));

const CARD: Color = Color::argb(26, 255, 255, 255);
const SHADE: Color = Color::argb(140, 0, 0, 0);
const MUTED: Color = Color::argb(170, 255, 255, 255);

struct Stats {
    started: Instant,
    sample: Instant,
    previous: u64,
    speed: f64,
    peak: f64,
    average: f64,
}

impl Default for Stats {
    fn default() -> Self {
        let now = Instant::now();
        Self { started: now, sample: now, previous: 0, speed: 0., peak: 0., average: 0. }
    }
}

impl Stats {
    fn update(&mut self, received: u64, now: Instant) {
        let elapsed = now.duration_since(self.sample).as_secs_f64();
        if elapsed < 0.2 { return; }
        self.speed = received.saturating_sub(self.previous) as f64 / elapsed;
        self.peak = self.peak.max(self.speed);
        self.average = received as f64 / now.duration_since(self.started).as_secs_f64();
        self.previous = received;
        self.sample = now;
    }

    fn eta(&self, done: u64, total: u64) -> String {
        if done >= total || self.speed < 1. { return "—".into(); }
        let seconds = ((total - done) as f64 / self.speed).ceil() as u64;
        format!("{}:{:02}:{:02}",seconds / 3600,seconds / 60 % 60,seconds % 60)
    }
}

struct TaskItem {
    id: u64,
    title: String,
    device: String,
    package: RomKey,
    urls: Vec<String>,
    detail: Option<String>,
    md5: Option<String>,
    folder: PathBuf,
    dest: Option<PathBuf>,
    progress: Arc<Progress>,
    stats: Stats,
    created: u64,
    state: TaskState,
    handle: Option<ComponentTask>,
}

#[derive(Debug, PartialEq, Eq)]
enum TaskState {
    Resolving,
    Queued,
    Running,
    Pausing,
    Cancelling,
    Paused,
    Cancelled,
    Done,
    Failed(String),
}

impl TaskState {
    fn active(&self) -> bool {
        matches!(self, Self::Running | Self::Pausing | Self::Cancelling)
    }

    fn can_remove(&self) -> bool {
        matches!(self, Self::Done | Self::Cancelled | Self::Failed(_))
    }

    fn can_cancel(&self) -> bool {
        matches!(self, Self::Resolving | Self::Queued | Self::Running | Self::Pausing | Self::Paused)
    }

    fn toggle_label(&self) -> Option<&'static str> {
        match self {
            Self::Running => Some("暂停"),
            Self::Paused => Some("继续"),
            Self::Failed(_) => Some("重试"),
            _ => None,
        }
    }
}

struct AppState {
    devices: Vec<Device>,
    cached: HashMap<String, Vec<Rom>>,
    roms: Vec<Rom>,
    device_index: Option<usize>,
    rom_key: Option<RomKey>,
    device_view: Vec<usize>,
    rom_view: Vec<usize>,

    search: String,
    category: usize,
    category_labels: Vec<String>,
    region: String,
    method: String,
    branch: String,
    version_query: String,
    region_options: Vec<String>,
    branch_options: Vec<String>,

    tasks: Vec<TaskItem>,
    queue_error: Option<String>,
    queue_lock: Option<std::fs::File>,
    next_id: u64,
    settings: Settings,
    show_settings: bool,
    changelog: Option<(String, String)>,
    status: String,
    loading: bool,
    updated: Option<SystemTime>,
    catalog_warning: String,
    history_tasks: Vec<ComponentTask>,
    history_rows: [Vec<Rom>; 2],
    history_pending: usize,
    history_errors: Vec<String>,
    generation: u64,
    draft: Settings,
    settings_note: String,
    _tick: Option<ComponentTask>,
}

enum Msg {
    Loaded(Mode, Result<catalog::Catalog, String>),
    Refresh,
    ClearCache,
    Cleared(Result<(), String>),
    RetryHistory,
    SelectDevice(Option<usize>),
    History(u64, usize, catalog::Source, Result<cache::Entry<Vec<Rom>>, String>),
    SelectRom(Option<usize>, Option<RomKey>),
    Search(String),
    FilterCategory(Option<usize>),
    FilterRegion(Option<usize>),
    FilterMethod(Option<usize>),
    FilterBranch(Option<usize>),
    FilterVersion(String),
    Download,
    ToggleTask(u64),
    CancelTask(u64),
    RemoveTask(u64),
    OpenTask(u64),
    TaskDone(u64, Result<Outcome, String>),
    Resolved(u64, Result<Vec<String>, String>),
    Tick,
    CopyLink,
    OpenBrowser,
    ShowLog,
    OpenSettings,
    CloseSettings(bool),
    SetDir(String),
    SetConns(Option<f64>),
    SetMaxTasks(Option<f64>),
    SetProxy(bool),
    GlobalLimit(Option<f64>),
    TaskLimit(u64, Option<f64>),
    CloseChangelog,
}

const CATEGORIES: [&str; 5] = ["小米", "Redmi", "POCO", "平板", "其他"];

fn category_of(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    if lower.contains("poco") {
        "POCO"
    } else if lower.contains("pad") {
        "平板"
    } else if lower.starts_with("redmi") {
        "Redmi"
    } else if lower.starts_with("xiaomi") || lower.starts_with("mi ") || lower == "mi" {
        "小米"
    } else {
        "其他"
    }
}

fn category_counts(devices: &[Device]) -> [usize; 5] {
    let mut counts = [0usize; 5];
    for device in devices {
        if let Some(index) = CATEGORIES.iter().position(|c| *c == category_of(&device.name)) {
            counts[index] += 1;
        }
    }
    counts
}

fn same_target(left: &std::path::Path, right: &std::path::Path) -> bool {
    left.to_string_lossy().to_lowercase() == right.to_string_lossy().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_exclude_preexisting_bytes_and_hide_stalled_eta() {
        let mut stats = Stats::default();
        stats.update(100, stats.started + Duration::from_secs(1));
        assert_eq!(stats.eta(900, 1000), "0:00:01");
        stats.update(100, stats.started + Duration::from_secs(2));
        assert_eq!(stats.peak, 100.);
        assert_eq!(stats.average, 50.);
        assert_eq!(stats.eta(900,1000), "—");
    }

    #[test]
    fn pausing_and_cancelling_hold_the_slot_until_the_worker_exits() {
        for state in [TaskState::Pausing, TaskState::Cancelling] {
            assert!(state.active());
            assert!(state.toggle_label().is_none());
            assert!(!state.can_remove());
        }
        assert!(!TaskState::Paused.active());
        assert_eq!(TaskState::Paused.toggle_label(), Some("继续"));
    }

    #[test]
    fn duplicate_targets_are_compared_case_insensitively() {
        use std::path::Path;
        assert!(same_target(Path::new(r"D:\ROMs\OS.zip"), Path::new(r"d:\roms\os.ZIP")));
        assert!(!same_target(Path::new(r"D:\ROMs\OS.zip"), Path::new(r"D:\ROMs\OS.tgz")));
    }
}

impl AppState {
    fn rebuild_devices(&mut self) {
        let query = self.search.to_lowercase();
        let category = if self.category == 0 {
            None
        } else {
            CATEGORIES.get(self.category - 1).copied()
        };
        self.device_view = self
            .devices
            .iter()
            .enumerate()
            .filter(|(_, device)| {
                let cat_ok = category.is_none_or(|c| category_of(&device.name) == c);
                let text_ok = query.is_empty()
                    || device.name.to_lowercase().contains(&query)
                    || device.base.to_lowercase().contains(&query);
                cat_ok && text_ok
            })
            .map(|(index, _)| index)
            .collect();
    }

    fn rebuild_roms(&mut self) {
        let query = self.version_query.to_lowercase();
        self.rom_view = self
            .roms
            .iter()
            .enumerate()
            .filter(|(_, rom)| {
                (self.region.is_empty() || rom.region == self.region)
                    && (self.method.is_empty() || rom.method == self.method)
                    && (self.branch.is_empty() || rom.branch == self.branch)
                    && (query.is_empty() || rom.version.to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect();
        if self.rom_key.as_ref().is_some_and(|key| {
            !self.rom_view.iter().any(|&index| self.roms[index].matches(key))
        }) {
            self.rom_key = None;
        }
    }

    fn refresh_options(&mut self) {
        let mut regions: Vec<String> = self
            .roms
            .iter()
            .map(|r| r.region.clone())
            .filter(|r| !r.is_empty())
            .collect();
        regions.sort();
        regions.dedup();
        self.region_options = regions;

        let mut branches: Vec<String> = self
            .roms
            .iter()
            .map(|r| r.branch.clone())
            .filter(|b| !b.is_empty())
            .collect();
        branches.sort();
        branches.dedup();
        self.branch_options = branches;
    }

    fn selected_rom(&self) -> Option<Rom> {
        let key = self.rom_key.as_ref()?;
        self.rom_view
            .iter()
            .map(|&index| &self.roms[index])
            .find(|rom| rom.matches(key))
            .cloned()
    }

    fn start_pending(&mut self, context: &ComponentContext<Self>) {
        let max_tasks = self.settings.max_tasks.clamp(1, 5);
        let mut active = self.tasks.iter().filter(|task| task.state.active()).count();
        for task in &mut self.tasks {
            if active >= max_tasks {
                break;
            }
            if task.state != TaskState::Queued {
                continue;
            }
            let Some(dest) = task.dest.clone() else { continue };
            let (id, urls, md5) = (task.id, task.urls.clone(), task.md5.clone());
            task.progress.paused.store(false, Ordering::Relaxed);
            task.progress.cancel.store(false, Ordering::Relaxed);
            task.progress.received.store(0, Ordering::Relaxed);
            task.stats = Stats::default();
            task.state = TaskState::Running;
            self.status = format!("正在下载：{}", task.title);
            let progress = Arc::clone(&task.progress);
            let conns = self.settings.connections.clamp(1, 64);
            task.handle = Some(context.spawn_background(move |_token| {
                Msg::TaskDone(id, download::run(urls, dest, conns, md5, progress))
            }));
            active += 1;
        }
        self.persist();
    }

    fn persist(&mut self) {
        if self.queue_lock.is_some() {
            self.queue_error = queue::save(&self.tasks).err();
        }
    }

    fn load_catalog(&mut self, mode: Mode, context: &ComponentContext<Self>) {
        self.loading = true;
        context.spawn_background(move |_| Msg::Loaded(mode, catalog::load(mode)));
    }

    fn stop_history(&mut self) {
        self.generation += 1;
        for task in self.history_tasks.drain(..) {
            task.cancel();
        }
        self.history_pending = 0;
        self.history_errors.clear();
    }

    fn spawn_history(&mut self, mode: Mode, context: &ComponentContext<Self>) {
        self.stop_history();
        let Some(index) = self.device_index else { return };
        let generation = self.generation;
        for (slot, source) in [catalog::Source::Rss, catalog::Source::XiaomiRom].into_iter().enumerate() {
            let base = self.devices[index].base.clone();
            self.history_pending += 1;
            self.history_tasks.push(context.spawn_background(move |token| {
                std::thread::sleep(Duration::from_millis(250));
                let rows = catalog::history(&base, source, mode, &|| token.is_cancelled());
                Msg::History(generation, slot, source, rows)
            }));
        }
    }

    fn combine_versions(&mut self) {
        let Some(index) = self.device_index else { return };
        self.roms = self.cached.get(&self.devices[index].base).cloned().unwrap_or_default();
        catalog::merge_roms(&mut self.roms, self.history_rows.iter().flatten().cloned().collect());
        self.refresh_options();
        self.rebuild_roms();
    }

    fn queue_task(&mut self, context: &ComponentContext<Self>) {
        let Some(rom) = self.selected_rom() else {
            self.status = "请先在列表中选择一个固件版本".into();
            return;
        };
        let Some(device) = self.device_index.and_then(|index| self.devices.get(index)) else { return };
        let package = rom.key();
        if self.tasks.iter().any(|task| {
            task.device == device.base && task.package == package && task.state != TaskState::Cancelled
        }) {
            self.status = "这个固件已在下载列表中".into();
            return;
        }
        let folder = self.settings.download_dir.trim();
        if folder.is_empty() {
            self.status = "请先在设置中指定下载目录".into();
            return;
        }
        let Ok(folder) = std::path::absolute(folder) else {
            self.status = "下载目录无效，请检查设置".into();
            return;
        };
        let folder = std::fs::canonicalize(&folder).unwrap_or(folder);
        let id = self.next_id;
        self.next_id += 1;
        self.tasks.push(TaskItem {
            id,
            title: format!("{} · {} · {} · {}", device.base, rom.version, rom.region, rom.method),
            device: device.base.clone(),
            package,
            urls: Vec::new(),
            detail: rom.detail.clone(),
            md5: download::normalized_md5(&rom.md5),
            folder,
            dest: None,
            progress: Progress::new(),
            stats: Stats::default(),
            created: SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs(),
            state: TaskState::Resolving,
            handle: None,
        });
        if rom.url.is_empty() {
            self.resolve_task(id, context);
        } else {
            self.assign_urls(id, vec![rom.url]);
        }
        self.start_pending(context);
        if self._tick.is_none() {
            self._tick = Some(context.spawn_background(|_token| {
                std::thread::sleep(Duration::from_millis(500));
                Msg::Tick
            }));
        }
    }

    fn resolve_task(&mut self, id: u64, context: &ComponentContext<Self>) {
        let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) else { return };
        if let Some(detail) = task.detail.clone() {
            task.state = TaskState::Resolving;
            let key = task.package.clone();
            self.status = format!("正在解析下载地址：{}", key.version);
            task.handle = Some(context.spawn_background(move |_token| {
                Msg::Resolved(id, catalog::resolve_download(&detail, &key))
            }));
        } else {
            let error = "该版本没有可用的下载地址".to_string();
            task.state = TaskState::Failed(error.clone());
            self.status = error;
        }
    }

    fn assign_urls(&mut self, id: u64, urls: Vec<String>) {
        let Some(index) = self.tasks.iter().position(|task| task.id == id) else { return };
        let task = &self.tasks[index];
        let urls: Vec<_> = urls
            .into_iter()
            .filter(|url| catalog::package_url_matches(url, &task.package))
            .collect();
        let target = urls
            .first()
            .and_then(|url| net::firmware_filename(url))
            .map(|name| task.folder.join(name));
        let duplicate = target.as_ref().is_some_and(|path| {
            self.tasks.iter().any(|other| {
                other.id != id && other.state != TaskState::Cancelled
                    && other.dest.as_ref().is_some_and(|dest| same_target(dest, path))
            })
        });
        let task = &mut self.tasks[index];
        task.handle = None;
        task.urls = urls;
        if duplicate {
            let error = "另一个任务已使用相同的目标文件".to_string();
            self.status = error.clone();
            task.state = TaskState::Failed(error);
        } else if let Some(target) = target {
            task.dest = Some(target);
            task.state = TaskState::Queued;
            self.status = format!("已加入队列：{}", task.title);
        } else {
            let error = "下载地址与所选版本或刷机类型不匹配".to_string();
            self.status = error.clone();
            task.state = TaskState::Failed(error);
        }
    }

    fn task_view(&self, task: &TaskItem, context: &mut ViewContext<Self>) -> View {
        let done = task.progress.done.load(Ordering::Relaxed);
        let total = task.progress.total.load(Ordering::Relaxed);
        let percent = if total > 0 {
            done as f64 / total as f64 * 100.0
        } else {
            0.0
        };
        let phase = match &task.state {
            TaskState::Resolving => "正在解析地址…".to_string(),
            TaskState::Queued => "排队中".to_string(),
            TaskState::Running => task.progress.phase(),
            TaskState::Pausing => "正在暂停…".to_string(),
            TaskState::Cancelling => "正在取消…".to_string(),
            TaskState::Paused => "已暂停".to_string(),
            TaskState::Cancelled => "已取消".to_string(),
            TaskState::Done if task.md5.is_some() => "已完成 · MD5 校验通过".to_string(),
            TaskState::Done => "已完成 · 来源未提供校验值".to_string(),
            TaskState::Failed(err) => format!("失败：{err}"),
        };

        let toggle_label = task.state.toggle_label();
        let id = task.id;
        let toggle = Button::new()
            .is_enabled(toggle_label.is_some())
            .on_click(context.callback(move |_: ()| Msg::ToggleTask(id)))
            .content(toggle_label.unwrap_or("暂停"));
        let cancel = Button::new()
            .is_enabled(task.state.can_cancel())
            .on_click(context.callback(move |_: ()| Msg::CancelTask(id)))
            .content("取消");
        let open = Button::new()
            .is_enabled(task.dest.is_some())
            .on_click(context.callback(move |_: ()| Msg::OpenTask(id)))
            .content("打开");
        let remove = Button::new()
            .is_enabled(task.state.can_remove())
            .on_click(context.callback(move |_: ()| Msg::RemoveTask(id)))
            .content("移除");

        StackPanel::new().spacing(6.0).children((
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(10.0)
                .children((
                    TextBlock::new().text(task.title.clone()).font_weight(FontWeight::BOLD),
                    TextBlock::new().text(phase).font_size(12.0),
                )),
            ProgressBar::new().maximum(100.0).value(percent.min(100.0)),
            TextBlock::new().font_size(12.0).text(format!(
                "本次平均 {:.1} MiB/s · 峰值 {:.1} MiB/s · 剩余 {} · {}",
                task.stats.average / 1048576., task.stats.peak / 1048576.,
                task.stats.eta(done, total), task.progress.host()
            )),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .children((
                    TextBlock::new().text(format!(
                        "{:.1}% · {:.1} MiB/s · {} / {}",
                        percent,
                        task.stats.speed / 1024.0 / 1024.0,
                        human(done),
                        human(total),
                    )),
                    TextBlock::new().text("限速 MiB/s"),
                    NumberBox::new().width(120.0).minimum(0.0).maximum(10240.0)
                        .value(task.progress.limit.get() as f64)
                        .on_value_changed(context.callback(move |v| Msg::TaskLimit(id, v))),
                    toggle,
                    cancel,
                    open,
                    remove,
                )),
        ))
    }
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

impl Component for AppState {
    type Input = ();
    type Message = Msg;

    fn create(_input: &(), context: &ComponentContext<Self>) -> Self {
        let tick = context.spawn_background(|_token| {
            std::thread::sleep(Duration::from_millis(500));
            Msg::Tick
        });
        let settings = config::load();
        download::global_limit(settings.limit_mib);
        let (tasks, queue_lock, queue_error) = match queue::load() {
            Ok((lock, tasks)) => (tasks, Some(lock), None),
            Err(e) => (Vec::new(), None, Some(format!("本次不保存队列 · {e}"))),
        };
        net::configure(if settings.use_system_proxy {
            net::system_proxy()
        } else {
            None
        });
        context.spawn_background(|_| Msg::Loaded(Mode::Snapshot, catalog::load(Mode::Snapshot)));
        Self {
            devices: Vec::new(),
            cached: HashMap::new(),
            roms: Vec::new(),
            device_index: None,
            rom_key: None,
            device_view: Vec::new(),
            rom_view: Vec::new(),
            search: String::new(),
            category: 0,
            category_labels: Vec::new(),
            region: String::new(),
            method: String::new(),
            branch: String::new(),
            version_query: String::new(),
            region_options: Vec::new(),
            branch_options: Vec::new(),
            next_id: tasks.len() as u64 + 1,
            tasks,
            queue_error,
            queue_lock,
            draft: settings.clone(),
            settings,
            show_settings: false,
            changelog: None,
            status: "正在获取固件目录…".into(),
            loading: true,
            updated: None,
            catalog_warning: String::new(),
            history_tasks: Vec::new(),
            history_rows: Default::default(),
            history_pending: 0,
            history_errors: Vec::new(),
            generation: 0,
            settings_note: String::new(),
            _tick: Some(tick),
        }
    }

    fn update(&mut self, message: Msg, context: &ComponentContext<Self>) {
        match message {
            Msg::Refresh if !self.loading => self.load_catalog(Mode::Force, context),
            Msg::RetryHistory if self.history_pending == 0 => self.spawn_history(Mode::Force, context),
            Msg::ClearCache if !self.loading => {
                self.stop_history();
                self.loading = true;
                self.settings_note = "正在清理缓存…".into();
                context.spawn_background(|_| Msg::Cleared(cache::clear(&cache::dir()).map_err(|e| e.to_string())));
            }
            Msg::Refresh | Msg::RetryHistory | Msg::ClearCache => {}
            Msg::Cleared(result) => {
                self.loading = false;
                self.settings_note = match result {
                    Ok(()) => "缓存已清除，当前列表保留。点击刷新可重新获取数据。".into(),
                    Err(e) => format!("清理失败：{e}"),
                };
                self.status = self.settings_note.clone();
            }
            Msg::Loaded(mode, Ok(data)) => {
                let previous = self.device_index.map(|i| self.devices[i].base.clone());
                self.updated = Some(data.updated);
                self.catalog_warning = data.warnings.join(" · ");
                self.loading = false;
                #[cfg(debug_assertions)]
                if std::env::var("KITESIFT_SETTINGS").is_ok()
                    || std::env::args().any(|arg| arg == "--settings")
                {
                    self.show_settings = true;
                }
                self.devices = data.devices;
                self.cached = data.roms;
                let counts = category_counts(&self.devices);
                let mut labels = vec!["全部分类".to_string()];
                for (index, name) in CATEGORIES.iter().enumerate() {
                    labels.push(format!("{name} ({})", counts[index]));
                }
                self.category_labels = labels;
                #[cfg(debug_assertions)]
                if let Ok(name) = std::env::var("KITESIFT_CAT") {
                    if let Some(index) = CATEGORIES.iter().position(|c| *c == name) {
                        self.category = index + 1;
                    }
                }
                self.rebuild_devices();
                self.status = format!("{} 款机型", self.devices.len());
                self.device_index = self.devices.iter().position(|d| Some(&d.base) == previous.as_ref());
                let retained = self.device_index.is_some();
                if !retained {
                    self.stop_history();
                    self.history_rows = Default::default();
                    self.roms.clear();
                    self.rom_key = None;
                    self.region.clear();
                    self.branch.clear();
                    self.method.clear();
                    self.version_query.clear();
                    self.refresh_options();
                    self.rebuild_roms();
                    self.device_index = self.device_view.first().copied();
                }
                if mode == Mode::Snapshot && data.expired {
                    self.load_catalog(Mode::Normal, context);
                }
                if self.device_index.is_some() {
                    self.combine_versions();
                    if !retained || mode == Mode::Force {
                        self.spawn_history(if mode == Mode::Force { Mode::Force } else { Mode::Normal }, context);
                    }
                    #[cfg(debug_assertions)]
                    if std::env::var("KITESIFT_AUTODL").is_ok() {
                        if let Some(position) = self.rom_view.first().copied() {
                            self.rom_key = Some(self.roms[position].key());
                            self.queue_task(context);
                        }
                    }
                }
            }
            Msg::Loaded(Mode::Snapshot, Err(_)) => self.load_catalog(Mode::Normal, context),
            Msg::Loaded(mode, Err(err)) => {
                self.loading = false;
                self.catalog_warning = format!("目录加载失败：{err}");
                self.status = if self.devices.is_empty() { "请检查网络后刷新" } else { "已保留当前列表" }.into();
                if mode == Mode::Force { self.spawn_history(Mode::Force, context); }
            }
            Msg::SelectDevice(position) => {
                let target = position.and_then(|p| self.device_view.get(p).copied());
                if target == self.device_index && !self.roms.is_empty() {
                    return;
                }
                self.stop_history();
                self.history_rows = Default::default();
                self.device_index = target;
                self.rom_key = None;
                self.roms.clear();
                self.rom_view.clear();
                self.region.clear();
                self.method.clear();
                self.branch.clear();
                self.version_query.clear();
                self.refresh_options();
                self.combine_versions();
                self.spawn_history(Mode::Normal, context);
            }
            Msg::History(generation, slot, source, result) => {
                if generation != self.generation { return; }
                self.history_pending -= 1;
                let warning = match result {
                    Ok(entry) => {
                        self.history_rows[slot] = entry.value;
                        self.combine_versions();
                        entry.warning
                    }
                    Err(e) => Some(e),
                };
                if let Some(err) = warning {
                    self.history_errors.push(format!("{}：{err}", source.label()));
                }
            }
            Msg::SelectRom(device, key) => {
                if self.device_index == device {
                    self.rom_key = key.filter(|key| {
                        self.rom_view.iter().any(|&index| self.roms[index].matches(key))
                    });
                }
            }
            Msg::Search(text) => {
                self.search = text;
                self.rebuild_devices();
            }
            Msg::FilterCategory(position) => {
                self.category = position.unwrap_or(0);
                self.rebuild_devices();
            }
            Msg::FilterRegion(position) => {
                self.region = position
                    .and_then(|p| self.region_options.get(p.wrapping_sub(1)).cloned())
                    .unwrap_or_default();
                self.rebuild_roms();
            }
            Msg::FilterMethod(position) => {
                self.method = match position {
                    Some(1) => "卡刷".into(),
                    Some(2) => "线刷".into(),
                    _ => String::new(),
                };
                self.rebuild_roms();
            }
            Msg::FilterBranch(position) => {
                self.branch = position
                    .and_then(|p| self.branch_options.get(p.wrapping_sub(1)).cloned())
                    .unwrap_or_default();
                self.rebuild_roms();
            }
            Msg::FilterVersion(text) => {
                self.version_query = text;
                self.rebuild_roms();
            }
            Msg::Download => self.queue_task(context),
            Msg::Tick => {
                self._tick = Some(context.spawn_background(|_token| {
                    std::thread::sleep(Duration::from_millis(500));
                    Msg::Tick
                }));
                #[cfg(debug_assertions)]
                if std::env::var("KITESIFT_AUTODL2").is_ok()
                    && self.tasks.is_empty()
                    && self.roms.len() > 40
                {
                    if let Some(position) = self
                        .rom_view
                        .iter()
                        .rev()
                        .find(|i| self.roms[**i].url.is_empty() && self.roms[**i].detail.is_some())
                        .copied()
                    {
                        self.rom_key = Some(self.roms[position].key());
                        self.queue_task(context);
                    }
                }
                for task in self.tasks.iter_mut() {
                    if task.state.active() {
                        task.stats.update(task.progress.received.load(Ordering::Relaxed), Instant::now());
                    } else {
                        task.stats.speed = 0.;
                    }
                }
            }
            Msg::ToggleTask(id) => {
                let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) else {
                    return;
                };
                match task.state {
                    TaskState::Running => {
                        task.state = TaskState::Pausing;
                        task.progress.paused.store(true, Ordering::Relaxed);
                        self.status = format!("正在暂停：{}", task.title);
                    }
                    TaskState::Paused if task.urls.is_empty() => self.resolve_task(id, context),
                    TaskState::Paused => {
                        task.state = TaskState::Queued;
                        self.status = format!("已重新加入队列：{}", task.title);
                    }
                    TaskState::Failed(_) if task.urls.is_empty() => self.resolve_task(id, context),
                    TaskState::Failed(_) => {
                        let urls = task.urls.clone();
                        self.assign_urls(id, urls);
                    }
                    _ => {}
                }
                self.start_pending(context);
            }
            Msg::CancelTask(id) => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) {
                    let has_partial = task.state == TaskState::Paused
                        || task.progress.total.load(Ordering::Relaxed) > 0;
                    match task.state {
                        TaskState::Paused if task.dest.is_none() => task.state = TaskState::Cancelled,
                        TaskState::Paused | TaskState::Queued if has_partial => {
                            if let Some(dest) = task.dest.clone() {
                                task.state = TaskState::Cancelling;
                                self.status = format!("正在取消：{}", task.title);
                                task.handle = Some(context.spawn_background(move |_token| {
                                    Msg::TaskDone(id, download::discard_partial(&dest).map(|()| Outcome::Cancelled))
                                }));
                            }
                        }
                        TaskState::Resolving | TaskState::Queued => {
                            task.handle = None;
                            task.state = TaskState::Cancelled;
                            self.status = format!("已取消：{}", task.title);
                        }
                        TaskState::Running | TaskState::Pausing => {
                            task.state = TaskState::Cancelling;
                            self.status = format!("正在取消：{}", task.title);
                            task.progress.cancel.store(true, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                }
                self.start_pending(context);
            }
            Msg::RemoveTask(id) => {
                self.tasks.retain(|t| t.id != id || !t.state.can_remove());
                self.start_pending(context);
            }
            Msg::OpenTask(id) => {
                if let Some(task) = self.tasks.iter().find(|t| t.id == id) {
                    let _ = std::fs::create_dir_all(&task.folder);
                    let _ = std::process::Command::new("explorer").arg(&task.folder).spawn();
                }
            }
            Msg::TaskDone(id, result) => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == id && t.state.active()) {
                    let (state, text) = match result {
                        Ok(Outcome::Done) => (TaskState::Done, format!("下载完成：{}", task.title)),
                        Ok(Outcome::Paused) => (TaskState::Paused, format!("已暂停：{}", task.title)),
                        Ok(Outcome::Cancelled) => (TaskState::Cancelled, format!("已取消：{}", task.title)),
                        Err(err) => (TaskState::Failed(err.clone()), format!("下载失败：{err}")),
                    };
                    task.stats.update(task.progress.received.load(Ordering::Relaxed), Instant::now());
                    task.stats.speed = 0.;
                    task.state = state;
                    task.handle = None;
                    logln!("{text}");
                    self.status = text;
                }
                self.start_pending(context);
            }
            Msg::CopyLink => {
                if let Some(rom) = self.selected_rom() {
                    let _ = std::process::Command::new("cmd")
                        .args(["/c", "echo", &rom.url])
                        .spawn();
                    self.status = "链接已复制".into();
                }
            }
            Msg::OpenBrowser => {
                if let Some(rom) = self.selected_rom() {
                    let _ = std::process::Command::new("cmd")
                        .args(["/c", "start", "", &rom.url])
                        .spawn();
                }
            }
            Msg::ShowLog => {
                if let Some(rom) = self.selected_rom() {
                    let text = format!(
                        "机型：{}\n地区：{}\n类型：{}\n分支：{}\n安卓：{}\n大小：{}\nMD5：{}",
                        self.device_index
                            .and_then(|i| self.devices.get(i))
                            .map(|d| d.name.clone())
                            .unwrap_or_default(),
                        rom.region,
                        rom.method,
                        rom.branch,
                        rom.android,
                        rom.size_text,
                        if rom.md5.is_empty() { "未提供" } else { &rom.md5 }
                    );
                    self.changelog = Some((rom.version.clone(), text));
                }
            }
            Msg::Resolved(id, result) => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == id && t.state == TaskState::Resolving) {
                    match result {
                        Ok(urls) => self.assign_urls(id, urls),
                        Err(err) => {
                            task.handle = None;
                            task.state = TaskState::Failed(err.clone());
                            self.status = err;
                        }
                    }
                }
                self.start_pending(context);
            }
            Msg::OpenSettings => {
                self.draft = self.settings.clone();
                self.settings_note.clear();
                self.show_settings = true;
            }
            Msg::CloseSettings(saved) => {
                if saved {
                    if let Err(err) = config::save(&self.draft) {
                        self.settings_note = err;
                        return;
                    }
                    self.settings = self.draft.clone();
                    download::global_limit(self.settings.limit_mib);
                    self.apply_proxy();
                    self.start_pending(context);
                }
                self.show_settings = false;
            }
            Msg::SetDir(dir) => self.draft.download_dir = dir,
            Msg::SetConns(value) => {
                if let Some(value) = value {
                    self.draft.connections = value as usize;
                }
            }
            Msg::SetMaxTasks(value) => {
                if let Some(value) = value {
                    self.draft.max_tasks = value as usize;
                }
            }
            Msg::GlobalLimit(Some(v)) => self.draft.limit_mib = v.round().clamp(0.,10240.) as u64,
            Msg::TaskLimit(id, Some(v)) => {
                if let Some(task) = self.tasks.iter().find(|t| t.id == id) {
                    let limit = v.round().clamp(0.,10240.) as u64;
                    if task.progress.limit.get() != limit {
                        task.progress.limit.set(limit);
                        self.persist();
                    }
                }
            }
            Msg::TaskLimit(_, None) | Msg::GlobalLimit(None) => {}
            Msg::SetProxy(enabled) => self.draft.use_system_proxy = enabled,
            Msg::CloseChangelog => self.changelog = None,
        }
    }

    fn view(&self, _input: &(), context: &mut ViewContext<Self>) -> View {
        context.window_title(WINDOW_TITLE);
        context.window_visuals(
            WindowVisuals::new()
                .backdrop(WindowBackdrop::Mica)
                .client_size(1120.0, 780.0),
        );

        let device_items: Vec<KeyedView> = self
            .device_view
            .iter()
            .map(|index| {
                let device = &self.devices[*index];
                KeyedView::new(
                    format!("d:{}", device.base),
                    TextBlock::new().text(format!("{}   ·   {}", device.name, device.base)),
                )
                
            })
            .collect();

        let selected_position = self
            .device_index
            .and_then(|index| self.device_view.iter().position(|i| *i == index));

        let device_list = ListView::new()
            .selected_index(selected_position)
            .on_selection_changed(context.callback(Msg::SelectDevice))
            .collection_slot(ListViewSlot::Items, device_items);

        let search = TextBox::new()
            .placeholder_text("搜索机型 / 代号")
            .text(self.search.clone())
            .on_text_changed(context.callback(Msg::Search));

        let category_items = if self.category_labels.is_empty() {
            CATEGORIES
                .iter()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
        } else {
            self.category_labels.clone()
        };
        let category_combo = ComboBox::new()
            .items_source(category_items)
            .selected_index(Some(self.category))
            .on_selection_changed(context.callback(Msg::FilterCategory));

        let left = Grid::new()
            .rows([
                GridLength::Auto,
                GridLength::Auto,
                GridLength::Auto,
                GridLength::STAR,
            ])
            .row_spacing(8.0)
            .children((
                TextBlock::new()
                    .text(format!("机型 · {}", self.device_view.len()))
                    .grid_row(0),
                Border::new().grid_row(1).content(category_combo),
                search.grid_row(2),
                Border::new().grid_row(3).content(device_list),
            ));

        let region_items: Vec<String> = std::iter::once("全部地区".to_string())
            .chain(self.region_options.iter().cloned())
            .collect();
        let region_selected = if self.region.is_empty() {
            Some(0)
        } else {
            self.region_options
                .iter()
                .position(|r| *r == self.region)
                .map(|p| p + 1)
        };
        let region_combo = ComboBox::new()
            .items_source(region_items)
            .selected_index(region_selected)
            .on_selection_changed(context.callback(Msg::FilterRegion));

        let method_combo = ComboBox::new()
            .items_source(vec!["全部类型".to_string(), "卡刷".into(), "线刷".into()])
            .selected_index(if self.method.is_empty() {
                Some(0)
            } else if self.method == "卡刷" {
                Some(1)
            } else {
                Some(2)
            })
            .on_selection_changed(context.callback(Msg::FilterMethod));

        let branch_items: Vec<String> = std::iter::once("全部分支".to_string())
            .chain(self.branch_options.iter().cloned())
            .collect();
        let branch_selected = if self.branch.is_empty() {
            Some(0)
        } else {
            self.branch_options
                .iter()
                .position(|b| *b == self.branch)
                .map(|p| p + 1)
        };
        let branch_combo = ComboBox::new()
            .items_source(branch_items)
            .selected_index(branch_selected)
            .on_selection_changed(context.callback(Msg::FilterBranch));

        let version_box = TextBox::new()
            .placeholder_text("筛选版本号")
            .text(self.version_query.clone())
            .on_text_changed(context.callback(Msg::FilterVersion));

        let filters = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children((region_combo, method_combo, branch_combo, version_box));

        let rom_items: Vec<KeyedView> = self
            .rom_view
            .iter()
            .map(|index| {
                let rom = &self.roms[*index];
                KeyedView::new(
                    format!("r:{}:{}:{}", rom.version, rom.region, rom.method),
                    TextBlock::new().text(format!(
                        "{}   ·   {}   ·   {}   ·   {}   ·   {}   ·   {}",
                        rom.version, rom.region, rom.method, rom.branch, rom.size_text, rom.date
                    )),
                )
                
            })
            .collect();

        let keys: Vec<_> = self.rom_view.iter().map(|&index| self.roms[index].key()).collect();
        let rom_selected = self.rom_key.as_ref().and_then(|key| keys.iter().position(|item| item == key));
        let device = self.device_index;

        let rom_list = ListView::new()
            .selected_index(rom_selected)
            .on_selection_changed(context.callback(move |position: Option<usize>| {
                Msg::SelectRom(device, position.and_then(|index| keys.get(index).cloned()))
            }))
            .collection_slot(ListViewSlot::Items, rom_items);

        let selected_text = self
            .selected_rom()
            .map(|rom| {
                format!(
                    "{} · {} · {} · {}",
                    rom.version, rom.region, rom.method, rom.size_text
                )
            })
            .unwrap_or_else(|| "未选择版本".into());

        let download_bar = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(10.0)
            .children((
                TextBlock::new()
                    .text(selected_text)
                    .font_weight(FontWeight::MEDIUM),
                Button::new()
                    .style(ButtonStyle::Accent)
                    .is_enabled(self.rom_key.is_some())
                    .on_click(context.callback(|_: ()| Msg::Download))
                    .content("下载所选固件"),
                Button::new()
                    .on_click(context.callback(|_: ()| Msg::CopyLink))
                    .content("复制链接"),
                Button::new()
                    .on_click(context.callback(|_: ()| Msg::OpenBrowser))
                    .content("浏览器打开"),
                Button::new()
                    .on_click(context.callback(|_: ()| Msg::ShowLog))
                    .content("详情"),
            ));

        let rom_border = Border::new().grid_row(1).content(rom_list);
        let right = Grid::new()
            .rows([GridLength::Auto, GridLength::STAR, GridLength::Auto])
            .row_spacing(8.0)
            .children((
                Border::new().grid_row(0).content(filters),
                rom_border,
                Border::new().grid_row(2).content(download_bar),
            ));

        let age = self.updated.and_then(|time| time.elapsed().ok()).map(|d| match d.as_secs() {
            0..60 => "刚刚更新".into(),
            60..3600 => format!("{} 分钟前更新", d.as_secs() / 60),
            3600..86400 => format!("{} 小时前更新", d.as_secs() / 3600),
            n => format!("{} 天前更新", n / 86400),
        }).unwrap_or_default();
        let history_status = if self.history_pending > 0 {
            "正在加载历史版本…".to_string()
        } else if self.history_errors.is_empty() {
            format!("{} 个版本", self.roms.len())
        } else {
            self.history_errors.join(" · ")
        };
        let header = Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .column_spacing(12.0)
            .children((
                StackPanel::new().spacing(3.0).children((
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(12.0).children((
                        TextBlock::new().text(APP_NAME).font_size(24.0).font_weight(FontWeight::BOLD),
                        TextBlock::new().text("第三方固件下载器 · 非官方").font_size(12.0)
                            .vertical_alignment(VerticalAlignment::Center),
                    )),
                    TextBlock::new().text(self.status.clone()).font_size(12.0).text_wrapping(TextWrapping::Wrap),
                    TextBlock::new().text(if self.catalog_warning.is_empty() { history_status }
                        else { format!("{} · {history_status}", self.catalog_warning) })
                        .font_size(12.0).text_wrapping(TextWrapping::Wrap),
                )),
                Border::new().grid_column(1).content(
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(8.0).children((
                        TextBlock::new().text(age).font_size(12.0).vertical_alignment(VerticalAlignment::Center),
                        Button::new().is_enabled(!self.loading)
                            .on_click(context.callback(|_: ()| Msg::Refresh))
                            .content(if self.loading { "刷新中…" } else { "刷新" }),
                        Button::new().is_enabled(!self.loading && self.history_pending == 0 && !self.history_errors.is_empty())
                            .on_click(context.callback(|_: ()| Msg::RetryHistory)).content("重试历史"),
                        Button::new().on_click(context.callback(|_: ()| Msg::OpenSettings)).content("设置"),
                    )),
                ),
            ));

        let task_items: Vec<KeyedView> = self
            .tasks
            .iter()
            .map(|task| KeyedView::new(format!("t{}", task.id), self.task_view(task, context)))
            .collect();
        let tasks_body: View = if self.tasks.is_empty() {
            TextBlock::new()
                .text("暂无下载任务 · 选择版本后点「下载所选固件」")
                .font_size(12.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .into()
        } else {
            ListView::new()
                .collection_slot(ListViewSlot::Items, task_items)
                .into()
        };

        let tasks_panel = Grid::new()
            .rows([GridLength::Auto, GridLength::Pixel(170.0)])
            .row_spacing(6.0)
            .children((
                TextBlock::new()
                    .text(self.queue_error.as_deref().unwrap_or("下载任务 · 限速填 0 表示不限速"))
                    .font_size(16.0)
                    .grid_row(0),
                Border::new()
                    .grid_row(1)
                    .background(Brush::Solid(CARD))
                    .corner_radius(CornerRadius::uniform(8.0))
                    .padding(Thickness::uniform(8.0))
                    .content(tasks_body),
            ));

        let body = Grid::new()
            .columns([GridLength::Pixel(320.0), GridLength::STAR])
            .column_spacing(12.0)
            .children((
                Border::new()
                    .grid_column(0)
                    .background(Brush::Solid(CARD))
                    .corner_radius(CornerRadius::uniform(8.0))
                    .padding(Thickness::uniform(12.0))
                    .content(left),
                Border::new()
                    .grid_column(1)
                    .background(Brush::Solid(CARD))
                    .corner_radius(CornerRadius::uniform(8.0))
                    .padding(Thickness::uniform(12.0))
                    .content(right),
            ));

        let mut children: Vec<KeyedView> = vec![
            KeyedView::new("header", Border::new().grid_row(0).content(header)),
            KeyedView::new(
                format!("body-{}", self.device_index.unwrap_or(usize::MAX)),
                Border::new().grid_row(1).content(body),
            ),
            KeyedView::new("tasks", Border::new().grid_row(2).content(tasks_panel)),
        ];

        if self.show_settings {
            children.push(KeyedView::new("settings", self.settings_overlay(context)));
        }
        if let Some((title, text)) = &self.changelog {
            children.push(KeyedView::new(
                "changelog",
                self.changelog_overlay(title, text, context),
            ));
        }

        Border::new().padding(Thickness::uniform(16.0)).content(
            Grid::new()
                .rows([
                    GridLength::Auto,
                    GridLength::STAR,
                    GridLength::Auto,
                ])
                .row_spacing(12.0)
                .keyed_children(children),
        )
    }
}

impl AppState {
    fn apply_proxy(&mut self) {
        if self.settings.use_system_proxy {
            match net::system_proxy() {
                Some(url) => {
                    net::configure(Some(url.clone()));
                    self.status = format!("设置已保存 · 代理 {url}");
                }
                None => {
                    net::configure(None);
                    self.status = "设置已保存 · 未检测到系统代理，已改回直连".into();
                }
            }
        } else {
            net::configure(None);
            self.status = "设置已保存".into();
        }
    }

    fn settings_overlay(&self, context: &mut ViewContext<Self>) -> View {
        let content = StackPanel::new().spacing(10.0).children((
            TextBlock::new()
                .text("设置")
                .font_size(22.0)
                .font_weight(FontWeight::BOLD),
            TextBlock::new().text("下载目录"),
            TextBox::new()
                .text(self.draft.download_dir.clone())
                .on_text_changed(context.callback(Msg::SetDir)),
            TextBlock::new().text("每个任务的连接数上限（1–64）"),
            NumberBox::new()
                .value(self.draft.connections as f64)
                .minimum(1.0)
                .maximum(64.0)
                .on_value_changed(context.callback(Msg::SetConns)),
            TextBlock::new().text("同时下载的任务数（1–5）"),
            NumberBox::new()
                .value(self.draft.max_tasks as f64)
                .minimum(1.0)
                .maximum(5.0)
                .on_value_changed(context.callback(Msg::SetMaxTasks)),
            StackPanel::new().orientation(Orientation::Horizontal).spacing(8.0).children((
                TextBlock::new().text("全局限速 MiB/s（0 不限速）"),
                NumberBox::new().width(140.0).minimum(0.0).maximum(10240.0)
                    .value(self.draft.limit_mib as f64)
                    .on_value_changed(context.callback(Msg::GlobalLimit)),
            )),
            CheckBox::new()
                .is_checked(self.draft.use_system_proxy)
                .on_is_checked_changed(context.callback(Msg::SetProxy))
                .content("使用 Windows 系统代理（Clash / v2ray 等）"),
            TextBlock::new()
                .text(if self.settings_note.is_empty() { "清除缓存只移除目录和历史数据，保留固件与下载进度。" } else { &self.settings_note })
                .text_wrapping(TextWrapping::Wrap)
                .font_size(11.0)
                .foreground(Brush::Solid(MUTED)),
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .children((
                    Button::new()
                        .style(ButtonStyle::Accent)
                        .on_click(context.callback(|_: ()| Msg::CloseSettings(true)))
                        .content("保存"),
                    Button::new()
                        .on_click(context.callback(|_: ()| Msg::CloseSettings(false)))
                        .content("取消"),
                    Button::new().is_enabled(!self.loading)
                        .on_click(context.callback(|_: ()| Msg::ClearCache)).content("清除缓存"),
                )),
        ));

        Grid::new()
            .grid_row_span(3)
            .background(Brush::Solid(SHADE))
            .children((Border::new()
                .width(520.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .background(Brush::Theme(ThemeBrush::SolidBackground))
                .border_brush(Brush::Theme(ThemeBrush::CardStroke))
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(10.0))
                .padding(Thickness::uniform(20.0))
                .content(content),))
    }

    fn changelog_overlay(
        &self,
        title: &str,
        text: &str,
        context: &mut ViewContext<Self>,
    ) -> View {
        let content = Grid::new()
            .rows([GridLength::Auto, GridLength::STAR, GridLength::Auto])
            .row_spacing(10.0)
            .children((
                TextBlock::new()
                    .text(title)
                    .font_size(20.0)
                    .font_weight(FontWeight::BOLD)
                    .grid_row(0),
                Border::new()
                    .grid_row(1)
                    .content(ScrollViewer::new().content(
                        TextBlock::new().text(text).text_wrapping(TextWrapping::Wrap),
                    )),
                Border::new().grid_row(2).content(
                    Button::new()
                        .on_click(context.callback(|_: ()| Msg::CloseChangelog))
                        .content("关闭"),
                ),
            ));

        Grid::new()
            .grid_row_span(3)
            .background(Brush::Solid(SHADE))
            .children((Border::new()
                .width(560.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .background(Brush::Theme(ThemeBrush::SolidBackground))
                .border_brush(Brush::Theme(ThemeBrush::CardStroke))
                .border_thickness(Thickness::uniform(1.0))
                .corner_radius(CornerRadius::uniform(10.0))
                .padding(Thickness::uniform(20.0))
                .content(content),))
    }
}

/// 给 WinUI 窗口设置 exe 内嵌图标（任务栏 / 标题栏 / Alt-Tab）
mod winicon {

    #[link(name = "user32")]
    unsafe extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> isize;
        fn SendMessageW(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
        fn LoadImageW(inst: isize, name: *const u16, kind: u32, cx: i32, cy: i32, flags: u32) -> isize;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
    }

    const WM_SETICON: u32 = 0x0080;
    const IMAGE_ICON: u32 = 1;
    const LR_SHARED: u32 = 0x8000;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;

    pub fn apply() {
        let title: Vec<u16> = super::WINDOW_TITLE.encode_utf16().chain(std::iter::once(0)).collect();
        for _ in 0..60 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let hwnd = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
            if hwnd == 0 {
                continue;
            }
            unsafe {
                let module = GetModuleHandleW(std::ptr::null());
                let resource = 1usize as *const u16;
                let big = LoadImageW(module, resource, IMAGE_ICON, 32, 32, LR_SHARED);
                let small = LoadImageW(module, resource, IMAGE_ICON, 16, 16, LR_SHARED);
                if big != 0 {
                    SendMessageW(hwnd, WM_SETICON, ICON_BIG, big);
                }
                if small != 0 {
                    SendMessageW(hwnd, WM_SETICON, ICON_SMALL, small);
                }
            }
            return;
        }
    }
}

fn main() {
    logger::init();
    logln!("exe: {:?}", std::env::current_exe());
    std::thread::spawn(winicon::apply);
    windows_reactor::App::run_component::<AppState>(()).unwrap();
}
