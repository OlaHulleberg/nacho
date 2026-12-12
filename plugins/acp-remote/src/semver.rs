use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PreIdent {
    Numeric(u64),
    Alpha(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreIdent>,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| compare_prerelease(&self.pre, &other.pre))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(left: &[PreIdent], right: &[PreIdent]) -> Ordering {
    match (left.is_empty(), right.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => left.cmp(right),
    }
}

pub(crate) fn extract_semver(text: &str) -> Option<String> {
    for raw in text.split_whitespace() {
        for part in raw.split(['/', '=', ':']) {
            if let Some(normalized) = normalize_semver_token(part) {
                return Some(normalized);
            }
        }
    }
    None
}

pub(crate) fn parse_semver(raw: &str) -> Option<SemVer> {
    let normalized = normalize_semver_token(raw)?;
    let (nums, pre_str) = match normalized.split_once('-') {
        Some((n, p)) => (n, Some(p)),
        None => (normalized.as_str(), None),
    };
    let mut parts = nums.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let pre = pre_str
        .map(|p| {
            p.split('.')
                .map(|seg| match seg.parse::<u64>() {
                    Ok(num) => PreIdent::Numeric(num),
                    Err(_) => PreIdent::Alpha(seg.to_owned()),
                })
                .collect()
        })
        .unwrap_or_default();
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

pub(crate) fn is_newer(installed: &str, latest: &str) -> bool {
    match (parse_semver(installed), parse_semver(latest)) {
        (Some(inst), Some(lat)) => lat > inst,
        _ => false,
    }
}

fn normalize_semver_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-');
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .filter(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
        .unwrap_or(trimmed);
    let core = without_v.split('+').next().unwrap_or(without_v);
    let (nums, pre) = match core.split_once('-') {
        Some((n, p)) if !p.is_empty() => (n, Some(p)),
        Some(_) => return None,
        None => (core, None),
    };
    let mut parts = nums.split('.');
    let major = parts.next().filter(|s| is_digits(s))?;
    let minor = parts.next().filter(|s| is_digits(s))?;
    let patch = parts.next().filter(|s| is_digits(s))?;
    if parts.next().is_some() {
        return None;
    }
    if let Some(pre_str) = pre {
        if !is_valid_prerelease(pre_str) {
            return None;
        }
        return Some(format!("{major}.{minor}.{patch}-{pre_str}"));
    }
    Some(format!("{major}.{minor}.{patch}"))
}

fn is_digits(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_prerelease(pre: &str) -> bool {
    pre.split('.').all(|seg| {
        !seg.is_empty()
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}
