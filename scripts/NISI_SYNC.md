# Sync Nisi

`scripts/vendor-sync.py` is copied byte for byte from `louiscalata/nisi` at `scripts/vendor-sync.py`. The supported workflow is in the [Nisi consumption guide](https://github.com/louiscalata/nisi/blob/main/docs/consuming.md).

Run from the repository root. To bump, pass the new release tag and update `MANIFEST_SHA256` in `bundle_nisi.py` and any metadata and assertions tied to the old pin.

```sh
python3 scripts/vendor-sync.py sync --tag v0.3.2 --dest vendor/nisi
python3 scripts/vendor-sync.py check --dest vendor/nisi
```

If publication fails and leaves the prior bundle in `vendor/nisi.sync/previous/`, follow the [recovery steps](https://github.com/louiscalata/nisi/blob/main/docs/consuming.md#recover-an-interrupted-sync).
