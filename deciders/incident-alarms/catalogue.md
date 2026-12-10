#### `incident.alarms` (b)

**Trigger:** No period. Changes under `telemetry/sections/` and to the alarm attempt record, and the Alarms section's target latency; woken runs are at least `SPIRA_RUNTIME_INCIDENT_ALARMS_SECS` apart

**Reads:** The store's section snapshot, declared; in the observe request, the alarm attempt record

**Writes or publishes:** Pages the operator by mail with a maildir fallback, asks the floor question (all signal plane); appends the attempt record; publishes its status section, a quiet write while one status stands

**Library:** `deciders::incident_alarms` (the decision, with `incident-pure`'s alarms pass and page rule); `worker-host` (the observe and the attempt record); `worker-surfaces` (the pages and the ask, through `incident`'s delivery); the scheduler (the publish, a store call)

**On failure:** The page runner records its own attempt, so a page and its record cannot diverge. A floor ask lost at a restart is asked again; any other lost effect changes nothing. A failed observe or publish is asked again `SPIRA_RUNTIME_INCIDENT_ALARMS_SECS` later. An invalid mailbox refuses.
