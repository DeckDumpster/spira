# drain

Raises an alarm while the world has been draining for the warning time, clears it once the drain is lifted, and runs the drain check each sweep that finds it draining. It reads the `drain` reading of the `source-tower` program, which the scheduler asks each time the decider wakes, and asks the same program to raise and clear the alarm on `alarm/<reference>`, the way every sweep escalation does. It raises each alarm once in 24 hours and wakes at least every 30 minutes, when the program says a reading crosses its threshold with no write, and when a file the reading comes from changes.
