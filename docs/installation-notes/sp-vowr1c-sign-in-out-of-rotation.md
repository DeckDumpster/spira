# sp-vowr1c: a sign-in that cannot sign in leaves rotation until cleared

A builder session whose tool reports it is not signed in (agy's `Verification Required`, Claude Code's
`Please run /login`) is no longer charged as a session or claim. The sign-in is recorded in
`<SPIRA_CAPACITY_PAUSE>.signed-out/` and every rune skips it; the Concierge is mailed once, with the command.
There is no timed expiry. After signing in again, put it back:

    dwarf capacity sign-in-clear <tool>:<sign-in>

`dwarf capacity sign-ins-out` lists the entries out. The lifecycle machine gains a `signin` disposition.
