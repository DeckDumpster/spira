# junk-row

Drops a READY lifecycle row whose id is no bead in the store. It is woken by a change under
`lifecycle/` and by the reconciler's backstop, reads the READY rows and which of them the store
holds a bead for, and drops the first row that has none, once per turn. A step is judged by
whether the count of such rows shrank; steps that do not close the gap, or a reading that stays
unreadable past the grace, are handed to an incident as `reconciler:junk-row`.
