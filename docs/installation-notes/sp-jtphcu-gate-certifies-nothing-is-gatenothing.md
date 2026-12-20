# A certifies-nothing gate run is recorded as GateNothing

The gate now records a run ending `NO_VERDICT certifies-nothing` as `GateNothing` instead of `GateInfra`. Other `NO_VERDICT` reasons and `BASEFAIL` still record `GateInfra`.

Existing lifecycle history is not rewritten: items gated before the upgrade keep their `GateInfra` events. A reader counting `GateInfra` as real infrastructure failures should ignore those older events.
