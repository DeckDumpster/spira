# sp-gatotl: a first gate waits for headroom while a host round is open

While a round holds this host, a gate is admitted only under the lines of
`SPIRA_GATE_CPU_SOME_AVG10_MAX`, `SPIRA_GATE_IO_SOME_AVG10_MAX` and
`SPIRA_GATE_MEM_AVAILABLE_MIN_MIB`, even with no other gate running. With no round open the first
gate is admitted at any pressure, as before. No key or unit changes.
