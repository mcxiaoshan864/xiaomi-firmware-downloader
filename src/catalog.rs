//! 机型 / 版本 / 历史版本解析（数据来自 XiaomiFirmwareUpdater 追踪库）。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::SystemTime;
use crate::cache::{self, Mode};

use crate::net;

#[derive(Clone, Debug)]
pub struct Device {
    pub base: String,
    pub name: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Rom {
    pub version: String,
    pub region: String,
    pub method: String,
    pub branch: String,
    pub android: String,
    pub size_text: String,
    pub date: String,
    pub url: String,
    pub md5: String,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct RomKey {
    pub version: String,
    pub region: String,
    pub method: String,
}

impl Rom {
    pub fn key(&self) -> RomKey {
        RomKey {
            version: self.version.clone(),
            region: self.region.clone(),
            method: self.method.clone(),
        }
    }

    pub fn matches(&self, key: &RomKey) -> bool {
        self.version == key.version && self.region == key.region && self.method == key.method
    }
}

pub fn merge_roms(roms: &mut Vec<Rom>, extra: Vec<Rom>) {
    let mut entries: HashMap<RomKey, Rom> = HashMap::new();
    for rom in std::mem::take(roms).into_iter().chain(extra) {
        if rom.version.trim().is_empty() {
            continue;
        }
        let strength = |r: &Rom| (!r.url.is_empty(), !r.md5.is_empty());
        match entries.entry(rom.key()) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(rom);
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                if strength(&rom) > strength(slot.get()) {
                    slot.insert(rom);
                }
            }
        }
    }
    roms.extend(entries.into_values());
    roms.sort_by(|a, b| {
        b.date
            .cmp(&a.date)
            .then_with(|| b.version.cmp(&a.version))
            .then_with(|| a.region.cmp(&b.region))
            .then_with(|| a.method.cmp(&b.method))
    });
}

pub struct Catalog {
    pub updated: SystemTime,
    pub expired: bool,
    pub warnings: Vec<String>,
    pub devices: Vec<Device>,
    pub roms: HashMap<String, Vec<Rom>>,
}

const REGIONS: &[(&str, &str)] = &[
    ("Latin America", "拉美"),
    ("South Africa", "南非"),
    ("Saudi Arabia", "沙特"),
    ("Hong Kong", "香港"),
    ("Singapore", "新加坡"),
    ("Indonesia", "印尼"),
    ("Philippines", "菲律宾"),
    ("Malaysia", "马来西亚"),
    ("Thailand", "泰国"),
    ("Vietnam", "越南"),
    ("Pakistan", "巴基斯坦"),
    ("Bangladesh", "孟加拉"),
    ("Kazakhstan", "哈萨克斯坦"),
    ("Ukraine", "乌克兰"),
    ("Turkey", "土耳其"),
    ("Russia", "俄罗斯"),
    ("Taiwan", "台湾"),
    ("Japan", "日本"),
    ("India", "印度"),
    ("Korea", "韩国"),
    ("Brazil", "巴西"),
    ("Mexico", "墨西哥"),
    ("Poland", "波兰"),
    ("Spain", "西班牙"),
    ("Italy", "意大利"),
    ("Germany", "德国"),
    ("France", "法国"),
    ("Macau", "澳门"),
    ("Global", "国际"),
    ("Europe", "欧洲"),
    ("EEA", "欧洲"),
    ("China", "中国"),
    ("Egypt", "埃及"),
    ("Israel", "以色列"),
    ("UAE", "阿联酋"),
];

fn split_region(name: &str) -> (String, String) {
    for (en, cn) in REGIONS {
        let suffix = format!(" {en}");
        if let Some(stripped) = name.strip_suffix(&suffix) {
            return (stripped.trim().to_string(), cn.to_string());
        }
    }
    (name.trim().to_string(), String::new())
}

