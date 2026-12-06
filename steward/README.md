# steward

A product's brief, `.spira/product.md`, and the only way it changes.

`steward brief-check <checkout>` exits 0 for a brief with the six sections **Purpose**, **Surfaces**,
**Conventions**, **How to run it**, **Rulings** and **Known departures**, each entry well formed, and every
backticked file path it names present in that tree. A failure exits 1 and prints one line per fault:
`<section>: <entry>: <what is wrong>`.

| Section | An entry is a `- ` item that |
|---|---|
| Surfaces | names, in backticks, the path that serves it and its siblings |
| Conventions | states the rule, then `example: ` a canonical path and `code: ` the shared code path |
| Rulings | carries a `YYYY-MM-DD` date and the operator's words in quotes |
| Known departures | names an item id, or reads `accepted, because ...` |

`steward rule <repo> --ask <ask-id> --brief-file <path>` commits a new brief on the operator's recorded
answer. It exits 3 and changes nothing when the ask is not answered, was closed by anyone but the
operator (`SPIRA_OPERATOR_ACTOR`, read from the ask record), the brief fails the check against the landing
ref's tree, or the commit would change any path but the brief. Otherwise it builds one commit off the landing
ref whose message quotes the ask id and the answer, on `spira/steward-<ask-id>`, and hands the branch to
`queue submit`, so the repository's own landing path lands it. Exit 2 means it could not tell.

`work submit` refuses any branch that changes `.spira/product.md`; this verb is its exit.
