# agiw-shared-helpers

This crate implements the POSIX timestamp semantics recorded in the shared-helper fixtures. CPython on Windows can raise for negative timestamps; that platform-specific error is `platform_timestamp_error`, which these vectors do not encode.
