An open reconciler incident is now given `SPIRA_ROOT_CAUSE_LABEL` through `content update --add-label`.

- `spira-lc incidents record` gains `unowned` (same flags as `unread`): the row keeps only the label
  owed and retries it, counting no recurrence.
- The `incidents/` row's payload gains `label_only`.
- A reconciler row already handed on asks once for the label of its open item.
- Restart the control store's service with this release: an older one refuses `unowned`.
