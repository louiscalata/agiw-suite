#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "agiw_status_link/packaged.rs"]
mod packaged;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod suite_oracle;

// agiw_status.py: def main(argv=None)
fn word(bytes: &[u8], offset: usize) -> usize {
    u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
}

// agiw_status.py: def main(argv=None)
fn address(bytes: &[u8], offset: usize) -> usize {
    usize::from_ne_bytes(
        bytes[offset..offset + size_of::<usize>()]
            .try_into()
            .unwrap(),
    )
}

// agiw_status.py: def main(argv=None)
fn symbol<'a>(strings: &'a [u8], entry: &[u8]) -> &'a str {
    std::ffi::CStr::from_bytes_until_nul(&strings[word(entry, 0)..])
        .unwrap()
        .to_str()
        .unwrap()
}

// agiw_status.py: def main(argv=None)
fn check(image: &[u8], expected: bool, path: &str) {
    const NAMES: &[u8] = b"SPACE|EXCLAMATION MARK|QUOTATION MARK|NUMBER SIGN|DOLLAR SIGN";
    let status = std::path::Path::new(path).ends_with("agiw-status");
    assert_eq!(
        image.windows(NAMES.len()).any(|bytes| bytes == NAMES),
        status,
        "Unicode name table in {path}"
    );
    check_initializer(image, expected, path);
}

#[cfg(target_os = "macos")]
// agiw_status.py: def main(argv=None)
fn check_initializer(image: &[u8], expected: bool, path: &str) {
    const LC_SEGMENT_64: usize = 0x19;
    const LC_SYMTAB: usize = 2;
    assert_eq!(word(image, 0), 0xfeed_facf, "{path}");
    let mut offset = 32;
    let mut table = None;
    let mut initializers = None;
    let mut offsets = None;
    for _ in 0..word(image, 16) {
        let command = &image[offset..];
        match word(command, 0) {
            LC_SEGMENT_64 => {
                let (sections, _) = command[72..].as_chunks::<80>();
                for section in &sections[..word(command, 64)] {
                    if section.starts_with(b"__mod_init_func\0") {
                        assert_eq!(word(section, 64) & 0xff, 9, "{path}");
                        let start = address(section, 32);
                        let size = address(section, 40);
                        let file = word(section, 48);
                        initializers = Some((start, &image[file..file + size]));
                    } else if section.starts_with(b"__init_offsets\0") {
                        assert!(command[8..].starts_with(b"__TEXT\0"), "{path}");
                        assert_eq!(word(section, 64) & 0xff, 0x16, "{path}");
                        let file = word(section, 48);
                        let size = address(section, 40);
                        let (rows, tail) = image[file..file + size].as_chunks::<4>();
                        assert!(tail.is_empty(), "{path}");
                        offsets = Some((address(command, 24), rows));
                    }
                }
            }
            LC_SYMTAB => table = Some(command),
            _ => {}
        }
        offset += word(command, 4);
    }
    let table = table.expect("Mach-O symbol table");
    let strings = &image[word(table, 16)..];
    let (entries, _) = image[word(table, 8)..].as_chunks::<16>();
    let entries = &entries[..word(table, 12)];
    let mut slot = None;
    let mut record = None;
    for entry in entries.iter().filter(|entry| entry[4] & 0xee == 0x0e) {
        let name = symbol(strings, entry);
        if name.contains("STATUS_STDIO_INIT") {
            assert!(slot.replace(address(entry, 8)).is_none(), "{path}");
        }
        if name.ends_with("status_stdio6record") || name.contains("status_stdio6record17h") {
            record = Some(address(entry, 8));
        }
    }
    assert_eq!(record.is_some(), expected, "record in {path}");
    if let Some((base, rows)) = offsets {
        assert!(slot.is_none() && initializers.is_none(), "{path}");
        if let Some(record) = record {
            let matches = rows.iter().filter(|row| base + word(*row, 0) == record);
            assert_eq!(matches.count(), 1, "initializer in {path}");
        }
        return;
    }
    assert_eq!(slot.is_some(), expected, "initializer in {path}");
    if let Some(slot) = slot {
        let (start, bytes) = initializers.expect("__mod_init_func");
        let offset = slot.checked_sub(start).expect("initializer address");
        assert_eq!(offset % 8, 0, "{path}");
        assert_eq!(address(bytes, offset), record.unwrap(), "{path}");
    }
}

