use crate::python_str::isprintable;

// CPython 3.13, Objects/unicodeobject.c: str.casefold(self) as used by eci_fast_check.py: def demonstrations_for(benchmark, source)
pub fn casefold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            c if c.is_ascii() => folded.push(c.to_ascii_lowercase()),
            '\u{131}' => folded.push(c),
            '\u{1e9e}' => folded.push_str("ss"),
            '\u{13a0}'..='\u{13f5}' | '\u{13f8}'..='\u{13fd}' | '\u{ab70}'..='\u{abbf}' => {
                folded.extend(c.to_uppercase());
            }
            c if isprintable(c) => folded.extend(c.to_uppercase().flat_map(char::to_lowercase)),
            _ => folded.push(c),
        }
    }
    folded
}
