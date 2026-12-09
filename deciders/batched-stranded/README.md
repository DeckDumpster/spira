# batched-stranded

Raises an alarm while a branch the cockpit counts as stranded is still IN_DELIVERY on the lifecycle record, clears it when none is counted. It reads the `stranded` reading of the `source-tower` program, which the scheduler asks each time the decider wakes, and asks the same program to raise and clear the alarm on `alarm/<reference>`, the way every sweep escalation does. It raises each alarm once in 24 hours and wakes at least every 30 minutes, when the program says a reading crosses its threshold with no write, and when a file the reading comes from changes.
