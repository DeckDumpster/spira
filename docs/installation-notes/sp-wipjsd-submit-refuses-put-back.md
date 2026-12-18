# sp-wipjsd: `work submit` refuses a tip that puts landed files back

`work submit` now refuses a tip whose content puts a file back to a blob the landing ref held
before a later landing (not the item's own) replaced it. The refusal names the files and the
landings. A deliberate revert passes with `work submit --reverts <landing>`, which names a landing
that replaced those files and is recorded as a note on the item. No configuration or stored format
changes; the reword advice no longer names `git rebase -i`.
