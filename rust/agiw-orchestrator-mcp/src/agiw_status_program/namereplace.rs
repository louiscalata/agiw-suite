#[path = "names.rs"]
mod names;
use names::NAMES;

// CPython 3.13, Modules/unicodedata.c: def name(chr, default=None)
pub(super) fn name(point: u32) -> Option<String> {
    match point {
        0xac00..=0xd7a3 => {
            let index = (point - 0xac00) as usize;
            let leading = [
                "G", "GG", "N", "D", "DD", "R", "M", "B", "BB", "S", "SS", "", "J", "JJ", "C", "K",
                "T", "P", "H",
            ];
            let vowel = [
                "A", "AE", "YA", "YAE", "EO", "E", "YEO", "YE", "O", "WA", "WAE", "OE", "YO", "U",
                "WEO", "WE", "WI", "YU", "EU", "YI", "I",
            ];
            let trailing = [
                "", "G", "GG", "GS", "N", "NJ", "NH", "D", "L", "LG", "LM", "LB", "LS", "LT", "LP",
                "LH", "M", "B", "BS", "S", "SS", "NG", "J", "C", "K", "T", "P", "H",
            ];
            Some(format!(
                "HANGUL SYLLABLE {}{}{}",
                leading[index / 588],
                vowel[index / 28 % 21],
                trailing[index % 28]
            ))
        }
        0x3400..=0x4dbf
        | 0x4e00..=0x9fff
        | 0x20000..=0x2a6df
        | 0x2a700..=0x2b739
        | 0x2b740..=0x2b81d
        | 0x2b820..=0x2cea1
        | 0x2ceb0..=0x2ebe0
        | 0x2ebf0..=0x2ee5d
        | 0x30000..=0x3134a
        | 0x31350..=0x323af => Some(format!("CJK UNIFIED IDEOGRAPH-{point:X}")),
        _ => table_name(point, NAMES),
    }
}

// CPython 3.13, Modules/unicodedata.c: def name(chr, default=None)
pub(super) fn table_name(point: u32, names: &[(u32, &str, &str)]) -> Option<String> {
    let end = names.partition_point(|&(start, _, _)| start <= point);
    let &(start, prefix, suffixes) = names.get(end.checked_sub(1)?)?;
    let suffix = suffixes.split('|').nth((point - start) as usize)?;
    Some(format!("{prefix}{suffix}"))
}
