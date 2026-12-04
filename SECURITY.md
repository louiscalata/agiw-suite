# Security

## Reporting a vulnerability

Use GitHub's private vulnerability reporting feature for this repository when it is available. If you cannot submit a private report, open a public issue without sensitive details and ask for a private reporting channel. Do not include credentials, personal data, private machine names, addresses, or complete machine-state archives.

Include the affected source revision, expected and observed behavior, and minimal reproduction steps. This project makes no guarantee of response time, fix time, or outcome. Source checks are not a security certification.

## Network boundaries

The local observer binds to IPv4 loopback. Observation requests may be readable to other local processes. Standalone observer launches cannot dispatch control requests; the native app supplies a per-launch capability for those requests.

The optional peer link is disabled by default. When enabled, it uses local network discovery, PIN pairing, signed status exchanges, and replay checks. Discovery alone does not authenticate a peer. See [the architecture guide](docs/architecture.md) for implementation boundaries.

## Known issue in v1.0.0 (Build 7): local control authentication

The observer shipped in the 1.0.0 (Build 7) ZIP did not authenticate callers of
its local control routes. Another process or account on the same Mac could
request a model load or unload, change auto-unload settings, or trigger the
fixed Jev connection check under the app user's authority. The Jev check can
incur provider charges when that user has configured a credential. The finding
concerns actions made with the saved credential. Loopback binding restricts
network access and notarization validates the distribution, but neither
prevents these local requests.

If you run Build 7, quit the app and replace it with the published
[1.1.1 (Build 15) download](README.md#install-the-mac-app). The 1.1.1 DMG
includes the per-launch capability required for control POSTs, is Developer ID
signed, and has no Apple notarization ticket. If you used Jev with Build 7 and
suspect unexpected checks, review your TypeSafe usage. The per-launch capability
protects the local HTTP control boundary. A compromise of the app user's
processes or native page is outside that boundary.
