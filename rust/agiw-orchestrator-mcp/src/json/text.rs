use std::borrow::Cow;
use std::cmp::Ordering;
use std::ops::Add;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
enum Storage {
    Utf8(String),
    Points(Vec<u32>),
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct PyStr(Storage);

impl PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_New(size, maxchar)
    pub fn new() -> Self {
        Self(Storage::Utf8(String::new()))
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_AsUTF8AndSize(unicode, size)
    pub fn as_str(&self) -> Option<&str> {
        match &self.0 {
            Storage::Utf8(s) => Some(s),
            Storage::Points(_) => None,
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_AsUTF8String(unicode)
    pub fn into_string(self) -> Result<String, &'static str> {
        match self.0 {
            Storage::Utf8(s) => Ok(s),
            Storage::Points(_) => Err("UNICODEENCODEERROR"),
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_GetLength(unicode)
    pub fn len(&self) -> usize {
        match &self.0 {
            Storage::Utf8(s) => s.chars().count(),
            Storage::Points(p) => p.len(),
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: unicode_length(self)
    pub fn is_empty(&self) -> bool {
        matches!(&self.0, Storage::Utf8(s) if s.is_empty())
    }

    // CPython 3.13, Objects/unicodeobject.c: unicode_isascii_impl(self)
    pub fn is_ascii(&self) -> bool {
        self.as_str().is_some_and(str::is_ascii)
    }

    // CPython 3.13, Objects/unicodeobject.c: unicodeiter_next(it)
    pub fn codepoints(&self) -> impl DoubleEndedIterator<Item = u32> + Clone + '_ {
        codepoints(self)
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_WriteChar(unicode, index, character)
    pub fn push_codepoint(&mut self, code: u32) {
        assert!(code <= 0x10ffff);
        match &mut self.0 {
            Storage::Points(p) => p.push(code),
            Storage::Utf8(s) => match char::from_u32(code) {
                Some(c) => s.push(c),
                None => self.0 = Storage::Points(s.chars().map(u32::from).chain([code]).collect()),
            },
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_WriteChar(unicode, index, character)
    pub fn push(&mut self, c: char) {
        match &mut self.0 {
            Storage::Utf8(s) => s.push(c),
            Storage::Points(p) => p.push(c.into()),
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_Append(p_left, right)
    pub fn push_str(&mut self, s: &str) {
        match &mut self.0 {
            Storage::Utf8(text) => text.push_str(s),
            Storage::Points(p) => p.extend(s.chars().map(u32::from)),
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_Append(p_left, right)
    pub fn append(&mut self, s: &Self) {
        if let Some(s) = s.as_str() {
            self.push_str(s);
        } else {
            self.extend(s.codepoints());
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_Substring(self, start, end)
    pub fn slice(&self, start: usize, end: usize) -> Self {
        self.codepoints()
            .skip(start)
            .take(end.saturating_sub(start))
            .collect()
    }

    // CPython 3.13, Objects/unicodeobject.c: unicode_repeat(str, len)
    pub fn repeat(&self, count: usize) -> Self {
        match &self.0 {
            Storage::Utf8(s) => s.repeat(count).into(),
            Storage::Points(p) if count != 0 => Self(Storage::Points(p.repeat(count))),
            Storage::Points(_) => Self::new(),
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: unicode_strip_impl(self, chars)
    pub fn strip(&self) -> Self {
        if let Some(s) = self.as_str() {
            return crate::python_str::strip(s).into();
        }
        let space = |c: u32| char::from_u32(c).is_some_and(crate::python_str::isspace);
        let start = self.codepoints().take_while(|&c| space(c)).count();
        let end = self.len() - self.codepoints().rev().take_while(|&c| space(c)).count();
        self.slice(start, end)
    }

    // CPython 3.13, Objects/unicodeobject.c: unicode_startswith_impl(self, subobj, start, end)
    pub fn starts_with(&self, prefix: &str) -> bool {
        let mut codes = self.codepoints();
        prefix.chars().all(|c| codes.next() == Some(c.into()))
    }

    // CPython 3.13, Objects/unicodeobject.c: unicode_endswith_impl(self, subobj, start, end)
    pub fn ends_with(&self, suffix: &str) -> bool {
        let mut codes = self.codepoints().rev();
        suffix.chars().rev().all(|c| codes.next() == Some(c.into()))
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_Contains(str, substr)
    pub fn contains(&self, needle: &(impl Text + ?Sized)) -> bool {
        match (&self.0, needle.parts()) {
            (Storage::Utf8(s), (n, [])) => s.contains(n),
            (Storage::Utf8(_), _) => false,
            (Storage::Points(p), (s, [])) => {
                let n: Vec<u32> = s.chars().map(u32::from).collect();
                n.is_empty() || p.windows(n.len()).any(|part| part == n)
            }
            (Storage::Points(p), (_, n)) => p.windows(n.len()).any(|part| part == n),
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: _PyUnicodeWriter_WriteStr(writer, str)
    pub fn map_utf8(&self, mut transform: impl FnMut(&str) -> String) -> Self {
        if let Some(s) = self.as_str() {
            return transform(s).into();
        }
        let mut out = Self::new();
        let mut run = String::new();
        for c in self.codepoints() {
            if let Some(c) = char::from_u32(c) {
                run.push(c);
            } else {
                out.push_str(&transform(&run));
                run.clear();
                out.push_codepoint(c);
            }
        }
        out.push_str(&transform(&run));
        out
    }

    // CPython 3.13, Objects/unicodeobject.c: unicode_lower_impl(self)
    pub fn to_lowercase(&self) -> Self {
        self.map_utf8(|text| {
            let mut result = String::with_capacity(text.len());
            let mut start = 0;
            for (i, c) in text.char_indices() {
                if !c.is_ascii()
                    && !crate::python_str::isprintable(c)
                    && (c.is_uppercase() || c.is_lowercase())
                {
                    result.push_str(&text[start..i].to_lowercase());
                    result.push(c);
                    start = i + c.len_utf8();
                }
            }
            result.push_str(&text[start..].to_lowercase());
            result
        })
    }

    // CPython 3.13, Lib/urllib/parse.py: def urlsplit(url, scheme='', allow_fragments=True)
    pub fn split_once(&self, separator: &str) -> Option<(Self, Self)> {
        self.partition_once(separator, false)
    }

    // inference_stats.py: def edges_for(nodes)
    pub fn rsplit_once(&self, separator: &str) -> Option<(Self, Self)> {
        self.partition_once(separator, true)
    }

    // inference_stats.py: def edges_for(nodes)
    fn partition_once(&self, separator: &str, reverse: bool) -> Option<(Self, Self)> {
        match &self.0 {
            Storage::Utf8(s) => {
                let (left, right) = if reverse {
                    s.rsplit_once(separator)
                } else {
                    s.split_once(separator)
                }?;
                Some((left.into(), right.into()))
            }
            Storage::Points(p) => {
                let needle: Vec<_> = separator.chars().map(u32::from).collect();
                let index = if needle.is_empty() {
                    if reverse {
                        p.len()
                    } else {
                        0
                    }
                } else if reverse {
                    p.windows(needle.len()).rposition(|w| w == needle)?
                } else {
                    p.windows(needle.len()).position(|w| w == needle)?
                };
                Some((
                    self.slice(0, index),
                    self.slice(index + needle.len(), p.len()),
                ))
            }
        }
    }

    // CPython 3.13, Objects/unicodeobject.c: unicode_split_impl(self, sep, maxsplit)
    pub fn split(&self, sep: char) -> impl DoubleEndedIterator<Item = Self> + '_ {
        let (s, p) = self.parts();
        let utf8 = p
            .is_empty()
            .then(|| s.split(sep))
            .into_iter()
            .flatten()
            .map(Self::from);
        let points = (!p.is_empty())
            .then(|| p.split(move |&c| c == u32::from(sep)))
            .into_iter()
            .flatten()
            .map(|part| part.iter().copied().collect());
        utf8.chain(points)
    }

    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_Join(separator, seq)
    pub fn join(items: &[Self], sep: &str) -> Self {
        let mut out = Self::new();
        for (i, item) in items.iter().enumerate() {
            if i != 0 {
                out.push_str(sep);
            }
            out.append(item);
        }
        out
    }

    // CPython 3.13, Modules/_io/textio.c: _PyIncrementalNewlineDecoder_decode(self, input, final)
    pub fn universal_newlines(&self) -> Self {
        if let Some(s) = self.as_str() {
            return crate::python_str::universal_newlines(s).into();
        }
        let mut out = Self::new();
        let mut codes = self.codepoints().peekable();
        while let Some(c) = codes.next() {
            if c == 13 {
                codes.next_if_eq(&10);
                out.push('\n');
            } else {
                out.push_codepoint(c);
            }
        }
        out
    }

    // CPython 3.13, Objects/unicodeobject.c: unicode_splitlines_impl(self, keepends)
    pub fn splitlines(&self) -> Vec<Self> {
        if let Some(s) = self.as_str() {
            return crate::python_str::splitlines(s)
                .into_iter()
                .map(Self::from)
                .collect();
        }
        let mut lines = Vec::new();
        let mut line = Self::new();
        let mut codes = self.codepoints().peekable();
        while let Some(c) = codes.next() {
            if matches!(c, 10..=13 | 28..=30 | 0x85 | 0x2028 | 0x2029) {
                if c == 13 {
                    codes.next_if_eq(&10);
                }
                lines.push(std::mem::take(&mut line));
            } else {
                line.push_codepoint(c);
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
        lines
    }

    // CPython 3.13, Modules/_datetimemodule.c: _sanitize_isoformat_str(dtstr)
    pub fn isoformat_text(&self) -> Option<Cow<'_, str>> {
        if let Some(s) = self.as_str() {
            return Some(Cow::Borrowed(s));
        }
        let mut separator = Some('T');
        self.codepoints()
            .enumerate()
            .map(|(at, c)| match char::from_u32(c) {
                None if matches!(at, 7 | 8 | 10) => separator.take(),
                scalar => scalar,
            })
            .collect::<Option<String>>()
            .map(Cow::Owned)
    }
}

impl Default for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_New(size, maxchar)
    fn default() -> Self {
        Self::new()
    }
}

impl From<String> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_FromStringAndSize(u, size)
    fn from(s: String) -> Self {
        Self(Storage::Utf8(s))
    }
}

impl From<&str> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_FromStringAndSize(u, size)
    fn from(s: &str) -> Self {
        s.to_owned().into()
    }
}

impl From<&String> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_FromStringAndSize(u, size)
    fn from(s: &String) -> Self {
        s.as_str().into()
    }
}

impl From<&PyStr> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_FromObject(obj)
    fn from(s: &PyStr) -> Self {
        s.clone()
    }
}

impl Extend<u32> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_Append(p_left, right)
    fn extend<I: IntoIterator<Item = u32>>(&mut self, points: I) {
        for c in points {
            self.push_codepoint(c);
        }
    }
}

impl FromIterator<u32> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_FromKindAndData(kind, buffer, size)
    fn from_iter<I: IntoIterator<Item = u32>>(points: I) -> Self {
        let mut out = Self::new();
        out.extend(points);
        out
    }
}

impl FromIterator<char> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_FromKindAndData(kind, buffer, size)
    fn from_iter<I: IntoIterator<Item = char>>(chars: I) -> Self {
        chars.into_iter().collect::<String>().into()
    }
}

impl Add<&str> for PyStr {
    type Output = Self;
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_Concat(left, right)
    fn add(mut self, other: &str) -> Self {
        self.push_str(other);
        self
    }
}

impl Add<&Self> for PyStr {
    type Output = Self;
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_Concat(left, right)
    fn add(mut self, other: &Self) -> Self {
        self.append(other);
        self
    }
}

impl PartialEq<str> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: unicode_eq(str1, str2)
    fn eq(&self, other: &str) -> bool {
        self.as_str() == Some(other)
    }
}

impl PartialEq<&str> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: unicode_eq(str1, str2)
    fn eq(&self, other: &&str) -> bool {
        self == *other
    }
}

impl PartialEq<String> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: unicode_eq(str1, str2)
    fn eq(&self, other: &String) -> bool {
        self == other.as_str()
    }
}

impl PartialEq<PyStr> for str {
    // CPython 3.13, Objects/unicodeobject.c: unicode_eq(str1, str2)
    fn eq(&self, other: &PyStr) -> bool {
        other == self
    }
}

impl PartialEq<PyStr> for &str {
    // CPython 3.13, Objects/unicodeobject.c: unicode_eq(str1, str2)
    fn eq(&self, other: &PyStr) -> bool {
        other == *self
    }
}

impl PartialEq<PyStr> for String {
    // CPython 3.13, Objects/unicodeobject.c: unicode_eq(str1, str2)
    fn eq(&self, other: &PyStr) -> bool {
        other == self
    }
}

impl From<&&str> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_FromStringAndSize(u, size)
    fn from(s: &&str) -> Self {
        (*s).into()
    }
}

impl From<&Cow<'_, str>> for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_FromStringAndSize(u, size)
    fn from(s: &Cow<'_, str>) -> Self {
        s.as_ref().into()
    }
}

impl Ord for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: unicode_compare(str1, str2)
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.as_str(), other.as_str()) {
            (Some(a), Some(b)) => a.cmp(b),
            _ => self.codepoints().cmp(other.codepoints()),
        }
    }
}

impl PartialOrd for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_RichCompare(left, right, op)
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

mod private {
    pub trait Sealed {}
    impl<T: AsRef<str> + ?Sized> Sealed for T {}
    impl Sealed for super::PyStr {}
}

pub trait Text: private::Sealed {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_DATA(unicode)
    fn parts(&self) -> (&str, &[u32]);
}

impl<T: AsRef<str> + ?Sized> Text for T {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_DATA(unicode)
    fn parts(&self) -> (&str, &[u32]) {
        (self.as_ref(), &[])
    }
}

impl Text for PyStr {
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_DATA(unicode)
    fn parts(&self) -> (&str, &[u32]) {
        match &self.0 {
            Storage::Utf8(s) => (s, &[]),
            Storage::Points(p) => ("", p),
        }
    }
}

// CPython 3.13, Objects/unicodeobject.c: unicodeiter_next(it)
pub fn codepoints(
    text: &(impl Text + ?Sized),
) -> impl DoubleEndedIterator<Item = u32> + Clone + '_ {
    let (s, points) = text.parts();
    s.chars().map(u32::from).chain(points.iter().copied())
}

// CPython 3.13, Objects/unicodeobject.c: unicodeiter_next(it)
pub fn characters(text: &(impl Text + ?Sized)) -> impl Iterator<Item = PyStr> + '_ {
    codepoints(text).map(|code| std::iter::once(code).collect())
}

pub trait Slice<'a> {
    type Owned;
    type Tail;
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_Substring(self, start, end)
    fn prefix(&'a self, n: usize) -> Self::Owned;
    // CPython 3.13, Objects/unicodeobject.c: unicodeiter_next(it)
    fn first(&'a self) -> Option<(u32, Self::Tail)>;
}

impl<'a, T: AsRef<str> + ?Sized> Slice<'a> for T {
    type Owned = String;
    type Tail = &'a str;
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_Substring(self, start, end)
    fn prefix(&self, n: usize) -> String {
        self.as_ref().chars().take(n).collect()
    }
    // CPython 3.13, Objects/unicodeobject.c: unicodeiter_next(it)
    fn first(&'a self) -> Option<(u32, &'a str)> {
        let mut chars = self.as_ref().chars();
        Some((chars.next()?.into(), chars.as_str()))
    }
}

impl Slice<'_> for PyStr {
    type Owned = Self;
    type Tail = Self;
    // CPython 3.13, Objects/unicodeobject.c: PyUnicode_Substring(self, start, end)
    fn prefix(&self, n: usize) -> Self {
        self.slice(0, n)
    }
    // CPython 3.13, Objects/unicodeobject.c: unicodeiter_next(it)
    fn first(&self) -> Option<(u32, Self)> {
        let mut codes = self.codepoints();
        Some((codes.next()?, codes.collect()))
    }
}

// CPython 3.13, Objects/unicodeobject.c: PyUnicode_Substring(self, start, end)
pub fn take<'a, T: Slice<'a> + ?Sized>(text: &'a T, n: usize) -> T::Owned {
    text.prefix(n)
}

// CPython 3.13, Objects/unicodeobject.c: unicodeiter_next(it)
pub fn split_first<'a, T: Slice<'a> + ?Sized>(text: &'a T) -> Option<(u32, T::Tail)> {
    text.first()
}

// CPython 3.13, Objects/unicodeobject.c: PyUnicode_AsUTF8String(unicode)
pub fn utf8(text: &(impl Text + ?Sized)) -> Result<&str, &'static str> {
    utf8_with_message(text).map_err(|(code, _)| code)
}

// CPython 3.13, Objects/unicodeobject.c: PyUnicode_AsUTF8String(unicode)
pub fn utf8_with_message(text: &(impl Text + ?Sized)) -> Result<&str, (&'static str, String)> {
    let (s, points) = text.parts();
    if let Some(start) = points.iter().position(|&c| char::from_u32(c).is_none()) {
        return Err(encode_error(
            start,
            points[start],
            points[start + 1..].iter().copied(),
        ));
    }
    Ok(s)
}

// CPython 3.13, Objects/exceptions.c: UnicodeEncodeError_str(self)
pub(crate) fn encode_error(
    start: usize,
    code: u32,
    rest: impl Iterator<Item = u32>,
) -> (&'static str, String) {
    let end = start + rest.take_while(|c| char::from_u32(*c).is_none()).count();
    let which = if start == end {
        format!("character '\\u{code:04x}' in position {start}")
    } else {
        format!("characters in position {start}-{end}")
    };
    (
        "UNICODEENCODEERROR",
        format!("'utf-8' codec can't encode {which}: surrogates not allowed"),
    )
}
