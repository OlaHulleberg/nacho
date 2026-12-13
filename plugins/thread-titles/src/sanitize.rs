use serde_json::Value;

pub(crate) fn clean(raw: &str) -> Option<String> {
    let stripped = without_reasoning(raw)?;
    let text = stripped.trim();
    let body = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .unwrap_or(text)
        .trim_end_matches("```")
        .trim();
    let content = if body.starts_with('{') {
        let object: Value = serde_json::Deserializer::from_str(body)
            .into_iter()
            .next()?
            .ok()?;
        without_reasoning(object.get("title")?.as_str()?)?
    } else {
        body.to_owned()
    };
    let first = content.lines().map(str::trim).find(|s| !s.is_empty())?;
    let title = strip_prefixes(first);
    if title.contains(['{', '}', '<', '>']) || title.starts_with('[') {
        return None;
    }
    bounded(title)
}

fn bounded(title: &str) -> Option<String> {
    let mut result = String::new();
    for word in title.split_whitespace().take(8) {
        let space = usize::from(!result.is_empty());
        if result.chars().count() + space + word.chars().count() >= 40 {
            break;
        }
        if space > 0 {
            result.push(' ');
        }
        result.push_str(word);
    }
    let result = result.trim_end_matches(decoration);
    let usable = result.chars().any(char::is_alphabetic)
        && result.chars().filter(|c| c.is_alphanumeric()).count() >= 3
        && !result.chars().any(char::is_control);
    let filler = matches!(
        result.to_ascii_lowercase().as_str(),
        "title"
            | "thread"
            | "untitled"
            | "null"
            | "none"
            | "n/a"
            | "sure"
            | "ok"
            | "here you go"
            | "new thread"
            | "thread title"
            | "no title"
            | "here's a title"
            | "here is a title"
            | "suggested title"
            | "i can't help with that"
    );
    (usable && !filler).then(|| result.to_owned())
}

fn without_reasoning(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let mut output = String::new();
    let mut pos = 0;
    while let Some(offset) = lower[pos..].find('<') {
        let start = pos + offset;
        output.push_str(&raw[pos..start]);
        let end = lower[start..].find('>')? + start;
        let tag = lower[start + 1..end].split_whitespace().next()?;
        if matches!(tag, "think" | "thinking" | "reasoning" | "analysis") {
            let close = format!("</{tag}>");
            pos = end + lower[end..].find(&close)? + close.len();
        } else {
            output.push_str(&raw[start..=end]);
            pos = end + 1;
        }
    }
    output.push_str(&raw[pos..]);
    Some(output)
}

fn decoration(c: char) -> bool {
    c.is_whitespace() || "\"'“”‘’`*_~:;,.!?…。！？—–-•".contains(c)
}

fn strip_prefixes(mut text: &str) -> &str {
    const PREFIXES: &[&str] = &[
        "here is a title:",
        "here's a title:",
        "here's the title:",
        "here is the title:",
        "here is a suggested title:",
        "here's a suggested title:",
        "here's a concise title:",
        "here is a concise title:",
        "here's a thread title:",
        "here is a thread title:",
        "suggested title:",
        "thread title:",
        "title:",
        "thread:",
        "sure,",
        "sure!",
        "1.",
        "1)",
    ];
    loop {
        text = text
            .trim_start_matches(|c| decoration(c) || c == '#' || c == '>')
            .trim_end_matches(decoration);
        let lower = text.to_ascii_lowercase();
        let Some(prefix) = PREFIXES.iter().find(|p| lower.starts_with(**p)) else {
            return text;
        };
        text = &text[prefix.len()..];
    }
}
