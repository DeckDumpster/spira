# A question that cannot be filed goes to the Concierge

- `mail send` exits 3 when it refuses a repeat question; any other failure keeps its exit code. A wrapper that read every non-zero exit as "not filed" must treat 3 as an answer to the asker.
- `work sheet` and `work blocked` mail a question that could not be filed to the Concierge in full, marked as meant for the operator, and hold the item with an ask hold her reply lifts. Before, the item was snoozed.
- The pane and Loom show a snoozed item as "paused until <clock time>, <reason>", never as blocked by an id.
