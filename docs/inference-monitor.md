# Inference Monitor

The `/monitor` page presents local model and machine observations as a map and list. The overview page is served at `/`. Both views use the current observer feed; they do not start a model or task.

## Reading the map

Each node represents a machine, model endpoint, or recorded client identity. Lines show relationships reported by the observer. A recorded identity does not prove that a client is active, and an answering endpoint does not establish model quality or hardware readiness.

There is no built-in PC lane layout. Remote lanes are supplied by the optional machine registry; see [Remote machine lanes](three-machine-pipeline.md).

Missing, stale, unsupported, or invalid readings are shown as **Unknown** or **Not measured**. They are not treated as zero or idle. The age and source of an observation are available in the inspector when supplied by the observer.

Use the tabs to focus the map on a machine or recorded session. **Pause display updates** freezes the visible drawing while the observer continues sampling. It does not pause inference or the observer.

## Run the source preview

From the repository root, run:

```sh
python3 -B server.py --port 8765
```

Open `http://127.0.0.1:8765/monitor`. A standalone source preview is observation-only; control requests require the native app's per-launch capability. See [Security](../SECURITY.md) for the network boundaries and [Development](development.md) for source-check limits.
