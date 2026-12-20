//! Extract executable Python from Markdown fenced code blocks.

/// Return Python source from Markdown fenced code blocks.
///
/// Text without a fenced block is returned unchanged. Fenced blocks tagged
/// `python`, `py`, `python3`, `py3`, or with no language tag are concatenated
/// in order; blocks tagged with another language are skipped. If no Python
/// block is present, the original source is returned unchanged.
pub fn extract_python_code(source: &str) -> String {
    let mut blocks = Vec::new();
    let mut open: Option<OpenFence> = None;
    let mut content = String::new();

    for line in source.split_inclusive('\n') {
        let trimmed_end = line.trim_end_matches(['\r', '\n']);
        let trimmed = trimmed_end.trim_start();
        if let Some(fence) = &open {
            if fence.is_close(trimmed) {
                if fence.take_language() {
                    blocks.push(std::mem::take(&mut content));
                }
                content.clear();
                open = None;
                continue;
            }
            content.push_str(trimmed_end);
            content.push('\n');
            continue;
        }
        if let Some(fence) = OpenFence::parse(trimmed) {
            open = Some(fence);
        }
    }

    if let Some(fence) = open {
        if fence.take_language() {
            blocks.push(content);
        }
    }

    if blocks.is_empty() {
        return source.to_owned();
    }

    let mut joined = String::new();
    for block in blocks {
        let block = block.trim_matches('\r');
        let block = block.trim_matches('\n');
        if block.is_empty() {
            continue;
        }
        if !joined.is_empty() && !joined.ends_with('\n') {
            joined.push('\n');
        }
        joined.push_str(block);
    }
    if joined.trim().is_empty() {
        return source.to_owned();
    }
    joined
}

struct OpenFence {
    marker: char,
    count: usize,
    python: bool,
}

impl OpenFence {
    fn parse(line: &str) -> Option<Self> {
        let marker = line.chars().next()?;
        if marker != '`' && marker != '~' {
            return None;
        }
        let count = line.chars().take_while(|&ch| ch == marker).count();
        if count < 3 {
            return None;
        }
        let info = line[count..].trim();
        // Backtick info strings cannot contain another backtick.
        if marker == '`' && info.contains('`') {
            return None;
        }
        let language = info
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(['{', '}', '.'])
            .to_ascii_lowercase();
        let python = matches!(
            language.as_str(),
            "" | "python" | "py" | "python2" | "python3" | "py3"
        );
        Some(Self {
            marker,
            count,
            python,
        })
    }

    fn is_close(&self, line: &str) -> bool {
        let count = line.chars().take_while(|&ch| ch == self.marker).count();
        count >= self.count && line[count..].trim().is_empty()
    }

    fn take_language(&self) -> bool {
        self.python
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_plain_code_unchanged() {
        let source = "value = 1\nprint(value)";
        assert_eq!(extract_python_code(source), source);
    }

    #[test]
    fn extracts_python_fenced_block_and_drops_prose() {
        let source = "Here is the cell:\n\n```python\nvalue = 41\nfinish(value + 1)\n```\n\nDone.";
        assert_eq!(extract_python_code(source), "value = 41\nfinish(value + 1)");
    }

    #[test]
    fn accepts_aliases_untagged_blocks_and_case_insensitive_tags() {
        for source in [
            "```py\nx = 1\n```",
            "```Python3\nx = 1\n```",
            "```\nx = 1\n```",
            "~~~python\nx = 1\n~~~",
        ] {
            assert_eq!(extract_python_code(source), "x = 1");
        }
    }

    #[test]
    fn concatenates_multiple_python_blocks_in_order() {
        let source = "```python\na = 1\n```\ntext\n```py\nb = 2\n```";
        assert_eq!(extract_python_code(source), "a = 1\nb = 2");
    }

    #[test]
    fn skips_blocks_in_other_languages() {
        let source = "```json\n{\"a\": 1}\n```";
        assert_eq!(extract_python_code(source), source);
        let mixed = "```bash\nls\n```\n```python\nprint(1)\n```";
        assert_eq!(extract_python_code(mixed), "print(1)");
    }

    #[test]
    fn keeps_internal_indentation_and_handles_unterminated_fence() {
        let indented = "```python\ndef f():\n    return 1\n```";
        assert_eq!(extract_python_code(indented), "def f():\n    return 1");
        let open = "```python\nfinish(7)";
        assert_eq!(extract_python_code(open), "finish(7)");
    }
}
