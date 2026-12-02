# Shared helper vectors

`shared-helper-timestamps.json` is the language-neutral input/output contract for the datetime and peer UTC formatters. Each input uses a `type` plus a string or JSON primitive `value`, allowing Rust and other consumers to represent Python edge cases such as huge integers, non-finite floats, bytes, and datetime values without Python syntax. Expected outcomes use stable fixture-defined error codes (`unsupported_input_type`, `out_of_range`, `non_finite_timestamp`, and `platform_timestamp_error`) instead of runtime-specific exception names; implementations map those codes to their native errors.

`shared-helper-frozen-contracts.json` catalogs the 13 frozen-body regression test methods in `test_shared_helpers.py`. Python reads the timestamp vectors directly; a future Rust crate can use the same JSON files.

Regenerate both JSON files from the repository root with:

```sh
python3 -B test_support/fixtures/generate_shared_helper_vectors.py
```

Six numeric outputs are independently derived from epoch decomposition rather than generated from the frozen Python implementations. The `independently_derived` marker identifies those cases.
