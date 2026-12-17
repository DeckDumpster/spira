# drafts

What the filing tool, `spira-lc`, the GitHub worker and the deciders must read alike about an item: its notes and
what intake trusts of a GitHub issue. A pure library with no program.

## Interface

| Module | Contents |
|---|---|
| `issue` | `web_address` and `as_written`: an issue's address, author and text, as a work bead's body carries it. |
| `issue::epic` | Who is trusted (an issue's author association, or a login's repository access) and `fenced`, which quotes untrusted text as data with its SHA-256 and refuses text that would close the fence early. |
| `notes` | An item's notes with who wrote each, read from the note text and the `note_writers` record. |

The crate root holds the metadata keys `drafted_by` and `came_from` and the opening words of the notes the
harness writes itself.
