# Sync Nisi

`scripts/vendor-sync.py` is copied byte for byte from Nisi's `scripts/vendor-sync.py` (Git blob `3255f7caf5ee69d351a0931fa274f17b52d1cee9`). Its [base script](https://github.com/louiscalata/nisi/blob/0d79e35dc5d9c777aecf1a43ead28bb1f476ed97/scripts/vendor-sync.py) and [base consumption guide](https://github.com/louiscalata/nisi/blob/0d79e35dc5d9c777aecf1a43ead28bb1f476ed97/docs/consuming.md) predate the review fixes in this copy. The updated Nisi guide at `docs/consuming.md` has Git blob `eee1db9316cd7bc7d0cee4f6da89f9e5917d83bc`.

Run from the repository root. To bump, pass the new release tag and update `MANIFEST_SHA256` in `bundle_nisi.py` and any metadata and assertions tied to the old pin.

```sh
python3 scripts/vendor-sync.py sync --tag v0.3.2 --dest vendor/nisi
python3 scripts/vendor-sync.py check --dest vendor/nisi
```

For an offline sync, append `--archive /path/to/nisi-<version>.tgz`. Sync keeps the committed manifest bytes for the currently pinned tag. For a new offline pin, it uses the bytes of `manifest.json` next to the archive.

A successful replacement retains the prior tree in `vendor/nisi.sync/previous`. Confirm that sync and any other writers have finished, check `vendor/nisi`, and inspect the backup before clearing the workspace. Move `vendor/nisi.sync/` aside to keep the backup, or remove it once you have verified it can be discarded.

If publication fails, check both `vendor/nisi` and `vendor/nisi.sync/previous`. If the destination is missing or fails verification and the backup passes, move any existing destination aside and move `previous/` back to `vendor/nisi/`. If neither tree passes, inspect both before retrying. Move the remaining workspace aside before rerunning sync. Keep the moved directories until verification passes and any writes to the old tree have been accounted for.
