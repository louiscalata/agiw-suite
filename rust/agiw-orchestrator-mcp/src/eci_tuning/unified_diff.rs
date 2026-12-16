use std::collections::HashMap;
use std::fmt::Write;

// eci_tuning.py: def apply_policy(data, target, write=False) using difflib.SequenceMatcher.get_matching_blocks
fn blocks(a: &[&str], b: &[&str]) -> Vec<(usize, usize, usize)> {
    let mut indices = HashMap::<_, Vec<usize>>::new();
    for (j, line) in b.iter().enumerate() {
        indices.entry(line).or_default().push(j);
    }
    if b.len() >= 200 {
        indices.retain(|_, positions| positions.len() <= b.len() / 100 + 1);
    }
    let mut todo = vec![(0, a.len(), 0, b.len())];
    let mut result = Vec::new();
    while let Some((a0, a1, b0, b1)) = todo.pop() {
        let (mut x, mut y, mut size) = (a0, b0, 0);
        let mut prev = HashMap::new();
        for (i, line) in a.iter().enumerate().take(a1).skip(a0) {
            let mut next = HashMap::new();
            if let Some(positions) = indices.get(line) {
                for &j in positions {
                    if j < b0 {
                        continue;
                    }
                    if j >= b1 {
                        break;
                    }
                    let n = 1 + prev.get(&j).copied().unwrap_or(0);
                    next.insert(j + 1, n);
                    if n > size {
                        (x, y, size) = (i + 1 - n, j + 1 - n, n);
                    }
                }
            }
            prev = next;
        }
        while x > a0 && y > b0 && a[x - 1] == b[y - 1] {
            x -= 1;
            y -= 1;
            size += 1;
        }
        while x + size < a1 && y + size < b1 && a[x + size] == b[y + size] {
            size += 1;
        }
        if size != 0 {
            result.push((x, y, size));
            if a0 < x && b0 < y {
                todo.push((a0, x, b0, y));
            }
            if x + size < a1 && y + size < b1 {
                todo.push((x + size, a1, y + size, b1));
            }
        }
    }
    result.sort_unstable();
    result.push((a.len(), b.len(), 0));
    result
}

// eci_tuning.py: def apply_policy(data, target, write=False) using difflib._format_range_unified
fn range(start: usize, end: usize) -> String {
    match end - start {
        0 => format!("{start},0"),
        1 => (start + 1).to_string(),
        n => format!("{},{n}", start + 1),
    }
}

// eci_tuning.py: def apply_policy(data, target, write=False) using difflib.unified_diff
pub(super) fn diff(old: &str, new: &str) -> String {
    let a: Vec<_> = old
        .split_inclusive([
            '\n', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}',
        ])
        .collect();
    let b: Vec<_> = new.split_inclusive('\n').collect();
    let mut out = String::from("--- current policy\n+++ proposed policy\n");
    let (mut i, mut j, mut start) = (0, 0, None);
    let mut body = String::new();
    for (x, y, n) in blocks(&a, &b) {
        if i != x || j != y {
            start.get_or_insert((i, j));
            for line in &a[i..x] {
                body.push('-');
                body.push_str(line);
            }
            for line in &b[j..y] {
                body.push('+');
                body.push_str(line);
            }
        }
        if let Some((u, v)) = start {
            let context = if n > 6 || x + n == a.len() && y + n == b.len() {
                n.min(3)
            } else {
                n
            };
            for line in &a[x..x + context] {
                body.push(' ');
                body.push_str(line);
            }
            if context != n || x + n == a.len() && y + n == b.len() {
                writeln!(
                    out,
                    "@@ -{} +{} @@",
                    range(u, x + context),
                    range(v, y + context)
                )
                .unwrap();
                out.push_str(&body);
                body.clear();
                start = None;
            }
        }
        i = x + n;
        j = y + n;
        if start.is_none() && n > 0 {
            let context = n.min(3);
            i -= context;
            j -= context;
            if i + context != a.len() || j + context != b.len() {
                start = Some((i, j));
                for line in &a[i..i + context] {
                    body.push(' ');
                    body.push_str(line);
                }
            }
            i += context;
            j += context;
        }
    }
    out
}
