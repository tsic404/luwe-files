use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use luwe_sdk_controls::SwitchStateLabels;
use luwe_sdk_locale::{DateStyle, Instant, LocaleContext, TimeStyle};

use crate::entry::format_local_datetime;

static CONTEXT: OnceLock<Option<LocaleContext>> = OnceLock::new();

fn system_time_zone() -> String {
    if let Ok(zone) = std::env::var("TZ") {
        let trimmed = zone.trim_start_matches(':');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(target) = std::fs::read_link("/etc/localtime") {
        let text = target.to_string_lossy();
        if let Some((_, zone)) = text.split_once("zoneinfo/") {
            return zone.to_string();
        }
    }
    "UTC".to_string()
}

fn language_preferences() -> Vec<String> {
    let raw = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LC_TIME"))
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_else(|_| "zh_CN".to_string());
    let trimmed = raw.split('.').next().unwrap_or("zh_CN");
    let tag = if trimmed.is_empty() || trimmed == "C" || trimmed == "POSIX" {
        "zh-CN".to_string()
    } else {
        trimmed.replace('_', "-")
    };
    vec![tag]
}

fn primary_language_tag() -> String {
    language_preferences()
        .into_iter()
        .next()
        .unwrap_or_else(|| "zh-CN".to_string())
}

fn switch_labels_for_language(tag: &str) -> Option<SwitchStateLabels> {
    let language = tag.split(['-', '_']).next().unwrap_or(tag).to_lowercase();
    match language.as_str() {
        "zh" => Some(SwitchStateLabels {
            on: "开".to_string(),
            off: "关".to_string(),
        }),
        _ => None,
    }
}

/// State labels for shared switches: Simplified Chinese gets 开/关; English
/// and other languages fall back to the SDK's On/Off until a catalog exists.
pub fn switch_state_labels() -> Option<SwitchStateLabels> {
    switch_labels_for_language(&primary_language_tag())
}

fn context() -> Option<&'static LocaleContext> {
    CONTEXT
        .get_or_init(|| {
            let languages = language_preferences();
            let first = languages.first()?;
            let region = first.split('-').nth(1).unwrap_or("CN");
            let time_zone = system_time_zone();
            LocaleContext::create(
                &[first.as_str()],
                region,
                &time_zone,
                "h23",
                "49.0.0",
                "2025b",
            )
            .ok()
        })
        .as_ref()
}

fn utc_rfc3339(time: SystemTime) -> Option<String> {
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let raw = secs as libc::time_t;
    // SAFETY: gmtime_r writes into the caller-owned tm buffer.
    let ok = unsafe { !libc::gmtime_r(&raw, &mut tm).is_null() };
    if !ok {
        return None;
    }
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    ))
}

/// Formats a timestamp with the SDK locale data when the runtime data root is
/// installed, otherwise keeps the session's libc local-time format.
pub fn format_modified_time(time: SystemTime) -> String {
    if let Some(ctx) = context() {
        if let Some(raw) = utc_rfc3339(time) {
            if let Ok(instant) = Instant::parse(&raw) {
                if let Ok(formatted) =
                    ctx.format_date_time(&instant, DateStyle::Short, TimeStyle::Short)
                {
                    return formatted.text;
                }
            }
        }
    }
    format_local_datetime(time)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn formats_modified_time_without_runtime_data() {
        let time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let formatted = format_modified_time(time);
        assert!(!formatted.is_empty());
        assert_ne!(formatted, "—");
    }

    #[test]
    fn switch_labels_use_chinese_only_for_chinese_language_tags() {
        let chinese = switch_labels_for_language("zh-CN").expect("Chinese labels");
        assert_eq!(chinese.on, "开");
        assert_eq!(chinese.off, "关");
        assert_eq!(
            switch_labels_for_language("zh_CN").map(|labels| (labels.on, labels.off)),
            Some(("开".to_string(), "关".to_string()))
        );
        assert!(switch_labels_for_language("en-US").is_none());
        assert!(switch_labels_for_language("de-DE").is_none());
    }
}
