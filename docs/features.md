# Features

AGIW Suite observes local model activity and machine resources. The app does not start a model or task when it opens.

## Monitor

- View discovered models and activity supported by fresh local telemetry.
- View memory pressure and best-effort GPU readings.
- Request guarded model load and unload actions.
- Keep optional automatic unloading disabled unless explicitly configured.
- Inspect connected machine status when the optional peer link is enabled.

Missing, stale, or unsupported readings remain unknown. A loaded model or recorded worker state does not prove active generation or a successful route.

## Optional components

- **Nisi** is a bundled public workflow package. Its fixed self-check runs without a model call.
- **Jev** can perform one fixed connectivity check using a key supplied by the user. The check sends the key and a synthetic request to the provider; usage charges may apply. It does not route tasks.
- Model weights, local model services, and Windows workers are installed separately.

The Windows and Android trees are source previews. Source checks do not establish hardware acceptance or create an installable package. See [Development](development.md) for supported checks and their limits.

## Related documentation

- [Activation](activation.md): connect optional components and configure login behavior.
- [Advanced configuration](advanced-configuration.md): observer and machine connection settings.
- [Architecture](architecture.md): process boundaries and state ownership.
- [Security](../SECURITY.md): network boundaries and vulnerability reporting.
