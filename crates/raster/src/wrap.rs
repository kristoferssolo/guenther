/// Break `text` into lines of at most `columns` characters, at spaces where
/// possible; `\n` starts a new line.
pub fn wrap_text(text: &str, columns: usize) -> Vec<String> {
    if columns == 0 {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        if paragraph.trim().is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_columns = 0_usize;
        for word in paragraph.split_whitespace() {
            let word_columns = word.chars().count();
            let required = word_columns.saturating_add(usize::from(!current.is_empty()));
            if current_columns.saturating_add(required) <= columns {
                if !current.is_empty() {
                    current.push(' ');
                }
                current.push_str(word);
                current_columns = current_columns.saturating_add(required);
                continue;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            let mut remaining = word;
            let mut remaining_columns = word_columns;
            while remaining_columns > columns {
                let split = remaining
                    .char_indices()
                    .nth(columns)
                    .map_or(remaining.len(), |(index, _)| index);
                let (line, rest) = remaining.split_at(split);
                lines.push(line.to_owned());
                remaining = rest;
                remaining_columns = remaining_columns.saturating_sub(columns);
            }
            current.push_str(remaining);
            current_columns = remaining_columns;
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_words_and_unbroken_text() {
        assert_eq!(wrap_text("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap_text("abcdefgh", 3), ["abc", "def", "gh"]);
    }
}
