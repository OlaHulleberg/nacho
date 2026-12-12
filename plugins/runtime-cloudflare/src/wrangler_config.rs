use std::time::{SystemTime, UNIX_EPOCH};

use crate::cf_auth_store::CfCredentials;

const EXPIRY_SAFETY_MARGIN_SECS: i64 = 60;
const ENV_LINE_PREFIX: &str = "NACHO_ENV_";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WranglerConfigLocation {
    pub root: String,
    pub rel_path: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct CfEnv {
    pub api_token: Option<String>,
    pub account_id: Option<String>,
    pub wrangler_config_path: Option<String>,
    pub wrangler_home: Option<String>,
    pub xdg_config_home: Option<String>,
    pub home: Option<String>,
    pub appdata: Option<String>,
    pub userprofile: Option<String>,
}

impl CfEnv {
    pub(crate) fn has_path_hints(&self) -> bool {
        self.wrangler_config_path.is_some()
            || self.wrangler_home.is_some()
            || self.xdg_config_home.is_some()
            || self.home.is_some()
            || self.appdata.is_some()
            || self.userprofile.is_some()
    }

    pub(crate) fn merge(&mut self, fallback: CfEnv) {
        if self.api_token.is_none() {
            self.api_token = fallback.api_token;
        }
        if self.account_id.is_none() {
            self.account_id = fallback.account_id;
        }
        if self.wrangler_config_path.is_none() {
            self.wrangler_config_path = fallback.wrangler_config_path;
        }
        if self.wrangler_home.is_none() {
            self.wrangler_home = fallback.wrangler_home;
        }
        if self.xdg_config_home.is_none() {
            self.xdg_config_home = fallback.xdg_config_home;
        }
        if self.home.is_none() {
            self.home = fallback.home;
        }
        if self.appdata.is_none() {
            self.appdata = fallback.appdata;
        }
        if self.userprofile.is_none() {
            self.userprofile = fallback.userprofile;
        }
    }
}

pub(crate) fn shell_env_probe_command() -> &'static str {
    "printf 'NACHO_ENV_CLOUDFLARE_API_TOKEN=%s\\n\
     NACHO_ENV_CF_API_TOKEN=%s\\n\
     NACHO_ENV_CLOUDFLARE_ACCOUNT_ID=%s\\n\
     NACHO_ENV_NACHO_WRANGLER_CONFIG_PATH=%s\\n\
     NACHO_ENV_WRANGLER_HOME=%s\\n\
     NACHO_ENV_XDG_CONFIG_HOME=%s\\n\
     NACHO_ENV_HOME=%s\\n\
     NACHO_ENV_APPDATA=%s\\n\
     NACHO_ENV_USERPROFILE=%s\\n' \
     \"$CLOUDFLARE_API_TOKEN\" \"$CF_API_TOKEN\" \"$CLOUDFLARE_ACCOUNT_ID\" \
     \"$NACHO_WRANGLER_CONFIG_PATH\" \"$WRANGLER_HOME\" \"$XDG_CONFIG_HOME\" \
     \"$HOME\" \"$APPDATA\" \"$USERPROFILE\""
}

pub(crate) fn parse_shell_env_output(stdout: &str) -> CfEnv {
    let mut env = CfEnv::default();
    let mut cf_api_token = None;
    for raw_line in stdout.lines() {
        let Some(rest) = raw_line.trim().strip_prefix(ENV_LINE_PREFIX) else {
            continue;
        };
        let Some((key, raw_val)) = rest.split_once('=') else {
            continue;
        };
        let Some(val) = non_empty(raw_val) else {
            continue;
        };
        apply_env_kv(&mut env, &mut cf_api_token, key, val);
    }
    if env.api_token.is_none() {
        env.api_token = cf_api_token;
    }
    env
}

fn apply_env_kv(env: &mut CfEnv, cf_api_token: &mut Option<String>, key: &str, val: String) {
    match key {
        "CLOUDFLARE_API_TOKEN" => env.api_token = Some(val),
        "CF_API_TOKEN" => *cf_api_token = Some(val),
        "CLOUDFLARE_ACCOUNT_ID" => env.account_id = Some(val),
        "NACHO_WRANGLER_CONFIG_PATH" => env.wrangler_config_path = Some(val),
        "WRANGLER_HOME" => env.wrangler_home = Some(val),
        "XDG_CONFIG_HOME" => env.xdg_config_home = Some(val),
        "HOME" => env.home = Some(val),
        "APPDATA" => env.appdata = Some(val),
        "USERPROFILE" => env.userprofile = Some(val),
        _ => {}
    }
}

