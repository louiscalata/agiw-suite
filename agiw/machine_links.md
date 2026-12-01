# Fleet machine links

Fleet jobs can use `agiw.machine_links` to send byte ranges through an existing
transfer service. The monitor CLI retains its existing host support.

Keep the live JSON table outside the checkout. Set `AGIW_MACHINE_LINKS` to a
local file, or use the platform default.

| Platform | Default file |
| --- | --- |
| macOS | `~/Library/Application Support/AGIW/fleet/machine-links.json` |
| Windows | `%LOCALAPPDATA%\AGIW\fleet\machine-links.json` |
| Linux fleet jobs | `$XDG_CONFIG_HOME/AGIW/fleet/machine-links.json` or `~/.config/AGIW/fleet/machine-links.json` |

## Version 1 table

[The example](machine_links.example.json) uses documentation addresses and a
placeholder service port. Use actual interface addresses and the port of an
existing transfer service only in the local table. The service must accept
TCP connections and acknowledge completed ranges through the caller's protocol.

- The root contains `version` (the integer `1`), `machines`, and `pairs`.
  The last two fields are arrays.
- A machine has a unique `id` (1–64 lowercase ASCII letters, digits,
  underscores, or hyphens, starting with a letter or digit), a `role`
  (`standard` or `gpu-heavy`), and optional string `labels`. The
  `gpu-heavy` role sets `bulk_preference` to `ethernet`. The local fleet
  table should mark `gk`, the 5080 box, with that role.
- A pair has distinct `source` and `target` machine IDs and a `links`
  array. Pairs are directional. Add a separate entry for the reverse path.
- Each pair can list one record per `kind` (`thunderbolt`, `ethernet`,
  `wifi`, or `blocked`). Usable records require literal unicast IPv4
  `source_ip` and `target_ip`, a non-reserved TCP `port`, and positive finite
  `measured_mbps`. Thunderbolt accepts both private subnet and link-local
  IPv4 addresses. Optional `capped` and `physical_mbps` describe a measured
  bottleneck. Stream weights use `measured_mbps`.
- The loader excludes the two known Mini-KVM addresses on either end of a link
  and records marked `blocked` or labeled KVM, 100BASE-TX, or 100 Mbps USB.
  Blocked entries may omit connection fields. The loader rejects malformed
  usable entries, unrecognized fields, duplicate keys or records, and hostnames.

## Health and transfer

`load_machine_links()` returns a table indexed by `(source, target)`.
`check_health(pair)` TCP-connects from each configured source IP to its
paired target IP and service port. It reports each link as `up`, `down`,
`missing`, or `blocked`. Documentation-only IPv4 addresses can be parsed for
fixtures, but any link using them reports `down`, is never probed, and cannot
be selected for transfer. An `up` result means the service accepted a TCP connection. The fleet transport is responsible for
authentication and receipt validation. Probes and transfers open client
sockets only.

`transfer(pair, payload, send_range)` refreshes health and divides the bytes
across eligible links by measured Mbps, except that bulk transfers to a target
with a healthy `bulk_preference` use that link alone. The
`send_range(link, offset, data)` callback runs concurrently across links. Use `open_stream(link)` to select the
configured source address. The callback owns the transfer protocol and returns
only after the receiver acknowledges the full range. The helper bounds each
callback wait with `send_timeout` (30 seconds by default). A callback that
times out may continue in the background. At most 12 callback workers may run
process-wide; when all slots are occupied, transfer returns the affected ranges
as pending and leaves their link health unchanged. Use a stable transfer ID and
idempotent offset-based writes because retries may overlap after partial writes, lost acknowledgments,
or a timeout. Failed or timed-out callbacks cause their entire range to be
retried by offset, so the receiver must safely accept duplicate bytes. Any
ordinary callback exception or timeout marks that link `down` and redistributes
unacknowledged ranges across surviving links. If no eligible link survives,
those ranges remain pending and `report.complete` is false.
Process-control exceptions propagate when received before the timeout; a late
process-control exception is reported through Python's thread exception hook.
Payloads must be immutable `bytes`; callbacks receive read-only `memoryview`
slices. Check `report.complete` before marking the job delivered. The report
includes confirmed bytes, pending ranges, and the final health of each link.

For bulk transfers to a GPU-heavy target, Ethernet carries the payload while
healthy. Thunderbolt and Wi-Fi are probed and remain eligible for failover.
Pass `bulk=False` to weight all healthy links by measured Mbps regardless of
role. The 5080 lane measured about 90–95 Mbps over Thunderbolt IP on a
40 Gb/s physical link and 945 Mbps over Ethernet. The example records the
Thunderbolt cap. The laptop-to-mini sample uses the per-link results of an
8-second parallel RAM-to-RAM TCP measurement on 2026-11-29 Pacific time.
