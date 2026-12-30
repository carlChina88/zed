use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{OnceLock, RwLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum Locale {
    En = 0,
    #[default]
    ZhCn = 1,
}

impl Locale {
    pub fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::En,
            1 => Self::ZhCn,
            _ => Self::ZhCn,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhCn => "zh-CN",
        }
    }

    pub fn parse(code: &str) -> Self {
        match code.trim().to_ascii_lowercase().as_str() {
            "en" | "en-us" | "en_us" => Self::En,
            "zh" | "zh-cn" | "zh_cn" | "zh-hans" => Self::ZhCn,
            _ => Self::ZhCn,
        }
    }
}

const EMBEDDED_ZH_CN_JSON: &str = include_str!("../../../assets/locales/zh-CN.json");

static CURRENT_LOCALE: AtomicU8 = AtomicU8::new(Locale::ZhCn as u8);
static ZH_CN_TABLE: OnceLock<RwLock<HashMap<String, &'static str>>> = OnceLock::new();

fn candidate_locale_paths(filename: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(dir) = std::env::var("ZED_LOCALE_DIR") {
        paths.push(PathBuf::from(dir).join(filename));
    }
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            paths.push(exe_dir.join("assets").join("locales").join(filename));
            // Support running from target/debug/zed inside workspace root.
            if let Some(repo_root) = exe_dir.parent().and_then(Path::parent) {
                paths.push(repo_root.join("assets").join("locales").join(filename));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        paths.push(cwd.join("assets").join("locales").join(filename));
    }
    paths
}

fn parse_json_table(raw_json: &str) -> Option<HashMap<String, &'static str>> {
    let parsed: HashMap<String, String> = serde_json::from_str(raw_json).ok()?;
    let mut table = HashMap::with_capacity(parsed.len());
    for (english, translated) in parsed {
        if !english.is_empty() && !translated.is_empty() {
            let leaked: &'static str = Box::leak(translated.into_boxed_str());
            table.insert(english, leaked);
        }
    }
    Some(table)
}

fn load_zh_cn_table() -> HashMap<String, &'static str> {
    for path in candidate_locale_paths("zh-CN.json") {
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Some(table) = parse_json_table(&content) {
                return table;
            }
        }
    }
    parse_json_table(EMBEDDED_ZH_CN_JSON).unwrap_or_default()
}

fn zh_cn_lock() -> &'static RwLock<HashMap<String, &'static str>> {
    ZH_CN_TABLE.get_or_init(|| RwLock::new(load_zh_cn_table()))
}

/// Reloads the external locale JSON file from disk if available.
pub fn reload() {
    let updated = load_zh_cn_table();
    if let Ok(mut guard) = zh_cn_lock().write() {
        *guard = updated;
    }
}

pub fn locale() -> Locale {
    Locale::from_u8(CURRENT_LOCALE.load(Ordering::Relaxed))
}

pub fn set_locale(new_locale: Locale) {
    CURRENT_LOCALE.store(new_locale as u8, Ordering::Relaxed);
}

pub fn is_zh_cn() -> bool {
    locale() == Locale::ZhCn
}

pub fn t(english: &'static str) -> &'static str {
    match locale() {
        Locale::En => english,
        Locale::ZhCn => zh_cn_lock()
            .read()
            .ok()
            .and_then(|table| table.get(english).copied())
            .unwrap_or(english),
    }
}

pub fn translate(english: &str) -> Option<&'static str> {
    match locale() {
        Locale::En => None,
        Locale::ZhCn => zh_cn_lock()
            .read()
            .ok()
            .and_then(|table| table.get(english).copied()),
    }
}

pub fn t_owned(english: &str) -> String {
    match locale() {
        Locale::En => english.to_string(),
        Locale::ZhCn => translate(english)
            .map(|translated| translated.to_string())
            .unwrap_or_else(|| english.to_string()),
    }
}

pub fn tr(english: &'static str, zh_cn: &'static str) -> &'static str {
    match locale() {
        Locale::En => english,
        Locale::ZhCn => zh_cn,
    }
}

pub fn zh_cn_translation(english: &str) -> Option<&'static str> {
    zh_cn_lock()
        .read()
        .ok()
        .and_then(|table| table.get(english).copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_locale_switching_and_fallback() {
        set_locale(Locale::ZhCn);
        assert_eq!(locale(), Locale::ZhCn);
        assert_eq!(t("Settings"), "设置");
        assert_eq!(t("__nonexistent_key__"), "__nonexistent_key__");

        set_locale(Locale::En);
        assert_eq!(locale(), Locale::En);
        assert_eq!(t("Settings"), "Settings");

        set_locale(Locale::ZhCn);
    }

    #[test]
    fn test_embedded_json_parses() {
        let parsed: HashMap<String, String> =
            serde_json::from_str(EMBEDDED_ZH_CN_JSON).expect("zh-CN.json must be valid JSON");
        assert!(parsed.len() >= 100);
        assert_eq!(parsed.get("Settings").map(String::as_str), Some("设置"));
    }
}
