use crate::python_str::{decimal_value, is_word};

const WHITESPACE: [char; 6] = ['\t', '\n', '\u{b}', '\u{c}', '\r', ' '];
const TABSIZE: usize = 8;

// CPython 3.13, Lib/textwrap.py: whitespace = r'[%s]' % re.escape(_whitespace)
fn is_whitespace(c: char) -> bool {
    WHITESPACE.contains(&c)
}

// CPython 3.13, Lib/textwrap.py: letter = r'[^\d\W]'
fn is_letter(c: char) -> bool {
    is_word(c) && decimal_value(c).is_none()
}

// CPython 3.13, Lib/textwrap.py: word_punct = r'[\w!"\'&.,?]'
fn is_word_punct(c: char) -> bool {
    is_word(c) || "!\"'&.,?".contains(c)
}

// CPython 3.13, Objects/unicodeobject.c: static PyObject *unicode_expandtabs_impl(PyObject *self, int tabsize)
fn expandtabs(text: &str) -> String {
    let mut out = String::new();
    let mut column = 0;
    for c in text.chars() {
        match c {
            '\t' => {
                let incr = TABSIZE - column % TABSIZE;
                out.extend(std::iter::repeat_n(' ', incr));
                column += incr;
            }
            '\n' | '\r' => {
                out.push(c);
                column = 0;
            }
            _ => {
                out.push(c);
                column += 1;
            }
        }
    }
    out
}

// CPython 3.13, Lib/textwrap.py: def _munge_whitespace(self, text)
fn munge_whitespace(text: &str) -> String {
    expandtabs(text)
        .chars()
        .map(|c| if is_whitespace(c) { ' ' } else { c })
        .collect()
}

// CPython 3.13, Lib/textwrap.py: (?<=%(wp)s) -{2,} (?=\w)
fn em_dash_end(text: &[char], start: usize) -> Option<usize> {
    if start == 0 || !is_word_punct(text[start - 1]) {
        return None;
    }
    let end = start + text[start..].iter().take_while(|c| **c == '-').count();
    (end - start >= 2 && text.get(end).is_some_and(|c| is_word(*c))).then_some(end)
}

// CPython 3.13, Lib/textwrap.py: -(?: (?<=%(lt)s{2}-) | (?<=%(lt)s-%(lt)s-)) (?= %(lt)s -? %(lt)s)
fn hyphen_breaks(text: &[char], at: usize) -> bool {
    let letter = |index: Option<usize>| {
        index
            .and_then(|i| text.get(i))
            .is_some_and(|c| is_letter(*c))
    };
    let dash = |index: Option<usize>| index.and_then(|i| text.get(i)) == Some(&'-');
    if text[at] != '-' {
        return false;
    }
    let behind = (letter(at.checked_sub(2)) && letter(at.checked_sub(1)))
        || (letter(at.checked_sub(3)) && dash(at.checked_sub(2)) && letter(at.checked_sub(1)));
    let ahead = letter(Some(at + 1))
        && (letter(Some(at + 2)) || (dash(Some(at + 2)) && letter(Some(at + 3))));
    behind && ahead
}

// CPython 3.13, Lib/textwrap.py: def _split(self, text)
fn split(text: &str) -> Vec<String> {
    let text: Vec<char> = text.chars().collect();
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let end = if is_whitespace(text[start]) {
            start
                + text[start..]
                    .iter()
                    .take_while(|c| is_whitespace(**c))
                    .count()
        } else if let Some(end) = em_dash_end(&text, start) {
            end
        } else {
            let mut end = start + 1;
            loop {
                if end < text.len() && hyphen_breaks(&text, end) {
                    break end + 1;
                }
                if end == text.len() || is_whitespace(text[end]) {
                    break end;
                }
                if is_word_punct(text[end - 1]) && em_dash_end(&text, end).is_some() {
                    break end;
                }
                end += 1;
            }
        };
        chunks.push(text[start..end].iter().collect());
        start = end;
    }
    chunks
}

// CPython 3.13, Lib/textwrap.py: def _handle_long_word(self, reversed_chunks, cur_line, cur_len, width)
fn handle_long_word(
    reversed_chunks: &mut [String],
    cur_line: &mut Vec<String>,
    cur_len: usize,
    width: i128,
) {
    let space_left = if width < 1 {
        1
    } else {
        usize::try_from(width).expect("width") - cur_len
    };
    if space_left == 0 {
        return;
    }
    let chunk: Vec<char> = reversed_chunks.last().expect("chunk").chars().collect();
    let mut end = space_left;
    if chunk.len() > space_left {
        if let Some(hyphen) = chunk[..space_left].iter().rposition(|c| *c == '-') {
            if hyphen > 0 && chunk[..hyphen].iter().any(|c| *c != '-') {
                end = hyphen + 1;
            }
        }
    }
    let end = end.min(chunk.len());
    cur_line.push(chunk[..end].iter().collect());
    *reversed_chunks.last_mut().expect("chunk") = chunk[end..].iter().collect();
}

// CPython 3.13, Lib/textwrap.py: def _wrap_chunks(self, chunks)
fn wrap_chunks(
    mut chunks: Vec<String>,
    width: i128,
    initial_indent: &str,
    subsequent_indent: &str,
) -> Vec<String> {
    assert!(width > 0, "invalid width {width} (must be > 0)");
    let length = |text: &str| text.chars().count();
    let mut lines: Vec<String> = Vec::new();
    chunks.reverse();
    while !chunks.is_empty() {
        let mut cur_line: Vec<String> = Vec::new();
        let mut cur_len = 0;
        let indent = if lines.is_empty() {
            initial_indent
        } else {
            subsequent_indent
        };
        let width = width - length(indent) as i128;
        if chunks
            .last()
            .is_some_and(|s| crate::python_str::strip(s).is_empty())
            && !lines.is_empty()
        {
            chunks.pop();
        }
        while let Some(chunk) = chunks.last() {
            let size = length(chunk);
            if (cur_len + size) as i128 <= width {
                cur_line.push(chunks.pop().expect("chunk"));
                cur_len += size;
            } else {
                break;
            }
        }
        if chunks
            .last()
            .is_some_and(|chunk| length(chunk) as i128 > width)
        {
            handle_long_word(&mut chunks, &mut cur_line, cur_len, width);
        }
        if cur_line
            .last()
            .is_some_and(|chunk| crate::python_str::strip(chunk).is_empty())
        {
            cur_line.pop();
        }
        if !cur_line.is_empty() {
            lines.push(format!("{indent}{}", cur_line.concat()));
        }
    }
    lines
}

// CPython 3.13, Lib/textwrap.py: def wrap(text, width=70, **kwargs)
pub fn wrap(text: &str, width: i128, initial_indent: &str, subsequent_indent: &str) -> Vec<String> {
    wrap_chunks(
        split(&munge_whitespace(text)),
        width,
        initial_indent,
        subsequent_indent,
    )
}

// CPython 3.13, Lib/textwrap.py: def fill(text, width=70, **kwargs)
pub fn fill(text: &str, width: i128, initial_indent: &str, subsequent_indent: &str) -> String {
    wrap(text, width, initial_indent, subsequent_indent).join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_matches_cpython_docstring_example() {
        assert_eq!(
            split("Look, goof-ball -- use the -b option!"),
            [
                "Look,", " ", "goof-", "ball", " ", "--", " ", "use", " ", "the", " ", "-b", " ",
                "option!"
            ]
        );
    }
}
