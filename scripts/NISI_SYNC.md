# Sync Nisi

`scripts/vendor-sync.py` is copied byte for byte from `scripts/vendor-sync.py` in the checkout for the open [Nisi PR #133](https://github.com/louiscalata/nisi/pull/133). The supported workflow is in that PR's `docs/consuming.md`.

Run from the repository root. To bump, pass the new release tag and update `MANIFEST_SHA256` in `bundle_nisi.py` and any metadata and assertions tied to the old pin.

```sh
python3 scripts/vendor-sync.py sync --tag v0.3.2 --dest vendor/nisi
python3 scripts/vendor-sync.py check --dest vendor/nisi
```

If publication fails and leaves the prior bundle in `vendor/nisi.sync/previous/`, follow the recovery steps in `docs/consuming.md` in the Nisi PR.
