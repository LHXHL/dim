const MAX_TARGET: usize = 2048;

fn sanitize(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

pub fn hyperlink(target: &str, text: &str) -> String {
    let target = sanitize(target);
    let text = sanitize(text);
    if target.is_empty() || target.len() > MAX_TARGET {
        return text;
    }
    format!("\x1b]8;;{target}\x1b\\{text}\x1b]8;;\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_cannot_end_the_sequence() {
        let out = hyperlink("https://a\x07\x1b]0;pwned\x07.example", "go\x1b[31m");
        assert!(!out.contains('\x07'));
        assert_eq!(out.matches('\x1b').count(), 4, "only the two OSC 8 frames");
        assert!(out.contains("go[31m"));
    }

    #[test]
    fn empty_or_oversized_target_degrades_to_text() {
        assert_eq!(hyperlink("", "plain"), "plain");
        assert_eq!(hyperlink(&"a".repeat(MAX_TARGET + 1), "plain"), "plain");
    }
}
