# sp-xm3rnf: a host ruling charges nobody, and a withdrawn red stays withdrawn

- `spira-lc certify` takes a tenth argument, the gate run's start in epoch seconds. A red sent without it is refused on a tip whose red was absolved.
- A lifecycle row records its last withdrawal (`withdrawn`), and `GateRed` may carry `run_started`. A withdrawal made before this release is not recorded.
- The gate prints `gate: STARTED=<seconds>` and has the reason `NO_VERDICT reason=host`.
- New files under `$SPIRA_RUN/gate-host/`. A second host outcome in a row holds the tip until `queue regate` or a new tip.