#[cfg(target_os = "linux")]
// agiw_status.py: def main(argv=None)
fn check_initializer(image: &[u8], expected: bool, path: &str) {
    const SHT_SYMTAB: usize = 2;
    const SHT_INIT_ARRAY: usize = 14;
    assert!(image.starts_with(b"\x7fELF"), "{path}");
    let short = |b: &[u8], i: usize| u16::from_ne_bytes([b[i], b[i + 1]]) as usize;
    let (headers, stride, count, offset, size, link, section, entry_size) = match image[4] {
        2 => (40, 58, 60, 24, 32, 40, 6, 24),
        1 => (32, 46, 48, 16, 20, 24, 14, 16),
        _ => panic!("unknown ELF class in {path}"),
    };
    let sections: Vec<_> = image[address(image, headers)..]
        .chunks_exact(short(image, stride))
        .take(short(image, count))
        .collect();
    let contents = |header: &[u8]| {
        let start = address(header, offset);
        &image[start..start + address(header, size)]
    };
    let table = sections
        .iter()
        .find(|s| word(s, 4) == SHT_SYMTAB)
        .expect("ELF symbol table");
    let strings = contents(sections[word(table, link)]);
    let mut found = false;
    for entry in contents(table).chunks_exact(entry_size) {
        if symbol(strings, entry).contains("STATUS_STDIO_INIT") {
            assert_eq!(
                word(sections[short(entry, section)], 4),
                SHT_INIT_ARRAY,
                "{path}"
            );
            assert!(!found, "duplicate initializer in {path}");
            found = true;
        }
    }
    assert_eq!(found, expected, "initializer in {path}");
}

#[test]
// agiw_status.py: def main(argv=None)
fn only_status_and_monitor_record_stdio_at_startup() {
    for path in [
        env!("CARGO_BIN_EXE_agiw"),
        env!("CARGO_BIN_EXE_agiw-build-glue"),
        env!("CARGO_BIN_EXE_agiw-monitor"),
        env!("CARGO_BIN_EXE_agiw-orchestrator"),
        env!("CARGO_BIN_EXE_agiw-status"),
        env!("CARGO_BIN_EXE_build-icons"),
        env!("CARGO_BIN_EXE_bundle-nisi"),
        env!("CARGO_BIN_EXE_check-wrapper-archive"),
        env!("CARGO_BIN_EXE_eci-fast-check"),
        env!("CARGO_BIN_EXE_eci-fast-check-adapter"),
        env!("CARGO_BIN_EXE_eci-tuning"),
        env!("CARGO_BIN_EXE_export-build-inputs"),
        env!("CARGO_BIN_EXE_fleet-local-pilot"),
        env!("CARGO_BIN_EXE_fleet-router-client"),
        env!("CARGO_BIN_EXE_fleet-worker"),
        env!("CARGO_BIN_EXE_free-pool-call"),
        env!("CARGO_BIN_EXE_free-pool-lane"),
        env!("CARGO_BIN_EXE_freeze-build-inputs"),
        env!("CARGO_BIN_EXE_make-sha256sums"),
        env!("CARGO_BIN_EXE_mem-guard"),
        env!("CARGO_BIN_EXE_nisi-release-pin"),
        env!("CARGO_BIN_EXE_pc-tunnel"),
        env!("CARGO_BIN_EXE_suite-monitor"),
        env!("CARGO_BIN_EXE_tiny-arithmetic-once"),
        env!("CARGO_BIN_EXE_tiny-extraction-once"),
        env!("CARGO_BIN_EXE_tiny-live-once"),
        env!("CARGO_BIN_EXE_vendor-sync"),
        env!("CARGO_BIN_EXE_worker-receipt-check"),
        env!("CARGO_BIN_EXE_worker-service"),
    ] {
        let expected = matches!(
            path,
            env!("CARGO_BIN_EXE_agiw-status") | env!("CARGO_BIN_EXE_agiw-monitor")
        );
        check(&std::fs::read(path).unwrap(), expected, path);
    }
}
