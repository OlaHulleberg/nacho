use serde::Serialize;

pub fn truncate(text: &mut String, limit: usize) -> usize {
    if limit == 0 || text.len() <= limit {
        return 0;
    }
    let total = text.chars().count();
    if total <= limit {
        return 0;
    }
    let omitted = total - limit;
    let head = limit.div_ceil(2);
    let start = text.char_indices().nth(head).map_or(text.len(), |(i, _)| i);
    let end = text
        .char_indices()
        .rev()
        .nth(limit / 2)
        .map_or(0, |(i, c)| i + c.len_utf8());
    let marker = format!(
        "\n… [truncated {omitted} of {total} chars; pass full=true or max_chars={total}] …\n"
    );
    text.replace_range(start..end, &marker);
    omitted
}

pub struct ArrayBudget {
    pub bytes: usize,
    pub limit: Option<usize>,
}

impl ArrayBudget {
    pub fn new(limit: usize) -> Self {
        Self {
            bytes: 2,
            limit: (limit > 0).then_some(limit),
        }
    }

    pub fn include(&mut self, item: &impl Serialize, required: bool) -> bool {
        let Ok(encoded) = serde_json::to_vec(item) else {
            return false;
        };
        let next = self.bytes + encoded.len() + usize::from(self.bytes > 2);
        if !required && self.limit.is_some_and(|limit| next > limit) {
            return false;
        }
        self.bytes = next;
        true
    }
}