pub(crate) fn wrangler_config_candidates(env: &CfEnv) -> Vec<WranglerConfigLocation> {
    let mut out = Vec::new();
    if let Some(custom) = env.wrangler_config_path.as_deref()
        && let Some(loc) = split_parent_and_name(custom)
    {
        push_unique(&mut out, loc);
    }
    if let Some(root) = env.wrangler_home.as_deref().and_then(normalize_root) {
        push_unique(&mut out, loc(&root, "config/default.toml"));
        push_unique(&mut out, loc(&root, ".wrangler/config/default.toml"));
    }
    if let Some(root) = env.xdg_config_home.as_deref().and_then(normalize_root) {
        push_unique(&mut out, loc(&root, ".wrangler/config/default.toml"));
    }
    if let Some(root) = env.home.as_deref().and_then(normalize_root) {
        push_unique(&mut out, loc(&root, ".config/.wrangler/config/default.toml"));
        push_unique(
            &mut out,
            loc(&root, "Library/Preferences/.wrangler/config/default.toml"),
        );
    }
    if let Some(root) = env.appdata.as_deref().and_then(normalize_root) {
        push_unique(
            &mut out,
            loc(&root, "xdg.config/.wrangler/config/default.toml"),
        );
        push_unique(&mut out, loc(&root, ".wrangler/config/default.toml"));
    }
    if let Some(root) = env.userprofile.as_deref().and_then(normalize_root) {
        push_unique(&mut out, loc(&root, ".config/.wrangler/config/default.toml"));
    }
    out
}

fn loc(root: &str, rel_path: &str) -> WranglerConfigLocation {
    WranglerConfigLocation {
        root: root.to_owned(),
        rel_path: rel_path.to_owned(),
    }
}

fn push_unique(list: &mut Vec<WranglerConfigLocation>, item: WranglerConfigLocation) {
    if !list.contains(&item) {
        list.push(item);
    }
}

pub(crate) fn split_parent_and_name(raw: &str) -> Option<WranglerConfigLocation> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let sep_idx = trimmed.rfind(['/', '\\']);
    match sep_idx {
        Some(0) => {
            let file = &trimmed[1..];
            (!file.is_empty()).then(|| WranglerConfigLocation {
                root: trimmed[..1].to_owned(),
                rel_path: file.to_owned(),
            })
        }
        Some(idx) => {
            let file = &trimmed[idx + 1..];
            if file.is_empty() {
                return None;
            }
            let prefix = &trimmed[..idx];
            let root = if prefix.len() == 2 && prefix.as_bytes()[1] == b':' {
                format!("{prefix}{}", &trimmed[idx..=idx])
            } else {
                prefix.to_owned()
            };
            Some(WranglerConfigLocation {
                root,
                rel_path: file.to_owned(),
            })
        }
        None => Some(WranglerConfigLocation {
            root: ".".to_owned(),
            rel_path: trimmed.to_owned(),
        }),
    }
}

fn normalize_root(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed.trim_end_matches(['/', '\\']);
    if stripped.is_empty() {
        return Some(trimmed[..1].to_owned());
    }
    if stripped.len() == 2 && stripped.as_bytes()[1] == b':' {
        return Some(format!("{stripped}\\"));
    }
    Some(stripped.to_owned())
}

fn non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(crate) fn parse_wrangler_toml(
    content: &str,
    account_id: Option<String>,
) -> Option<CfCredentials> {
    let token = extract_toml_string(content, "oauth_token")?;
    let refresh_token = extract_toml_string(content, "refresh_token");
    let expiration_time = extract_toml_string(content, "expiration_time");
    Some(CfCredentials {
        token,
        refresh_token,
        expiration_time,
        account_id,
        config_location: None,
    })
}

pub(crate) fn extract_toml_string(content: &str, key: &str) -> Option<String> {
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((lhs, rhs)) = line.split_once('=') else {
            continue;
        };
        if lhs.trim() != key {
            continue;
        }
        if let Some(value) = extract_toml_rhs(rhs.trim()) {
            return Some(value);
        }
    }
    None
}

