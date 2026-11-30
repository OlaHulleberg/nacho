use nacho_contracts::llm::ChatMessage;

pub(crate) fn replace_with_notes(messages: &mut [ChatMessage]) {
    for message in messages {
        if message.images.is_empty() {
            continue;
        }
        let note = format!(
            "[{} image(s) omitted: the current model does not support images]",
            message.images.len()
        );
        message.images.clear();
        if !message.content.is_empty() {
            message.content.push('\n');
        }
        message.content.push_str(&note);
    }
}

#[cfg(test)]
mod tests {
    use nacho_contracts::llm::ImageAttachment;

    use super::*;

    fn image() -> ImageAttachment {
        ImageAttachment {
            id: "i1".to_owned(),
            name: "a.png".to_owned(),
            mime_type: "image/png".to_owned(),
            size_bytes: 1,
            data_base64: "AA==".to_owned(),
        }
    }

    fn message(content: &str, images: Vec<ImageAttachment>) -> ChatMessage {
        ChatMessage {
            role: "user".to_owned(),
            content: content.to_owned(),
            images,
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    #[test]
    fn images_are_replaced_by_a_note_and_other_messages_are_untouched() {
        let mut messages = vec![
            message("look", vec![image(), image()]),
            message("", vec![image()]),
            message("plain", Vec::new()),
        ];
        replace_with_notes(&mut messages);
        assert!(messages.iter().all(|m| m.images.is_empty()));
        assert_eq!(
            messages[0].content,
            "look\n[2 image(s) omitted: the current model does not support images]"
        );
        assert_eq!(
            messages[1].content,
            "[1 image(s) omitted: the current model does not support images]"
        );
        assert_eq!(messages[2].content, "plain");
    }
}
