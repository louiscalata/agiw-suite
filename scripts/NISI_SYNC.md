# Sync Nisi

`scripts/vendor-sync.py` is the script in this tree (Git blob `474a46cbccb87e10e781710a532e7243b1b2d63b`, SHA-256 `12e0739a1d74263c76ca52321b8b160a0176f86b82e3e6ce51beb55899c905e4`). The [previous committed script](https://github.com/louiscalata/nisi/blob/99b428525a1dbe141dbcc447621a3cdff64a7700/scripts/vendor-sync.py) matches the consumer copies before the latest review fixes. The updated Nisi guide at `docs/consuming.md` has Git blob `8227d0a90e1fee3c404e38b0e3868861eec061fd`. Once the updated Nisi commit is published, verify these hashes against that revision and link to the script and guide here.

Run from the repository root. Restore the committed `vendor/nisi/manifest.json` before retrying a v0.3.2 sync if the manifest is missing or corrupt. That release shipped without a manifest asset. To bump, pass the new release tag and update `MANIFEST_SHA256` in `bundle_nisi.py` and any metadata and assertions tied to the old pin.

```sh
python3 scripts/vendor-sync.py sync --tag v0.3.3 --dest vendor/nisi
python3 scripts/vendor-sync.py check --dest vendor/nisi
python3 -B bundle_nisi.py --verify
```

For an offline sync, append `--archive /path/to/nisi-<version>.tgz`. For the currently pinned tag, sync preserves the manifest bytes in the destination. For a new offline pin, it uses the bytes of `manifest.json` next to the archive. Run both verification commands after syncing. The build verifier also checks the pinned SHA-256 of the manifest itself.

A successful replacement retains the prior tree in `vendor/nisi.sync/previous`. Confirm that sync and any other writers have finished, run both verification commands, and inspect the backup before clearing the workspace. Move `vendor/nisi.sync/` aside to keep the backup, or remove it once you have verified it can be discarded.

If publication fails, check both `vendor/nisi` and `vendor/nisi.sync/previous` with the sync script. If the destination is missing or fails verification and the backup passes, move any existing destination aside and move `previous/` back to `vendor/nisi/`. If neither tree passes, inspect both before retrying. Move the remaining workspace aside before rerunning sync. Keep the moved directories until both verification commands pass and any writes to the old tree have been accounted for.
