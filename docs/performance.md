# Performance and measurement

AGIW Suite is a monitor and control surface. This repository does not establish a speedup from using it. The checked-in comparison protocol is a design only: it records 12 conditions and 84 metric cells, all marked `NOT_RUN` with null measurements.

The protocol compares local and remote workflows under a fixed model, workload, and validation method. It keeps throughput, end-to-end task time, and task correctness as separate measures. Do not compare rates with different denominators or treat a successful response as a correctness result.

The [comparison protocol](data/agiw-comparison-protocol.json) is the machine-readable source for the design. A source test pass does not establish runtime performance or device acceptance.

## Before and after: No AGIW → Mac → Mac + PC

| Condition | Controlled definition | Matched throughput | Validated task rate | Status |
| --- | --- | --- | --- | --- |
| **No AGIW Suite** | Same Mac, model, runtime, prompts and token budget, with the AGIW monitor stopped | Unmeasured | Unmeasured | **NOT_RUN** |
| **AGIW Suite on Mac** | Same Mac workload with the AGIW monitor running | Unmeasured | Unmeasured | **NOT_RUN** |
| **AGIW Suite on Mac + PC** | Same total validated workload split across configured Mac and PC workers; report each host separately | Unmeasured | Unmeasured | **NOT_RUN** |

**0 of 3 matched conditions have a retained controlled result.** Missing measurements are `null` in the downloadable data, never zero. There is no measured percentage uplift to plot yet.

The public monitor observes runtimes and offers explicit guarded controls. It starts no coding task merely by opening. External routing and Windows worker setup are separately managed. Two hosts can process independent work concurrently when those components are configured, but their generation rates cannot simply be added to predict the completion time of a sequential author/reviewer workflow. Its validated task rate also depends on output quality, retries and dependencies.

### Protocol for a fair comparison

1. Freeze the runtime version, model weights and quantization, prompt set, output cap, sampling settings and task validator. Record hardware, resource pressure and which models are resident. Use the same Mac model in both single-host conditions.
2. Separate cold-start measurements from warm requests. Keep the warmup policy fixed and repeat each condition; alternate their order to reduce time/load bias. Record failures and retries alongside successes.
3. Measure **full-request tokens/s**, time to first visible text and end-to-end task wall time with the same clocks and token-count definitions. Keep server decoding speed as a separate field.
4. For Mac + PC, run the same total work set using explicitly configured workers. Record per-host throughput, scheduling/transport overhead and total makespan. Count **validated tasks per minute**, rather than summing unrelated single-request peaks.
5. Report sample counts, medians, ranges and the actual task-pass criteria. Calculate speedup only from comparable matched results: `(after / baseline - 1) × 100%` for throughput, or `(baseline time - after time) / baseline time × 100%` for time saved.

### Full-suite study design

The protocol covers two client hosts (Mac and Windows), three workflows
(local direct, AGIW, and cloud direct), and Jev absent or present. It plans
three exploratory and nine repeated executor trials per condition, with seven
measures per condition. Cloud direct is a separate reference workflow.
