# AGIW Suite v1 workflow

This page shows how work moves through AGIW Suite v1, which includes the Nisi tiers and the Jev router. It is the v1 design. For what is verified today, see [Status](status.md).

## In one minute

1. A coding session (Claude Code, Grok or Codex) sends work to the router.
2. The router, AGIW Suite with the Nisi tiers, picks a machine.
3. The machine runs the work.
4. Jev runs a post analysis on the result.
5. On a pass, the work is clear. On a fail, it goes back to the router for another route.
6. Notion and Linear are updated with the outcome.

## Diagram

```mermaid
flowchart TD
    S["Session<br/>Claude Code | Grok | Codex"] --> R["Router<br/>AGIW Suite + Nisi tiers"]
    C["Cloud storage<br/>Dropbox, OneDrive, G Drive"] <--> R
    D["Documentation<br/>Notion, Linear"] <--> R
    R --> M1["Mac Mini"]
    R --> M2["MacBook Pro"]
    R --> M3["Windows PC"]
    R --> M4["Linux 5080"]
    R --> M5["Mac Pro"]
    M1 --> J["Jev post analysis"]
    M2 --> J
    M3 --> J
    M4 --> J
    M5 --> J
    J -- pass --> OK["Clear"]
    J -- fail --> RR["Reroute to router"]
    J --> U["Notion and Linear update"]
    RR -.-> R
```

## Machine roles

| Machine | Role in v1 |
| --- | --- |
| Mac Mini | Orchestrates. Runs one small, capable, fast model. |
| MacBook Pro | Capable, fast models and the smartest LLM. Takes heavy LLM work. |
| Windows PC | Mixture-of-experts (MoE) models over a dual-GPU pipeline. |
| Linux 5080 | The most capable machine, for heavy work. Uses the 5080 GPU and an SSD RAID array for AI work. |
| Mac Pro | Mixture-of-experts (MoE) models. Holds backups. |

Machines are linked over Thunderbolt (TB) where the design says so.

## What each part does

- **Session.** Where the work starts: Claude Code, Grok or Codex.
- **Router.** AGIW Suite with the Nisi tiers. It chooses where each job runs.
- **Jev post analysis.** Checks every result. A fail never ends the job: it returns to the router.
- **Cloud storage and documentation.** Dropbox, OneDrive and G Drive hold files. Notion and Linear stay the written record.

## Limits of this page

This page describes the v1 design drawn on the team whiteboard. It does not claim that every machine above is installed or measured. See [Status](status.md), [Remote machine lanes](three-machine-pipeline.md) and [Port roles](three-machine-ports.md) for the current layout.
