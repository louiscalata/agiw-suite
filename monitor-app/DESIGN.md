# Inference Monitor on macOS

The menu answers how many endpoints answered and whether memory needs attention. The dashboard connects each claim to an observation, its age and a safe next action.

## Native Jaryo variant

Use the local kit scale in `jaryo/contract.mjs:30–57` and the pinned palette in `jaryo/vendor/jaryo.tokens.json`. This variant uses system type. Only `Jaryo.font(_:scale:figures:)` in `App/Jaryo.swift` chooses the family.

| Role | Native rule |
| --- | --- |
| Ink and paper | Black on white in light mode, white on black in dark mode. Preserve the system appearance option. |
| Action | Copper #C47A3A fill with black label. Copper may indicate focus. Keep a visible border and a text state. |
| Type | 13 pt UI, 14 body, 16 name, 20 title, 28 display. Native tracking. Monospaced figures and IDs. Scale by 1, 1.25, 1.5 or 2. |
| Ledger | Use 4, 8, 12, 16, 24, 32, 48 and 64 pt spacing. Align first baselines and wrap vertically when space is tight. Use thin rules between rows. |
| Interaction | Native keyboard selection, labelled actions, visible focus, Escape for sheets, one primary action per region. No automatic motion. |

Use the template menu mark with literal badge words. At 384 pt the compact surface scrolls above the fixed dashboard, pause and quit controls. Machines shows evidence beside the ledger at 740 pt of available detail width and in a sheet below it. Keep the original observation time visible for historical values. Use words for uncertainty and units with every quantity.

Verify at all four sizes, in both appearances, with VoiceOver, increased contrast and keyboard-only navigation. Target 4.5:1 for text and 3:1 for control boundaries. Screenshot review requires a separate authorized run of the app.