fn base_codename(code: &str) -> String {
    let mut s = code.to_string();
    if let Some(stripped) = s.strip_suffix("_global") {
        s = stripped.to_string();
        if let Some(index) = s.rfind('_') {
            let tail = &s[index + 1..];
            if tail.len() == 2 || tail.len() == 3 {
                s.truncate(index);
            }
        }
    }
    s
}

/// devices.yml: `code:` 后跟 `- 名称` `- 型号`
fn parse_devices(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim_end();
        if !trimmed.starts_with('-') && trimmed.ends_with(':') && !trimmed.starts_with(' ') {
            let code = trimmed.trim_end_matches(':').trim().to_string();
            if !code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                current = Some(code);
            }
            continue;
        }
        if let Some(code) = &current {
            if let Some(value) = trimmed.strip_prefix("- ") {
                let value = value.trim().trim_matches(|c| c == '\'' || c == '"');
                if !value.is_empty() {
                    out.entry(code.clone()).or_insert_with(|| value.to_string());
                }
            }
        }
    }
    out
}

fn unquote(value: &str) -> String {
    value.trim().trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn method_cn(method: &str) -> String {
    match method.trim() {
        "Recovery" => "卡刷".into(),
        "Fastboot" => "线刷".into(),
        other => other.into(),
    }
}

fn branch_cn(branch: &str) -> String {
    match branch.trim() {
        "Stable" => "稳定版".into(),
        "Stable Beta" => "稳定内测".into(),
        "Public Beta" => "公测版".into(),
        "Weekly" => "开发版".into(),
        "Beta" => "公测版".into(),
        other => other.into(),
    }
}

fn parse_latest(text: &str) -> Vec<(String, String, Rom)> {
    let mut items: Vec<HashMap<String, String>> = Vec::new();
    let mut current: Option<HashMap<String, String>> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("- ") {
            if let Some(item) = current.take() {
                items.push(item);
            }
            let mut map = HashMap::new();
            if let Some((key, value)) = rest.split_once(": ") {
                map.insert(key.trim().to_string(), value.trim().to_string());
            }
            current = Some(map);
        } else if let Some(item) = current.as_mut() {
            if let Some((key, value)) = line.trim().split_once(": ") {
                item.insert(key.trim().to_string(), value.trim().to_string());
            }
        }
    }
    if let Some(item) = current {
        items.push(item);
    }

    let mut out = Vec::new();
    for mut item in items {
        let url = unquote(item.get("link").map(String::as_str).unwrap_or(""));
        if url.is_empty() {
            continue;
        }
        let name = unquote(item.get("name").map(String::as_str).unwrap_or(""));
        let (_, region) = split_region(&name);
        let md5 = unquote(item.get("md5").map(String::as_str).unwrap_or(""));
        let rom = Rom {
            version: unquote(item.get("version").map(String::as_str).unwrap_or("")),
            region,
            method: method_cn(&unquote(item.get("method").map(String::as_str).unwrap_or(""))),
            branch: branch_cn(&unquote(item.get("branch").map(String::as_str).unwrap_or(""))),
            android: unquote(item.get("android").map(String::as_str).unwrap_or("")),
            size_text: unquote(item.get("size").map(String::as_str).unwrap_or("")),
            date: unquote(item.get("date").map(String::as_str).unwrap_or("")),
            url,
            md5: if md5.eq_ignore_ascii_case("none") { String::new() } else { md5 },
            detail: None,
        };
        let code = item.remove("codename").unwrap_or_default();
        let code = unquote(&code);
        out.push((code, name, rom));
    }
    out
}

