# Jaryo kit

Jaryo provides shared tokens, themes, controls, and an accessible pipeline page. The monitor's web variant uses IBM Plex Sans for text, Plex Mono for code and figures, and Copper `#C47A3A` for accent fills and focus with black labels. Android keeps its Inter and black-and-white foundation.

The retained token foundation records provisional Inter and a black-and-white surface. `tokens.json` records the applied choice source and all 17 family choices. Platform variants are explicit so web styling does not silently change Android's fonts or palette.

Install or preview the kit from the repository root:

```sh
node jaryo/cli.mjs install --dest <directory>
node jaryo/cli.mjs demo --port 8731
node jaryo/cli.mjs check
node jaryo/cli.mjs tokens
```

The marks in `marks/` are studies; they are not the approved wordmark. The kit is distributed with this repository rather than through a package registry.
