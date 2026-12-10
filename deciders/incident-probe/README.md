# incident-probe

Sends one test note through the alarm path each hour. A wake asks for the last attempt
(`incident.probe.observe`, a request the host program answers from the alarm-attempt record) and
asks to be woken an hour on. From an answer that reads, the decider asks for one
`incident.probe.send` keyed by the tick that asked. It refuses a mailbox other than `alarms-probe`
when it is built, and a send that failed is not asked again before the next hour. `src/lib.rs` is
the decision.