fn unescape_html(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn strip_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push('\n');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn field(fields: &HashMap<String, String>, key: &str) -> String {
    fields.get(key).cloned().unwrap_or_default()
}

/// RSS：每个机型的历史版本
pub fn parse_rss(text: &str) -> Vec<Rom> {
    let mut roms = Vec::new();
    for chunk in text.split("<item>").skip(1) {
        let item = chunk.split("</item>").next().unwrap_or("");
        let between = |tag: &str| -> String {
            item.split(&format!("<{tag}>"))
                .nth(1)
                .and_then(|rest| rest.split(&format!("</{tag}>")).next())
                .map(unescape_html)
                .unwrap_or_default()
        };
        let title = between("title");
        let link = between("link").trim().to_string();
        let description = between("description");
        if link.is_empty() {
            continue;
        }

        // Tracker wraps field labels in <b>. Keep the following value on the same line.
        let cleaned = strip_tags(&description.replace("</b>", "").replace("</strong>", ""));
        let mut fields: HashMap<String, String> = HashMap::new();
        let mut changelog: Vec<String> = Vec::new();
        let mut in_changelog = false;
        for raw in cleaned.lines() {
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            if let Some((key, value)) = line.split_once(':') {
                let key = key.trim();
                if matches!(
                    key,
                    "Device" | "Codename" | "Version" | "Size" | "MD5" | "Changelog" | "Download"
                ) {
                    if key == "Changelog" {
                        in_changelog = true;
                        if !value.trim().is_empty() {
                            changelog.push(value.trim().to_string());
                        }
                        fields.insert(key.to_string(), String::new());
                        continue;
                    }
                    in_changelog = false;
                    fields.insert(key.to_string(), value.trim().to_string());
                    continue;
                }
            }
            if in_changelog {
                changelog.push(line.to_string());
            }
        }

        let version_field = field(&fields, "Version");
        let (version, android) = version_field
            .split_once('|')
            .map(|(v, a)| (v.trim().to_string(), a.trim().to_string()))
            .unwrap_or_else(|| (version_field.trim().to_string(), String::new()));

        let device = field(&fields, "Device");
        let (_, region) = split_region(&device);
        let method = if title.to_lowercase().contains("fastboot") {
            "线刷"
        } else {
            "卡刷"
        };
        let branch = if title.contains("Public Beta") {
            "公测版"
        } else if title.contains("Stable Beta") {
            "稳定内测"
        } else if version.contains(".DEV") {
            "公测版"
        } else if version.starts_with('V') || version.starts_with("OS") {
            "稳定版"
        } else {
            "开发版"
        };
        let md5 = field(&fields, "MD5");
        roms.push(Rom {
            version,
            region,
            method: method.to_string(),
            branch: branch.to_string(),
            android,
            size_text: field(&fields, "Size"),
            date: normalize_date(&between("pubDate")),
            url: link,
            md5: if md5.eq_ignore_ascii_case("none") { String::new() } else { md5 },
            detail: None,
        });
    }
    roms
}

fn devices(text: &str) -> Option<HashMap<String, String>> {
    let names = parse_devices(text);
    (!names.is_empty()).then_some(names)
}

fn latest(text: &str) -> Option<Vec<(String, String, Rom)>> {
    let mut entries = parse_latest(text);
    entries.retain(|(code, _, rom)| {
        valid_code(code) && !base_codename(code).is_empty() && !rom.version.is_empty()
            && net::firmware_url(&rom.url).is_some()
    });
    (!entries.is_empty()).then_some(entries)
}

fn valid_code(code: &str) -> bool {
    !code.is_empty() && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn load(mode: Mode) -> Result<Catalog, String> {
    let dir = cache::dir();
    let names = cache::read(&dir.join("data_devices.yml"), cache::DEVICES, mode, devices,
        || net::fetch_tracker("data/devices.yml", &|| false), &|| false)
        .map_err(|e| format!("机型列表：{e}"))?;
    let entries = cache::read(&dir.join("data_latest.yml"), cache::LATEST, mode, latest,
        || net::fetch_tracker("data/latest.yml", &|| false), &|| false)
        .map_err(|e| format!("最新固件：{e}"))?;
    let updated = entries.updated;
    let expired = names.expired || entries.expired;
    let warnings = [names.warning, entries.warning].into_iter().flatten().collect();
    let names = names.value;
    let entries = entries.value;

    let mut by_base: HashMap<String, Vec<Rom>> = HashMap::new();
    let mut display: HashMap<String, String> = HashMap::new();
    for (code, name, rom) in entries {
        let base = base_codename(&code);
        if base.is_empty() {
            continue;
        }
        by_base.entry(base.clone()).or_default().push(rom);
        let (clean, _) = split_region(&name);
        display.entry(base).or_insert(clean);
    }

    let mut devices: Vec<Device> = by_base
        .keys()
        .map(|base| {
            let name = names
                .get(base)
                .map(|n| split_region(n).0)
                .filter(|n| !n.is_empty())
                .or_else(|| display.get(base).cloned())
                .unwrap_or_else(|| base.clone());
            Device { base: base.clone(), name }
        })
        .collect();
    devices.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    for roms in by_base.values_mut() {
        merge_roms(roms, Vec::new());
    }

    Ok(Catalog { devices, roms: by_base, updated, expired, warnings })
}

#[derive(Clone, Copy)]
pub enum Source { Rss, XiaomiRom }

impl Source {
    pub fn label(self) -> &'static str {
        match self { Self::Rss => "RSS", Self::XiaomiRom => "XiaomiROM" }
    }
}

fn rss(text: &str) -> Option<Vec<Rom>> {
    if !text.contains("<rss") || !text.contains("</rss>") || !text.contains("</channel>") {
        return None;
    }
    let mut rows = parse_rss(text);
    rows.retain(|r| !r.version.is_empty() && net::firmware_url(&r.url).is_some());
    (!rows.is_empty() || !text.contains("<item")).then_some(rows)
}

// Keep the concurrency bound across rapid device switches, including in-flight requests.
static RSS_GATE: Mutex<()> = Mutex::new(());
static ROM_GATE: Mutex<()> = Mutex::new(());

pub fn history(base: &str, source: Source, mode: Mode, cancelled: &(dyn Fn() -> bool + Sync))
    -> Result<cache::Entry<Vec<Rom>>, String>
{
    if cancelled() { return Err("已取消".into()); }
    if !valid_code(base) { return Err("机型代号无效".into()); }
    let dir = cache::dir();
    match source {
        Source::Rss => {
            let _guard = RSS_GATE.lock().unwrap();
            cache::read(&dir.join(format!("rss_{base}.xml")), cache::HISTORY, mode, rss,
                || net::fetch_tracker(&format!("rss/{base}.xml"), cancelled), cancelled)
        }
        Source::XiaomiRom => {
            let _guard = ROM_GATE.lock().unwrap();
            let mut partial = Vec::new();
            let result = cache::read(&dir.join(format!("xiaomirom_{base}.json")), cache::HISTORY, mode,
                |text| serde_json::from_str::<Vec<Rom>>(text).ok().filter(|rows| {
                    !rows.is_empty() && rows.iter().all(|rom| {
                        !rom.version.is_empty() && rom.url.is_empty()
                            && rom.detail.as_deref().is_none_or(|url| url.starts_with("https://xiaomirom.com/download/"))
                    })
                }),
                || {
                    let (rows, failed) = xiaomirom_history(base, cancelled)?;
                    if failed > 0 {
                        partial = rows;
                        return Err(format!("{failed} 个地区加载失败"));
                    }
                    serde_json::to_string(&rows).map_err(|e| e.to_string())
                }, cancelled);
            if partial.is_empty() || cancelled() { return result; }
            // Show successful pages without replacing a previously complete cache.
            match result {
                Ok(mut old) => {
                    merge_roms(&mut old.value, partial);
                    Ok(old)
                }
                Err(e) => Ok(cache::Entry { value: partial, updated: SystemTime::now(),
                    expired: true, warning: Some(e) }),
            }
        }
    }
}

// ---------------------------------------------------------------- xiaomirom.com

const XIAOMIROM_REGIONS: &[(&str, &str)] = &[
    ("russia", "俄罗斯"),
    ("global", "国际"),
    ("europe", "欧洲"),
    ("eea", "欧洲"),
    ("china", "中国"),
    ("india", "印度"),
    ("indonesia", "印尼"),
    ("taiwan", "台湾"),
    ("turkey", "土耳其"),
    ("japan", "日本"),
    ("korea", "韩国"),
    ("singapore", "新加坡"),
    ("malaysia", "马来西亚"),
    ("thailand", "泰国"),
    ("vietnam", "越南"),
    ("philippines", "菲律宾"),
    ("pakistan", "巴基斯坦"),
    ("bangladesh", "孟加拉"),
    ("ukraine", "乌克兰"),
    ("kazakhstan", "哈萨克斯坦"),
    ("egypt", "埃及"),
    ("morocco", "摩洛哥"),
    ("south-africa", "南非"),
    ("latin-america", "拉美"),
    ("brazil", "巴西"),
    ("mexico", "墨西哥"),
    ("uae", "阿联酋"),
    ("saudi-arabia", "沙特"),
    ("israel", "以色列"),
    ("poland", "波兰"),
    ("spain", "西班牙"),
    ("italy", "意大利"),
    ("germany", "德国"),
    ("france", "法国"),
    ("uk", "英国"),
    ("hong-kong", "香港"),
    ("macau", "澳门"),
    ("nepal", "尼泊尔"),
    ("sri-lanka", "斯里兰卡"),
];

fn region_from_url(url: &str) -> String {
    let slug = url.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let core = slug.strip_suffix("-fastboot-recovery-rom").unwrap_or(slug);
    let token = core.rsplit('-').next().unwrap_or("");
    for (key, cn) in XIAOMIROM_REGIONS {
        if *key == token {
            return (*cn).to_string();
        }
    }
    String::new()
}

fn normalize_date(value: &str) -> String {
    let value = value.trim();
    if let Some(head) = value.get(..10) {
        let bytes = head.as_bytes();
        if bytes[4] == b'-' && bytes[7] == b'-' {
            return head.to_string();
        }
    }
    // "Fri, 10 Nov 2026 00:00:00 +0000"
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.len() >= 4 {
        let day = parts[1];
        let month = match parts[2] {
            "Jan" => "01", "Feb" => "02", "Mar" => "03", "Apr" => "04",
            "May" => "05", "Jun" => "06", "Jul" => "07", "Aug" => "08",
            "Sep" => "09", "Oct" => "10", "Nov" => "11", "Dec" => "12",
            _ => "",
        };
        if !month.is_empty() {
            return format!("{}-{}-{:0>2}", parts[3], month, day);
        }
    }
    value.to_string()
}

fn branch_from_version(version: &str) -> String {
    if version.contains(".DEV") {
        "公测版".into()
    } else if version.starts_with('V') || version.starts_with("OS") {
        "稳定版".into()
    } else {
        "开发版".into()
    }
}

fn parse_region_page(html: &str, page_url: &str) -> Vec<Rom> {
    let row_re = regex::Regex::new(
        r"<tr><td align=left>(.*?)</td><td align=left>(.*?)</td><td align=left>(.*?)</td><td align=left>(.*?)</td><td align=right>(.*?)</td><td align=left>(.*?)</td><td align=left>(.*?)</td></tr>",
    )
    .unwrap();
    let link_re = regex::Regex::new(r#"href=(/download/[^ >"]+)"#).unwrap();
    let region = region_from_url(page_url);

    let mut roms = Vec::new();
    for chunk in html.split("<h3 id=").skip(1) {
        let Some(row) = row_re.captures(chunk) else { continue };
        let method_cell = row.get(3).map(|m| m.as_str()).unwrap_or("");
        if !method_cell.contains("Fastboot") && !method_cell.contains("Recovery") {
            continue;
        }
        let version = row.get(4).map(|m| m.as_str().trim()).unwrap_or("").to_string();
        if version.is_empty() {
            continue;
        }
        let method = if method_cell.contains("Fastboot") { "线刷" } else { "卡刷" };
        let detail = link_re
            .captures(chunk)
            .and_then(|c| c.get(1))
            .map(|m| format!("https://xiaomirom.com{}", m.as_str().split('#').next().unwrap_or("")));
        roms.push(Rom {
            version: version.clone(),
            region: region.clone(),
            method: method.to_string(),
            branch: branch_from_version(&version),
            android: row.get(5).map(|m| m.as_str().trim()).unwrap_or("").to_string(),
            size_text: row.get(6).map(|m| m.as_str().trim()).unwrap_or("").to_string(),
            date: row.get(7).map(|m| m.as_str().trim()).unwrap_or("").to_string(),
            url: String::new(),
            md5: String::new(),
            detail,
        });
    }
    roms
}

/// 从 xiaomirom.com 抓取某个代号的全部历史版本（按地区页并发抓取）

fn xiaomirom_history(base: &str, cancelled: &(dyn Fn() -> bool + Sync))
    -> Result<(Vec<Rom>, usize), String>
{
    let hub = format!("https://xiaomirom.com/series/{base}/");
    let html = net::fetch_text(&hub)?;
    let re = regex::Regex::new(r#"href="?(https://xiaomirom\.com/rom/[^"\s>]+)"#).unwrap();
    let device_slug = format!("-{}-", base.to_ascii_lowercase());
    let mut pages: Vec<String> = re
        .captures_iter(&html)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
        .filter(|page| {
            reqwest::Url::parse(page)
                .is_ok_and(|url| url.path().to_ascii_lowercase().contains(&device_slug))
        })
        .collect();
    pages.sort();
    pages.dedup();
    if pages.is_empty() {
        return Err("未找到可识别的地区页面".into());
    }

    let queue = Mutex::new(pages.iter());
    let mut out = Vec::new();
    let mut failed = 0;
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..pages.len().min(3) {
            workers.push(scope.spawn(|| {
                let mut rows = Vec::new();
                let mut errors = 0;
                while !cancelled() {
                    let Some(page) = queue.lock().unwrap().next() else { break };
                    match net::fetch_text(page).map(|html| parse_region_page(&html, page)) {
                        Ok(items) if !items.is_empty() => rows.extend(items),
                        _ => errors += 1,
                    }
                }
                (rows, errors)
            }));
        }
        for worker in workers {
            let (rows, errors) = worker.join().unwrap_or_else(|_| (Vec::new(), 1));
            out.extend(rows);
            failed += errors;
        }
    });
    Ok((out, failed))
}

fn package_suffix(method: &str) -> Option<&'static str> {
    match method {
        "卡刷" => Some(".zip"),
        "线刷" => Some(".tgz"),
        _ => None,
    }
}

