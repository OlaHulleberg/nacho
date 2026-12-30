pub(crate) fn parse_mentions(body: &str) -> Vec<String> {
    let mut mentions = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let boundary = i == 0 || !is_mention_char(bytes[i - 1]);
        if bytes[i] == b'@' && boundary {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && is_mention_char(bytes[end]) {
                end += 1;
            }
            if end > start {
                let token = body[start..end].to_lowercase();
                if !mentions.contains(&token) {
                    mentions.push(token);
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    mentions
}

pub fn mention_targets_member(mention: &str, member_name: &str) -> bool {
    if mention == "all" || mention == member_name {
        return true;
    }
    member_name
        .strip_prefix(mention)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

fn is_mention_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}
