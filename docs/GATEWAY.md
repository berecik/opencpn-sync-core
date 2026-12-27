# Client gateway

For applications that are not nodes: a browser, a phone. One TCP port per
node (off by default), announced by DNS-SD as
`_opencpn-sync._tcp`.

No TLS: use it on a trusted network or through a VPN.

## Access

A token goes in the address (`?token=...`) or in `Authorization: Bearer ...`.

- Control token: needed to change anything. Not set: nobody can.
- Viewing token: needed to read. Not set: anybody who reaches the port can.

## HTTP

| Address | Answer |
|---|---|
| `/`, other paths | the files of the web client, if one is installed |
| `/ws` | the WebSocket |
| `/api/nodes` | the `nodes` message |
| `/api/state` | `{"node": {...}, "state": [messages]}`: view, display, objects |
| `/chart.jpg` | the chart as the node's application shows it now (see `chart` below); 404 while there is none |
| `/tiles` | list of chart sets |
| `/tiles/<set>/<z>/<x>/<y>[.ext]` | one tile (XYZ numbering, `y` from the north) |
| `/charts` | the chart groups this host shares as files |
| `/charts/index?group=NAME` | the files of a group |
| `/charts/data?group=NAME&v=VERSION&at=BYTE` | a piece of the group's bytes |

Chart sets are the MBTiles files of the node; each entry of the list has
`name`, `title`, `format`, `minzoom`, `maxzoom`, `bounds` (west, south, east,
north, or null).

## Chart files for other hosts

Only a host draws charts, so only a host needs chart files; a client shows
what its host draws. A host that shares a group of chart directories lets
another host keep a copy and so draw its charts alone.

`/charts` lists the groups: `name`, `files`, `bytes`, `version`.
`/charts/index` gives `name`, `version`, `bytes`, `chunk` and `files`, each
`[path, size, changed]`: the path below the copy's folder (`/` between the
parts, the first part is the shared directory's name), the size in bytes,
the time of change in seconds since 1970. The list is sorted by path.

The bytes of a group are one stream: the files one after the other in the
order of the list. `/charts/data` answers at most `chunk` bytes of it from
byte `at` on, nothing at its end. The reader cuts the stream into files by
the sizes of the list; a copy that broke off asks only for the files it
lacks. `version` changes when any path, size or time changes; a piece is
given only for the version named, otherwise the answer is 409 and the
reader starts from the list again. 404: no such group; 416: past the end.

Hidden files and links below a shared directory are not given out. The
viewing token, if set, is needed like everywhere else.

The reading side is `sync_node::gateway::fetch::copy_group`; the daemon
uses it for its `[[charts]]` entries, and an application reaches it through
the C interface (`sc_chart_copy_start`, `sc_chart_copy_poll`,
`sc_chart_copy_close`), which runs a copy in a thread of its own.

## WebSocket

Text messages, one JSON object each; `t` names the kind.

### Node to client

On connecting: `hello`, `nodes`, then the present state (`view`, `display`,
one `object` per waypoint and route). Afterwards whatever changes.

| `t` | Fields |
|---|---|
| `hello` | `name`, `id`, `version` of the node; `control` (true when the token allows changes); `charts` (as `/tiles`); `shares` (as `/charts`) |
| `nodes` | `nodes`: list of `name`, `id`, `version`, `age` (s since heard), `paths`, `same_bus`; every 5 s |
| `view` | `lat`, `lon`, `ppm` (pixels per metre at the equator: `256 * 2^zoom / 40075016.686`), `rot` (radians) |
| `display` | `flags`, `category` |
| `object` | `kind` (`w` waypoint, `r` route), `guid`, `deleted`, `temporary`, `mtime` (ms), `body` |
| `nmea0183` | `s`: the sentence; `from`: node that heard it, null for this node's own instruments |
| `nmea2000` | `pgn`, `src`, `dst`, `prio`, `data` (hex), `from` as above |
| `charts` | `charts`: the list changed |
| `shares` | `groups` (as `/charts`): the host shares other chart groups now |
| `chart` | a new picture is at `/chart.jpg`: `seq` (its number), `lat`, `lon` (its centre), `ppm`, `width`, `height` (scale and extent in the application's pixels; the JPEG may be smaller), `rot` (radians), `density` (application pixels per screen point there; the shared view's `ppm` divided by this is the scale per point, and a client that counts points multiplies by it what it sends as `view`. The first `view` comes before the first `chart`, so before this is known). Only nodes with an application that draws charts send it (the OpenCPN plugin), and only to their own clients |
| `signalk` | `delta`: a Signal K delta as a server sent it; `self`: the vessel that server calls its own; `from` as above (null: the server this node is connected to) |

Every NMEA event comes once, whichever node heard it.

A waypoint body: `g` (guid), `lat`, `lon`, `n` (name), `d` (description),
`ic` (icon), `v` (visible), `nv` (name visible), and optional fields the
OpenCPN plugin writes (`WriteWaypoint` in its `src/sync_pi.cpp`). A route body: `n`, `s`,
`e`, `d`, `v` and `p`, the list of its waypoints.

### Client to node

| `t` | Fields | Needs |
|---|---|---|
| `subscribe` | `kinds`: list of `t` values wanted from now on (null: all) | |
| `view` | as above | control |
| `display` | as above | control |
| `object` | `kind`, `guid`, and `body` (an object) or `deleted: true` | control |

A change is carried out like the same change arriving from another node and
passed on to all nodes; the client sees the result as ordinary messages.
What is not understood or not allowed is ignored.
