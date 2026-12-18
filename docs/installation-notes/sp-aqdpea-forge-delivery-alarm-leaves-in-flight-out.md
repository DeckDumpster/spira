# The forge delivery alarm no longer counts in_flight

`spira_runtime_forge_delivery_to_act_seconds` and the total under `spira_runtime_forge_delivery_parts_seconds` are now the delivery's wait without its `in_flight` part (time behind an effect of the same task). The `spira-forge-delivery-over-bound` rule and its 10 s bound are unchanged; a dashboard panel on the metric shows the shorter figure. `forge.delivery_to_act_ms` in the wide unit still carries the whole wait.
