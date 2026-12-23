# Wrapper archive policy and review recipes

The [Python exporter](../../../../scripts/export-build-inputs.py) copies regular
inputs into staging and writes an uncompressed PAX tar. The
[Rust exporter](../../src/export_build_inputs/tar.rs) writes the same file
and directory flags (`0`, `5`) with one local `x` header per entry.
Neither creates links. [Mac packaging](../../../../package-release.sh) creates
a UDZO disk image. The [development notes](../../../../docs/development.md)
place the Mac App Store wrapper writer outside this checkout.

[Python wrapper tests](../../../../test_wrapper_archive.py) use gzip.
The [release oracle](../release_scripts.pyfragment) also exercises raw tar,
global PAX (`g`), hard links (`1`) and symbolic links (`2`). Local and global
PAX records may contain `path`, `linkpath`, `size`, `mtime`, `uid`, `gid`,
`uname`, `gname` and `hdrcharset`. Four extension headers per member leave
room for global and local overrides. Eight link hops allow short chains and
stay independent of Python's recursion limit.

Rust accepts plain tar or a complete sequence of gzip members. It checks
each member through the trailer even after the tar terminator. Padding
inside the uncompressed tar is allowed. Bytes between or after gzip
members, including zero bytes, must belong to a valid member.

A compression signature rules out plain tar acceptance even if the same
bytes form a valid tar header. LZMA-alone has no fixed magic. Its header
can coincide with a short first filename, such as `Z` padded with NULs.
The checker rejects that ambiguous input.

## Reproduction

From the crate directory, run `cargo test --release --locked --test release_scripts -- wrapper_`
with CPython 3.13.18 first on PATH. The oracle writes each archive once and
runs the unchanged Python checker on it. The Rust tests compare status,
stdout and stderr on that file. The oracle renders uncaught exceptions as
their class and message without Python stack frames. Rust keeps the
ordered items in a Python failure report on one line, replacing each
structural newline before a dash with a space. It escapes controls in
names and preserves existing single-line diagnostics.

| Recipe in `policy_archive` or the existing oracle | Expected outcome |
| --- | --- |
| Five `stacked_name` and `stacked_header` recipes | Identical missing-manifest or unsafe-name report |
| `magic`, `polyglot` | Rust refuses plain tar fallback for gzip, bzip2, XZ, LZMA-alone, lzip and Zstandard signatures. Python sees missing members in the XZ and lzip streams |
| `gzip-error`, `gzip-pending` | Both reject the seek and missing distance recipes. Rust also rejects reserved blocks beyond Python's last read |
| `gzip-tail` | Rust rejects damaged trailers, junk and invalid later members. A valid split across members passes |
| `first-empty`, `first-short`, `report` | Rust prints all four probes or all manifest problems on one line, escaping embedded controls |
| `compression`, `lzma-dict` | Python OK. Rust rejects bzip2, XZ and LZMA-alone |
| `compressed-missing`, `compressed-tail`, `compressed-short`, `compressed-bad`, `lzma-dict-invalid` | Identical missing-member, EOF or opening error |
| `type`, `extension`, `pax-key` | Python OK. Rust rejects NUL, character and block devices, FIFO, contiguous and unknown flags, GNU long names and links, Solaris PAX, and unlisted PAX keys |
| `type-missing`, `oversize`, `oversize-script` | Identical missing-member, seek or extraction error |
| `sparse`, `global-sparse`, `sparse-wide`, `sparse-hole`, `sparse-negative` | Rust rejects GNU S and every GNU.sparse.* PAX key when Python accepts. Python's missing pin, invalid UTF-8 and invalid seek errors take precedence |
| `sparse-integer`, `sparse-bytes` | Identical digit-limit, invalid literal and bytes errors |
| `extensions`, `gnu-depth`, `gzip-extensions`, existing `deep-chain` | Four PAX headers pass. Rust rejects five or more, including chains where Python raises RecursionError. The existing 400-header comparison retains its exact exception |
| `hard`, `sym`, `mixed`, `unrelated`, `cycle`, `bad-pin` | Eight hops pass. Rust rejects longer chains and cycles anywhere, including the 1,100-hop Python recursion cases. The invalid pin still gets the Python report |

Only the release check decides acceptance. Listing names and reading text
remain available to the existing sparse parity tests. A policy violation
cannot turn into an OK result. The checker continues parsing to preserve a
more specific Python failure. For unsupported compression it uses local
`bzip2` and `xz` decoders for diagnostics only. If the decoder is missing,
the checker still rejects the compressed input but cannot recover a content
diagnostic. The compressed bytes are never extracted to disk.
