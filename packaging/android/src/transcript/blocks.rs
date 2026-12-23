#[derive(Debug, PartialEq, Eq)]
pub(super) enum Block {
    Text(String),
    Note(String),
    Code { language: String, text: String },
}

impl Block {
    pub(super) fn code(language: &str, text: &str) -> Self {
        Self::Code {
            language: preview(language, 32, 1),
            text: preview(text, 1024, 10),
        }
    }
}

pub(super) fn preview(text: &str, bytes: usize, lines: usize) -> String {
    let prefix = &text[..text.floor_char_boundary(bytes)];
    let end = prefix
        .match_indices('\n')
        .nth(lines - 1)
        .map_or(prefix.len(), |(ix, _)| ix);
    if text.len() > end && &text[end..] != "\n" {
        format!("{}…", &text[..end])
    } else {
        text[..end].to_owned()
    }
}

pub(super) fn message(text: &str) -> Vec<Block> {
    let text = preview(text, 32_768, 800);
    let mut blocks = Vec::new();
    let mut fence = None;
    let mut start = 0;
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        let offset = end;
        end += line.len();
        let marker = line.trim();
        if let Some((delimiter, language)) = fence {
            if marker != delimiter {
                continue;
            }
            push(&mut blocks, &text[start..offset], Some(language));
            fence = None;
        } else if let Some(delimiter) = ["```", "~~~"].into_iter().find(|s| marker.starts_with(s)) {
            push(&mut blocks, &text[start..offset], None);
            fence = Some((delimiter, marker[delimiter.len()..].trim()));
        } else {
            continue;
        }
        start = end;
    }
    push(
        &mut blocks,
        &text[start..],
        fence.map(|(_, language)| language),
    );
    blocks
}

fn push(blocks: &mut Vec<Block>, body: &str, language: Option<&str>) {
    let body = body.trim_end_matches(['\n', '\r']);
    if body.trim().is_empty() {
        return;
    }
    blocks.push(match language {
        Some(language) => Block::Code {
            language: preview(language, 32, 1),
            text: body.to_owned(),
        },
        None => Block::Text(body.to_owned()),
    });
}