pub fn package_url_matches(raw: &str, key: &RomKey) -> bool {
    let Some(url) = net::firmware_url(raw) else { return false };
    let Some(suffix) = package_suffix(&key.method) else { return false };
    let Some(name) = url.path_segments().and_then(|mut parts| parts.next_back()) else {
        return false;
    };
    let Some(stem) = name.strip_suffix(suffix) else { return false };
    url.path_segments()
        .is_some_and(|mut parts| parts.any(|part| part.eq_ignore_ascii_case(&key.version)))
        || stem
            .split('_')
            .any(|part| part.eq_ignore_ascii_case(&key.version))
}

fn matching_downloads(html: &str, key: &RomKey) -> Result<Vec<String>, String> {
    let links = regex::Regex::new(r#"https://[^"'\s<>]+"#).unwrap();
    let mut matches: HashMap<String, Vec<String>> = HashMap::new();
    for found in links.find_iter(html) {
        let raw = unescape_html(found.as_str());
        if package_url_matches(&raw, key) {
            if let Some(url) = net::firmware_url(&raw) {
                matches.entry(url.path().to_string()).or_default().push(raw);
            }
        }
    }
    let mut packages = matches.into_values();
    let Some(mut mirrors) = packages.next() else {
        return Err("历史版本页面没有提供与所选版本和刷机类型匹配的官方直链".into());
    };
    if packages.next().is_some() {
        return Err("历史版本页面提供了多个不同的匹配文件，请核对来源页面".into());
    }
    mirrors.sort_unstable();
    mirrors.dedup();
    Ok(mirrors)
}

pub fn resolve_download(detail: &str, key: &RomKey) -> Result<Vec<String>, String> {
    let html = net::fetch_text(detail).map_err(|err| format!("无法读取历史版本页面：{err}"))?;
    matching_downloads(&html, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_catalog_responses() {
        assert!(devices("<html>unavailable</html>").is_none());
        assert!(latest("- codename: venus\n  link: invalid\n  version: V1").is_none());
        let body = "- codename: venus\n  link: https://cdnorg.d.miui.com/V1/venus.zip\n  version: V1\n  method: Recovery";
        let entries = latest(body).unwrap();
        assert_eq!(entries[0].2.method, "卡刷");
        assert!(!valid_code("../venus"));
    }

    #[test]
    fn distinguishes_empty_rss_from_broken_feed() {
        assert!(rss("<rss><channel></channel></rss>").unwrap().is_empty());
        assert!(rss("<rss><channel><item>broken</item></channel></rss>").is_none());
        let feed = "<rss><channel><item><title>Fastboot</title><link>https://cdnorg.d.miui.com/venus.tgz</link><description>&lt;p&gt;&lt;b&gt;Device:&lt;/b&gt; Mi 11 China&lt;/p&gt;
&lt;p&gt;&lt;b&gt;Version:&lt;/b&gt; V1 | 13.0&lt;/p&gt;</description></item></channel></rss>";
        let rows = rss(feed).unwrap();
        assert_eq!(rows[0].version, "V1");
        assert_eq!(rows[0].region, "中国");
        assert_eq!(rows[0].method, "线刷");
    }


    #[test]
    fn selected_rom_keeps_its_identity_when_history_changes_order() {
        let device_rom = |version: &str, date: &str, url: &str| Rom {
            version: version.into(),
            region: "国行".into(),
            method: "卡刷".into(),
            branch: "稳定版".into(),
            android: String::new(),
            size_text: String::new(),
            date: date.into(),
            url: url.into(),
            md5: String::new(),
            detail: None,
        };
        let selected = device_rom("OS1.0.1.0", "2025-01-01", "existing URL");
        let key = selected.key();
        let mut roms = vec![selected];
        merge_roms(&mut roms, vec![
            device_rom("OS1.0.2.0", "2025-02-01", ""),
            device_rom("OS1.0.1.0", "2025-01-01", ""),
        ]);
        assert_eq!(roms.len(), 2);
        assert!(roms[1].matches(&key));
        assert_eq!(roms[1].url, "existing URL");
    }

    #[test]
    fn history_only_accepts_one_package_with_the_selected_version_and_type() {
        let key = RomKey { version: "OS1.0.1.0".into(), region: "国行".into(), method: "卡刷".into() };
        let archive = "https://bigota.d.miui.com/OS1.0.1.0/miui_demo_OS1.0.1.0.zip";
        let mirror = archive.replace("bigota", "cdnorg");
        let different_version = archive.replace("OS1.0.1.0", "OS1.0.10.0");
        let fastboot = archive.replace(".zip", ".tgz");
        let html = format!("<a href='{archive}'>A</a><a href='{mirror}'>B</a><a href='{different_version}'>C</a><a href='{fastboot}'>D</a>");
        assert_eq!(matching_downloads(&html, &key).unwrap(), vec![archive.to_string(), mirror]);
        assert!(matching_downloads(&fastboot, &key).is_err());
        let another_package = archive.replace("miui_demo", "miui_other");
        assert!(matching_downloads(&format!("{archive} {another_package}"), &key).is_err());
    }
}
