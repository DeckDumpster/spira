# A COST section on the ops pane

`unit-run` publishes a new retained topic, `cost/units`, and the cockpit snapshot subscribes to it. No
configuration key changes. The section reads `?` until `unit-run` has been restarted by the activation
and has recorded a run.
