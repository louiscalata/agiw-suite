# Activate AGIW Suite

Install the published Mac app from the [project README](../README.md#install-the-mac-app). The Mac app requires Apple silicon and macOS 13 or later. Model weights and model-serving software are separate.

## Observe local models

1. Install and configure a local model service such as LM Studio.
2. Start its API on the local machine.
3. Open AGIW Suite and wait for the first observation. Missing or stale readings remain unknown.
4. Select a model to inspect its observed state. Use **Load** or **Unload** only when you want to request that explicit action.

Opening the app, changing a view, or pausing display updates does not start or stop inference. See [Advanced configuration](advanced-configuration.md) for supported settings.

## Optional components

The Components view can run the bundled Nisi offline self-check. The fixed check does not call a model. It requires a compatible Node.js runtime when run from the native app.

Jev is an optional connectivity check that uses a key you provide. The key is stored by the native helper, and the check sends one fixed synthetic request to the provider. Provider usage charges may apply. Saving a key does not send a request.

## Source preview

To run the observer from a source checkout, use [the development instructions](development.md). A standalone browser preview cannot perform control actions. Use [release status](status.md#release-status) to identify the published builds.
