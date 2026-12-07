---
name: maps-geocode
description: "Geocode addresses, reverse-geocode coordinates, find nearby places, and compute routes and timezones. Trigger when the user gives a place name and needs coordinates, or asks about distance, routing, or what's nearby."
origin: bundled
exec:
  - name: geocode
    description: "Forward/reverse geocode, nearby POI search, routing, timezone lookup"
    command: scripts/geocode.sh
    args: "<geocode|reverse|nearby|route|timezone> ..."
    runtime: shell
    side_effects: read
    timeout_secs: 60
---

# Geocoding and places

Nominatim (OpenStreetMap) needs no API key and covers forward and reverse
geocoding plus place search. Routing uses OSRM's public demo server;
timezones use GeoNames' `timezoneJSON` endpoint with the operator's own
GeoNames username (`GEONAMES_USERNAME`); no shared demo account. All three are public shared infrastructure, treat
them politely.

The usage policy is not negotiable: at most 1 request per second to
Nominatim, a real `User-Agent` identifying Pantheon, no bulk geocoding.
The helper sets the User-Agent and sleeps between chained calls. For
production or bulk work, self-host Nominatim or buy a commercial plan.
Say that, do not just hammer the public server.

## Commands

Run the `geocode` entry through the `skill_exec` tool. It takes one
subcommand:

```sh
scripts/geocode.sh geocode "10 Downing Street, London"
scripts/geocode.sh reverse 51.5034 -0.1276
scripts/geocode.sh nearby 51.5034 -0.1276 cafe
scripts/geocode.sh route 51.5034,-0.1276 51.5074,-0.0081
scripts/geocode.sh timezone 51.5034 -0.1276
```

Output is compact JSON: name, lat, lon, plus distance and duration for
routes. Results are approximate. Nominatim is community data, OSRM demo
routing is car-only and unofficial. Never present a coordinate as
surveyed or a route time as guaranteed.

## Rules

- Geocode an address once and reuse the coordinates. Do not re-query
  per sub-question.
- Ambiguous names ("Springfield") get a disambiguation question, not a
  guess.
- `nearby` searches a category keyword, not a brand. "cafe" works; a
  specific chain name may not.
- If Nominatim rate-limits (429 or 403), stop and report it. Do not
  retry in a loop.

## Ideal State
- Each geocode, reverse, nearby, route, or timezone call returns compact JSON with name, lat, and lon, plus distance and duration for routes, from the `geocode` skill entry.
- Results are presented as approximate, never as surveyed coordinates or guaranteed route times, and an ambiguous place name gets a disambiguation question rather than a guess.
- Nominatim is queried at most once per second with a real User-Agent identifying Pantheon, and an address is geocoded once and its coordinates reused.

## Anti-criteria
- Never bulk-geocode or hammer the public Nominatim/OSRM/GeoNames servers, and never retry in a loop after a 429 or 403; stop and report it.
