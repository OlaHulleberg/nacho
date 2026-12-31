const MAX_URL_BYTES: usize = 8192;

pub fn sanitize_external_url(raw: &str) -> Option<String> {
    let url = raw.trim();
    if url.is_empty() || url.len() > MAX_URL_BYTES || url.chars().any(char::is_control) {
        return None;
    }
    let (scheme, rest) = url.split_once(':')?;
    if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
        let authority = rest.strip_prefix("//")?.split(['/', '?', '#']).next()?;
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        if host.is_empty() || host.chars().any(char::is_whitespace) {
            return None;
        }
        return Some(url.to_owned());
    }
    if scheme.eq_ignore_ascii_case("mailto") && !rest.trim().is_empty() {
        return Some(url.to_owned());
    }
    None
}

pub fn sanitize_browser_auth_url(raw: &str) -> Option<String> {
    let url = sanitize_external_url(raw)?;
    let (scheme, _) = url.split_once(':')?;
    scheme.eq_ignore_ascii_case("https").then_some(url)
}

#[cfg(target_os = "android")]
pub fn open_url(raw: &str) -> Result<(), String> {
    use gpui_mobile::android::jni as bridge;
    use jni::{JValue, jni_sig, jni_str};

    let url = sanitize_external_url(raw).ok_or_else(|| "Unsupported link URL".to_owned())?;
    let opened = bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        let value = env.new_string(&url).map_err(|e| {
            env.exception_clear();
            e.to_string()
        })?;
        env.call_method(
            &activity,
            jni_str!("openUrl"),
            jni_sig!("(Ljava/lang/String;)Z"),
            &[JValue::Object(&value)],
        )
        .and_then(|res| res.z())
        .map_err(|e| {
            env.exception_clear();
            e.to_string()
        })
    })?;
    if opened {
        Ok(())
    } else {
        Err("No app available to open this link".to_owned())
    }
}
