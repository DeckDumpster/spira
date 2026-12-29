# The gate passes the user bus to testenv checks

The gate's clean environment for a trial now names `XDG_RUNTIME_DIR` and `DBUS_SESSION_BUS_ADDRESS`, read from the gate worker's own environment (the address defaults to `unix:path=$XDG_RUNTIME_DIR/bus`). A gate worker started without `XDG_RUNTIME_DIR` still faults with `reason=no-user-bus`; give its unit the variable.

Two gate runs of one repository in a row ending in the same runner `reason=` raise one item (key `gate-fault:<repo>:<reason>`); the last reason per repository is kept in `<run>/gate-fault/<repo>`.
