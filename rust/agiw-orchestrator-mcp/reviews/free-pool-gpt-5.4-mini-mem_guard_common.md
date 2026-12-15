# Review of Rust port vs Python module

I found a small number of behavioral differences that are visible from the code shown. I’ve kept this to concrete, reviewable cases only.

## Differences found

| Severity | Python function | Rust function | Concrete input | Expected (Python) | Actual (Rust) |
|---|---|---|---|---|---|
| Medium | `_ensure_private_dir(path, uid=None)` | `private_dir_mode(directory, owner, uid, mode)` | Existing directory path with mode `0o755`, owned by `uid` | The directory is created if needed, verified to be a real directory owned by the caller, and then `chmod`ed to `0o700` if needed. The function returns `None` on success. | The Rust function does not operate on a path at all; it only inspects booleans/metadata passed in and returns `Ok(Some(0o700))` for a non-`0o700` mode. It does not create, verify, or chmod anything. |
| Medium | `_read_small_json(path, limit, uid, dir_fd=None, inode=None)` | `read_small_json(data, limit, regular, owner, uid)` | A file whose contents are valid JSON, owned by `uid`, with `inode=[]` passed from Python | Python appends the file inode to `inode` when provided, so callers can later unlink exactly the file that was read. | Rust has no inode output at all, so this “unlink exactly what was read” capability is lost. |
| Low | `_read_small_json(path, limit, uid, dir_fd=None, inode=None)` | `read_small_json(data, limit, regular, owner, uid)` | A symlink path pointing to JSON content | Python opens with `O_NOFOLLOW`, so symlinks are rejected and the function returns `None`. | Rust does not accept a path and therefore cannot enforce `O_NOFOLLOW` semantics. Symlink rejection is not represented in the API and is therefore not enforceable at this layer. |

## Areas checked with no finding

I checked the following areas and did not find a clear behavioral difference from the shown code:

- `gb`
- `_bytes_or_none` / `bytes_or_none`
- basic numeric range validation in `_int_in` / `int_in`
- finite-number rejection in `_number_in` / `number_in`
- JSON dumping rejection of non-finite floats in `_dumps` / `dumps`

If you want, I can also do a second pass focused specifically on string formatting and Unicode edge cases in `clean_text`, `repr`, and `py_str`, where differences are often subtle.