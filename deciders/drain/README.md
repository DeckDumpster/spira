# drain

Takes the `drain` reading of the `source-tower` program each time it wakes and, while the world is draining, asks the same program to run the drain check. It raises no alarm: the drain-stall rule reads what the check pushes. It wakes at most every 30 minutes, when the program says the drain crosses its warning time with no write, and when a file the reading comes from changes. While the world is draining it is also woken within 24 hours.