fn extract_toml_rhs(val: &str) -> Option<String> {
    let inner = if let Some(rest) = val.strip_prefix('"') {
        rest.split_once('"').map(|(v, _)| v).unwrap_or(rest)
    } else if let Some(rest) = val.strip_prefix('\'') {
        rest.split_once('\'').map(|(v, _)| v).unwrap_or(rest)
    } else {
        val.split('#').next().unwrap_or(val)
    };
    non_empty(inner)
}

pub(crate) fn update_wrangler_toml(existing: &str, creds: &CfCredentials) -> String {
    let mut lines: Vec<String> = existing
        .lines()
        .map(|line| replace_toml_line(line, creds))
        .collect();
    if !has_toml_key(&lines, "oauth_token") {
        lines.push(format!("oauth_token = \"{}\"", creds.token));
    }
    if let Some(rt) = creds.refresh_token.as_deref()
        && !has_toml_key(&lines, "refresh_token")
    {
        lines.push(format!("refresh_token = \"{rt}\""));
    }
    if let Some(exp) = creds.expiration_time.as_deref()
        && !has_toml_key(&lines, "expiration_time")
    {
        lines.push(format!("expiration_time = \"{exp}\""));
    }
    format!("{}\n", lines.join("\n"))
}

fn has_toml_key(lines: &[String], key: &str) -> bool {
    lines.iter().any(|line| {
        line.trim()
            .split_once('=')
            .is_some_and(|(lhs, _)| lhs.trim() == key)
    })
}

fn replace_toml_line(line: &str, creds: &CfCredentials) -> String {
    let trimmed = line.trim();
    let Some((lhs, _)) = trimmed.split_once('=') else {
        return line.to_owned();
    };
    match lhs.trim() {
        "oauth_token" => format!("oauth_token = \"{}\"", creds.token),
        "refresh_token" => creds
            .refresh_token
            .as_deref()
            .map_or_else(|| line.to_owned(), |rt| format!("refresh_token = \"{rt}\"")),
        "expiration_time" => creds
            .expiration_time
            .as_deref()
            .map_or_else(|| line.to_owned(), |exp| format!("expiration_time = \"{exp}\"")),
        _ => line.to_owned(),
    }
}

pub(crate) fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub(crate) fn is_expiration_time_expired(expiration_time: Option<&str>, now_secs: i64) -> bool {
    let Some(raw) = expiration_time else {
        return false;
    };
    let Some(exp_secs) = parse_iso8601_utc_secs(raw) else {
        return false;
    };
    exp_secs <= now_secs + EXPIRY_SAFETY_MARGIN_SECS
}

pub(crate) fn parse_iso8601_utc_secs(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.len() < 19 || !trimmed.is_ascii() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = trimmed[0..4].parse().ok()?;
    let month: u32 = trimmed[5..7].parse().ok()?;
    let day: u32 = trimmed[8..10].parse().ok()?;
    let hour: i64 = trimmed[11..13].parse().ok()?;
    let minute: i64 = trimmed[14..16].parse().ok()?;
    let second: i64 = trimmed[17..19].parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let offset_secs = parse_tz_suffix(&trimmed[19..])?;
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second - offset_secs)
}

fn parse_tz_suffix(tail: &str) -> Option<i64> {
    let after_frac = if let Some(rest) = tail.strip_prefix('.') {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        &rest[digits..]
    } else {
        tail
    };
    if after_frac.is_empty() || after_frac.eq_ignore_ascii_case("z") {
        return Some(0);
    }
    let sign = match after_frac.as_bytes().first()? {
        b'+' => 1_i64,
        b'-' => -1_i64,
        _ => return None,
    };
    let rest = &after_frac[1..];
    let (h_str, m_str) = match rest.len() {
        5 if rest.as_bytes()[2] == b':' => (&rest[0..2], &rest[3..5]),
        4 => (&rest[0..2], &rest[2..4]),
        _ => return None,
    };
    let h: i64 = h_str.parse().ok()?;
    let m: i64 = m_str.parse().ok()?;
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
        return None;
    }
    Some(sign * (h * 3_600 + m * 60))
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

pub(crate) fn format_iso8601_utc(epoch_secs: u64) -> String {
    let days = (epoch_secs / 86_400) as i64;
    let rem = epoch_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.000Z")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = y + i64::from(month <= 2);
    (year, month, day)
}
