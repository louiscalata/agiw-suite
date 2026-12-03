# Performance and measurement

AGIW Suite is a monitor and control surface. This repository does not establish a speedup from using it. The checked-in comparison protocol is a design only: it records 12 conditions and 84 metric cells, all marked `NOT_RUN` with null measurements.

The protocol compares local and remote workflows under a fixed model, workload, and validation method. It keeps throughput, end-to-end task time, and task correctness as separate measures. Do not compare rates with different denominators or treat a successful response as a correctness result.

The [comparison protocol](data/agiw-comparison-protocol.json) is the machine-readable source for the design. A source test pass does not establish runtime performance or device acceptance.
