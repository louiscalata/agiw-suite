# Release checklist

Checks for a signed Mac download. See [release status](status.md#release-status)
for current downloads and [Development](development.md#build-a-distribution-candidate)
for candidate packaging.

The published 1.2.0 (build 16) app is Developer ID signed and notarized by Apple.
The ticket is stapled to the DMG. The older 1.1.1 (build 15) app was Developer ID signed without notarization.

On 19 December 2026, a quarantined first open of 1.2.0 **PASSED** on a clean macOS 27.3 virtual machine without Python 3. Gatekeeper accepted the app as notarized. The app showed “Python 3 is unavailable”.

The `stapler`, `codesign` and `spctl` checks passed only on the maintainer’s Mac. No completed receipt is stored, so the full clean-Mac install checklist for 1.2.0 stays **NOT_RUN**.

The following checks remain **NOT_RUN** on that VM.

- Unauthenticated control POST check
- Running the app with Python 3 installed
- Native rendering with live readings
- Nisi self-check
- Jev credential lifecycle

## Before a notarized download is published

- Record the exact source commit and its CI results.
- Match the released app's version and build in `Info.plist`. The Mac app,
  `agiw` CLI, Windows preview, and Android monitor have separate version fields.
- Verify the DMG digest, its image checksum and the mounted app's signature.
  Keep the Apple notarization acceptance and validate the stapled ticket on the
  distributed artifact. Compute the published checksum from the final bytes.

## Clean-Mac install

Use a supported Mac without the app installed. Download the candidate DMG in
a browser so macOS applies quarantine. These checks require a notarized
candidate and are **NOT_RUN** for v1.1.1 and, as a full checklist, v1.2.0.

1. Verify the DMG against its published SHA-256 file. Confirm the browser
   applied quarantine with `xattr -p com.apple.quarantine <download.dmg>`.
2. Verify the notarization ticket with `xcrun stapler validate <download.dmg>`.
3. Mount the DMG. Check the app with
   `codesign --verify --deep --strict "/path/to/Inference Monitor.app"` and
   `spctl --assess --type execute "/path/to/Inference Monitor.app"`.
   All verification and assessment commands should exit 0.
4. Copy and open the app from Finder. Record whether Gatekeeper blocks opening.
5. Record native startup and any control-route authorization checks run. Use
   NOT_RUN for checks that were skipped.

Windows installer and physical Galaxy Z Flip6 acceptance remain separate.

## Receipt

Copy this block into the pull request or the release notes when the clean-Mac install has been run. Leave it out until then. Do not put a computer name, user name, or serial number in the receipt.

```
Clean-Mac install receipt
Date:
Commit:
Download file and SHA-256:
Stapled ticket validation exit:
Quarantine attribute present:
spctl exit and summary:
codesign verify exit:
First open Gatekeeper block: yes or no
Unauthenticated control POST status:
Result:
```

Until a completed receipt is stored, status stays **NOT_RUN**.
