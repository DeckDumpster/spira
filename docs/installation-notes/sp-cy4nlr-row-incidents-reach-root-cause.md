An incident a reconciler row raises now also carries `SPIRA_ROOT_CAUSE_LABEL`, so the `root-cause`
persona claims it. A roster (`spira.runes`) that leaves `root-cause` out leaves these unclaimed.

- `work done` is refused on an item referenced `reconciler:<row>`: the session leaves its note and
  asks the Concierge, who closes the item naming what was done.
- A row whose gap closes drops its open item as `cleared`.
- One handed on before this release is raised again once, which adds the label to the open item.
- The `incidents/` row's payload gains `root_cause` and `withdraw`.
