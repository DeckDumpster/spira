# A stacked base that cannot be built waits instead of being claimed again

- New disposition `unbuilt` (`spira-lc disposition <id> unbuilt`): the claim leaves the row's builder count.
  Upgrade `spira-lc` with the dwarf; an older one refuses the word, and cannot read a row that carries it.
- New files `<SPIRA_RUN>/stack-conflict/wait@<ids>` and `reported@<id>@<tip>`, read by both claim rules,
  `bead-sweep` and `strand report`.
