# Security

## Reporting a vulnerability

Use GitHub's private vulnerability reporting feature for this repository when it is available. If you cannot submit a private report, open a public issue without sensitive details and ask for a private reporting channel. Do not include credentials, personal data, private machine names, addresses, or complete machine-state archives.

Include the affected source revision, expected and observed behavior, and minimal reproduction steps. This project makes no guarantee of response time, fix time, or outcome. Source checks are not a security certification.

## Network boundaries

The local observer binds to IPv4 loopback. Observation requests may be readable to other local processes. Standalone observer launches cannot dispatch control requests; the native app supplies a per-launch capability for those requests.

The optional peer link is disabled by default. When enabled, it uses local network discovery, PIN pairing, signed status exchanges, and replay checks. Discovery alone does not authenticate a peer. See [the architecture guide](docs/architecture.md) for implementation boundaries.

The installable 1.0.0 (7) app has a known local-control authentication issue. Later source in this repository includes a per-launch capability check, but building source does not reproduce or update the published app.
